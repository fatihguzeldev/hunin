using Microsoft.Diagnostics.Tracing;
using Microsoft.Diagnostics.Tracing.Etlx;
using Microsoft.Diagnostics.Tracing.Parsers.Clr;
using System.Reflection;
using System.Text;
using System.Text.Json;

internal static class TraceExport
{
    const int MaxStackDepth = 1024;

    static void Main(string[] args)
    {
        if (args.Length < 2) throw new ArgumentException("expected input.nettrace output.json [symbols.pdb ...]");
        using var symbols = new PortableSymbols();
        foreach (var path in args.Skip(2)) symbols.Open(path);
        Export(Path.GetFullPath(args[0]), Path.GetFullPath(args[1]), symbols);
    }

    static long ClockField(TraceEventSource source, string name)
    {
        // TraceEvent 4.0.0 exposes raw timestamps publicly, but keeps its decoded
        // source frequency/anchor internal. fail if the pinned layout changes.
        var field = typeof(TraceEventSource).GetField(name, BindingFlags.Instance | BindingFlags.NonPublic)
            ?? throw new InvalidOperationException($"pinned TraceEvent clock field is unavailable: {name}");
        return (long)(field.GetValue(source) ?? throw new InvalidOperationException("missing trace clock"));
    }

    static void Export(string raw, string profile, PortableSymbols symbols)
    {
        var etlx = TraceLog.CreateFromEventPipeDataFile(raw, Path.ChangeExtension(raw, ".etlx"));
        using var log = new TraceLog(etlx);
        var frequency = ClockField(log, "_QPCFreq");
        var origin = ClockField(log, "_syncTimeQPC");
        if (frequency <= 0) throw new InvalidOperationException("invalid EventPipe frequency");
        var uncertainty = Math.Max(1UL, (ulong)((1000000000L + (Int128)frequency - 1) / frequency));
        using var frames = Scratch(profile, "frames");
        using var stacks = Scratch(profile, "stacks");
        using var events = Scratch(profile, "events");
        using var seenFrames = Scratch(profile, "seen");
        using var stackDepths = Scratch(profile, "depth");
        var pending = new List<int>();
        var providers = new SortedSet<string>(StringComparer.Ordinal);
        static void Add(FileStream table, object value)
        {
            if (table.Position > 0) table.WriteByte((byte)',');
            JsonSerializer.Serialize(table, value);
        }
        foreach (var data in log.Events)
        {
            providers.Add(data.ProviderName);
            var stack = data.CallStack();
            int? head = stack == null ? null : (int)stack.CallStackIndex;
            int depth = 0;
            for (var current = stack; current != null; current = current.Caller)
            {
                var stackId = (int)current.CallStackIndex;
                if ((depth = ReadSlot(stackDepths, stackId)) != 0)
                {
                    if (depth == -1) throw new InvalidOperationException("cyclic EventPipe stack");
                    break;
                }
                if (pending.Count == MaxStackDepth)
                    throw new InvalidOperationException("EventPipe stack depth exceeds 1024");
                WriteSlot(stackDepths, stackId, -1);
                pending.Add(stackId);
                var address = current.CodeAddress;
                var frameId = (int)address.CodeAddressIndex;
                Add(stacks, new { id = stackId, frame = frameId, caller = current.Caller == null ? (int?)null : (int)current.Caller.CallStackIndex });
                if (ReadSlot(seenFrames, frameId) == 0)
                {
                    WriteSlot(seenFrames, frameId, 1);
                    var token = address.Method?.MethodToken;
                    var module = address.ModuleFile;
                    var source = symbols.Lookup(address);
                    Add(frames, new { id = frameId, address = address.Address, function = EmptyNull(address.FullMethodName),
                        module = module?.FilePath, module_pdb = module?.PdbSignature.ToString(), token,
                        module_pdb_age = module?.PdbAge, il_offset = address.ILOffset,
                        source_file = source.file, source_line = source.line, source_column = source.column,
                        source_mapping = source.line == null ? "unresolved" : "matched portable-pdb il sequence point" });
                }
            }
            if (pending.Count + depth > MaxStackDepth)
                throw new InvalidOperationException("EventPipe stack depth exceeds 1024");
            for (int i = pending.Count - 1; i >= 0; i--)
                WriteSlot(stackDepths, pending[i], ++depth);
            pending.Clear();

            var payload = new Dictionary<string, JsonElement>();
            foreach (var name in data.PayloadNames)
            {
                var value = data.PayloadByName(name);
                payload.Add(name, JsonSerializer.SerializeToElement(value, value?.GetType() ?? typeof(object)));
            }
            // TraceEvent 4 omits the instance from this event's PayloadNames.
            if (data is ModuleLoadUnloadTraceData loaded && data.Version >= 1)
                payload.TryAdd("ClrInstanceID", JsonSerializer.SerializeToElement(loaded.ClrInstanceID));
            // Keep integral QPC ticks. TimeStampRelativeMSec rounds to floating point.
#pragma warning disable CS0618
            var relative = checked((long)(((Int128)data.TimeStampQPC - origin) * 1000000000L / frequency));
            // ETLX indices are local to this recording. Keep the native IDs
            // too, but never join lifetimes on a recycled OS ID alone.
            var thread = data.Thread();
            var process = data.Process();
            Add(events, new { id = (int)data.EventIndex, provider = data.ProviderName, provider_guid = data.ProviderGuid,
                name = data.EventName, event_id = (int)data.ID, version = data.Version,
                process_index = (int?)process?.ProcessIndex, thread_index = (int?)thread?.ThreadIndex,
                process = data.ProcessID, thread = data.ThreadID, time_qpc = data.TimeStampQPC,
                time_ns = relative, uncertainty_ns = uncertainty, activity = data.ActivityID, related_activity = data.RelatedActivityID,
                stack = head, payload });
#pragma warning restore CS0618
        }
        using var output = new FileStream(profile, FileMode.CreateNew, FileAccess.Write);
        var header = JsonSerializer.SerializeToUtf8Bytes(new { format = "hunin-eventpipe-v1", traceevent = "4.0.0", runtime = Environment.Version.ToString(),
            frequency, origin_qpc = origin, events_lost = log.EventsLost,
            clock_projection = "signed integer qpc difference scaled to nanoseconds; raw source ticks retained",
            providers = Environment.GetEnvironmentVariable("HUNIN_EVENTPIPE_PROVIDERS")?.Split(','),
            observed_providers = providers, stack_limit = MaxStackDepth, stack_truncation = "unknown at recording boundary",
            source_binding = symbols.Binding, warnings = Array.Empty<string>() });
        output.Write(header, 0, header.Length - 1);
        foreach (var (name, table) in new[]{ ("frames", frames), ("stacks", stacks), ("events", events) })
        {
            output.Write(Encoding.UTF8.GetBytes($",\"{name}\":["));
            table.Position = 0;
            table.CopyTo(output);
            output.WriteByte((byte)']');
        }
        output.WriteByte((byte)'}');
        output.Flush(true);
    }

    // traceevent assigns compact, non-negative indices. keep depth and
    // identity checks on disk instead of retaining a dictionary per event.
    static FileStream Scratch(string path, string suffix) =>
        new(path + "." + suffix, FileMode.CreateNew, FileAccess.ReadWrite, FileShare.None, 65536, FileOptions.DeleteOnClose);

    static int ReadSlot(FileStream slots, int index)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(index);
        long offset = (long)index * sizeof(int);
        if (offset >= slots.Length) return 0;
        slots.Position = offset;
        Span<byte> buffer = stackalloc byte[sizeof(int)];
        slots.ReadExactly(buffer);
        return BitConverter.ToInt32(buffer);
    }

    static void WriteSlot(FileStream slots, int index, int value)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(index);
        slots.Position = (long)index * sizeof(int);
        Span<byte> buffer = stackalloc byte[sizeof(int)];
        BitConverter.TryWriteBytes(buffer, value);
        slots.Write(buffer);
    }

    static string? EmptyNull(string? value) => string.IsNullOrEmpty(value) ? null : value;
}

using System;
using System.Diagnostics;
using System.Collections.Generic;
using System.IO;
using System.Text.Json;

public sealed class Hunin {
    private sealed class Status {
        public int retained { get; set; }
        public ulong dropped { get; set; }
        public bool complete { get; set; }
        internal bool many;
    }
    private readonly Dictionary<string, Status> status = new();
    private readonly List<object[]> rows = new();
    private int remaining = 960 * 1024;
    private bool invalid, finished;
    private static readonly System.Text.UTF8Encoding Utf8 = new(false, true);
    // count and export with the same escaping so a retained row cannot grow on disk.
    private static readonly JsonSerializerOptions Json = new() {
        Encoder = System.Text.Encodings.Web.JavaScriptEncoder.UnsafeRelaxedJsonEscaping
    };
    public Hunin() {
        var declarations = Environment.GetEnvironmentVariable("HUNIN_RECORDS");
        if (!string.IsNullOrEmpty(declarations))
            foreach (var line in declarations.Split('\n'))
                status.Add(line.Substring(1), new Status { many = line[0] == '+' });
        origin = Stopwatch.GetTimestamp();
    }
    private bool Fail() {
        invalid = true;
        return false;
    }
    private static void Encode(Utf8JsonWriter writer, object value, int depth) {
        if (writer.BytesPending + writer.BytesCommitted > 65536)
            throw new ArgumentException();
        switch (value) {
        case null:
            writer.WriteNullValue();
            break;
        case bool b:
            writer.WriteBooleanValue(b);
            break;
        case string s:
            if (s.Length > 65536 || Utf8.GetByteCount(s) > 65536)
                throw new ArgumentException();
            writer.WriteStringValue(s);
            break;
        case byte or sbyte or short or ushort or int or uint or long or ulong or float or double:
            JsonSerializer.Serialize(writer, value);
            break;
        case Dictionary<string, object> fields when depth <= 8 && fields.Count <= 256:
            writer.WriteStartObject();
            var keys = new HashSet<string>();
            foreach (var pair in fields) {
                if (pair.Key.Length > 128 || Utf8.GetByteCount(pair.Key) > 128 ||
                    !keys.Add(pair.Key))
                    throw new ArgumentException();
                writer.WritePropertyName(pair.Key);
                Encode(writer, pair.Value, depth + 1);
            }
            writer.WriteEndObject();
            break;
        case System.Collections.IList items when depth <= 8:
            writer.WriteStartArray();
            foreach (var item in items)
                Encode(writer, item, depth + 1);
            writer.WriteEndArray();
            break;
        default:
            throw new ArgumentException();
        }
    }
    public bool Record(string name, Dictionary<string, object> payload) {
        if (invalid || finished)
            return false;
        if (name == null || payload == null || !status.TryGetValue(name, out var s) || s.complete ||
            (!s.many && s.dropped != 0))
            return Fail();
        try {
            using var stream = new MemoryStream();
            using (
                var writer = new Utf8JsonWriter(stream, new JsonWriterOptions { Encoder = Json.Encoder }))
                Encode(writer, payload, 1);
            if (stream.Length > 65536)
                return Fail();
            int size = (int)stream.Length + JsonSerializer.SerializeToUtf8Bytes(name, Json).Length + 4;
            if (rows.Count == 256 || size > remaining) {
                s.dropped = checked(s.dropped + 1);
                return false;
            }
            remaining -= size;
            stream.Position = 0;
            rows.Add(new object[] { name, JsonSerializer.Deserialize<JsonElement>(stream) });
            s.retained++;
            s.complete = !s.many;
            return true;
        } catch (Exception) {
            return Fail();
        }
    }
    public bool Complete(string name) {
        if (invalid || finished)
            return false;
        if (name == null || !status.TryGetValue(name, out var s) || !s.many || s.complete)
            return Fail();
        s.complete = true;
        return true;
    }

    private readonly List<object[]> events = new();
    private readonly Dictionary<string, object[]> counters = new();
    private long dropped;
    private readonly long origin;

    private static long Elapsed(long start) => Stopwatch.GetElapsedTime(start).Ticks * 100;
    private void Add(string kind, string name, object value, string unit) {
        if (events.Count >= 1024) {
            dropped++;
            return;
        }
        events.Add(new object[] { kind, name, value, unit });
    }
    public void Mark(string name) => Add("mark", name, Elapsed(origin), "ns");
    public void Measure(string name, double value, string unit = "1") => Add("measure", name, value,
                                                                             unit);
    public void Counter(string name, long delta = 1) {
        if (counters.TryGetValue(name, out var row)) {
            row[2] = checked((long)row[2] + delta);
        } else if (events.Count < 1024) {
            Add("counter", name, delta, "count");
            counters[name] = events[^1];
        } else
            dropped++;
    }
    public void Span(string name, Action work) {
        var start = Stopwatch.GetTimestamp();
        try {
            work();
        } finally {
            Add("span", name, Elapsed(start), "ns");
        }
    }

    private static void Gate(string label, string expected) {
        Console.WriteLine(label + " " + Environment.GetEnvironmentVariable("HUNIN_CONTROL_TOKEN"));
        Console.Out.Flush();
        if (Console.ReadLine() != expected)
            throw new InvalidOperationException("invalid work gate");
    }
    public static void Run(Func<Hunin, object> work) {
        Gate("HUNIN_READY", "HUNIN_GO");
        var h = new Hunin();
        var output = work(h);
        var elapsed = Elapsed(h.origin);
        h.finished = true;
        var report =
            new Dictionary<string, object> { ["version"] = 1, ["duration_ns"] = elapsed,
                                             ["dropped"] = h.dropped, ["events"] = h.events,
                                             ["output"] = output };
        if (h.invalid)
            report["custom"] = null;
        else if (h.status.Count > 0)
            report["custom"] = new { h.rows, h.status };
        using (var file = File.Open(Environment.GetEnvironmentVariable("HUNIN_SDK_REPORT"),
                                    FileMode.CreateNew)) JsonSerializer.Serialize(file, report, Json);
        Gate("HUNIN_WORK_COMPLETE", "HUNIN_EXIT");
    }
}

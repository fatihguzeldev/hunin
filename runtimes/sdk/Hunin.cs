using System;
using System.Diagnostics;
using System.Collections.Generic;
using System.IO;
using System.Text.Json;

public sealed class Hunin {
    private readonly List<object[]> events = new();
    private readonly Dictionary<string, object[]> counters = new();
    private long dropped;
    private readonly long origin = Stopwatch.GetTimestamp();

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
        var report =
            new { version = 1, duration_ns = Elapsed(h.origin), h.dropped, h.events, output };
        using (var file = File.Open(Environment.GetEnvironmentVariable("HUNIN_SDK_REPORT"),
                                    FileMode.CreateNew)) JsonSerializer.Serialize(file, report);
        Gate("HUNIN_WORK_COMPLETE", "HUNIN_EXIT");
    }
}

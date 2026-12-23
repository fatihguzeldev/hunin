using System;
using System.IO;
using System.Text.Json;
using System.Collections.Generic;
using System.Diagnostics;

public static class Hunin {
    [ThreadStatic] private static long sequence;
    [ThreadStatic] private static string producer;
    private static readonly object gate = new();

    public static void Observe(string kind, string name, object value, string unit = "", string operation = "",
                               object fields = null, object links = null, string task = null) {
        var path = Environment.GetEnvironmentVariable("HUNIN_SDK");
        if (path == null) return;
        lock (gate) {
            producer ??= Guid.NewGuid().ToString();
            var row = new Dictionary<string,object> {
                ["kind"]=kind, ["name"]=name, ["value"]=value, ["unit"]=unit, ["operation"]=operation,
                ["pid"]=Environment.ProcessId, ["worker"]=Environment.CurrentManagedThreadId.ToString(),
                ["producer"]=producer, ["source_ns"]=Stopwatch.GetElapsedTime(0).Ticks * 100,
                ["clock"]="Stopwatch", ["sequence"]=++sequence, ["unix_ms"]=DateTimeOffset.UtcNow.ToUnixTimeMilliseconds()
            };
            if (fields != null) row["fields"] = fields;
            if (links != null) row["links"] = links;
            if (task != null) row["task"] = task;
            File.AppendAllText(path, JsonSerializer.Serialize(row) + "\n");
        }
    }
}

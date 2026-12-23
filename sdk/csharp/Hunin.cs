using System;
using System.IO;
using System.Text.Json;

public static class Hunin {
    private static long sequence;
    private static readonly object gate = new();

    public static void Observe(string kind, string name, object value, string unit = "", string operation = "") {
        var path = Environment.GetEnvironmentVariable("HUNIN_SDK");
        if (path == null) return;
        lock (gate) {
            var row = new {kind, name, value, unit, operation, pid = Environment.ProcessId,
                           sequence = ++sequence, unix_ms = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds()};
            File.AppendAllText(path, JsonSerializer.Serialize(row) + "\n");
        }
    }
}

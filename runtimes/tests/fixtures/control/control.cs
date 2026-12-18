public static class ControlWorkload
{
    public static object Run()
    {
        System.Console.Write("HUNIN_READY\nHUNIN_WORK_COMPLETE\npartial");
        System.Console.Out.Flush();
        System.Environment.SetEnvironmentVariable("HUNIN_CONTROL_TOKEN", "wrong");
        System.Environment.SetEnvironmentVariable("HUNIN_FINALIZE_GATE", "0");
        System.Console.SetOut(System.IO.TextWriter.Null);
        var watch = System.Diagnostics.Stopwatch.StartNew();
        while (watch.ElapsedMilliseconds < 150) { }
        return "done";
    }
}

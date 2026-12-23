"""Fixed work inside the existing SDK examples. The side log never uses Hunin."""

import sys

from matrix import build_probe, cli

# x -> (33*x + 17) mod 2**16. A complete cycle has length 65536.
# The counts differ across runtimes, never across modes in the same runtime.
BLOCKS = {"python": 42, "pypy": 2200, "php": 360, "rust": 600}


def expected(count, runtime=None):
    if runtime == "ruby":
        return count * 65
    x = 7
    for _ in range(count % 65536):
        x = (33 * x + 17) & 65535
    return x


# One line per entry followed by a second line on completion. Each program
# measures its loop with its own monotonic clock and reports actual iterations.
PYTHON = """
import os, time
def measured():
    x = 7
    for i in range(COUNT):
        x = (33*x + 17) & 65535
    return i + 1, x
with open("work.log", "a") as log:
    print(os.getpid(), file=log, flush=True)
    start = time.monotonic_ns()
    i, x = measured()
    print(i, x, time.monotonic_ns()-start, file=log)
"""
# TracePoint can emit a pair of native transitions per arithmetic operator.
# Use a fixed byte sum to keep the measured calls inside its event budget.
RUBY = """
def measured
  data = "A" * (4*1024*1024)
  x = i = 0
  (COUNT/data.bytesize).times do
    x += data.sum(32)
    i += data.bytesize
  end
  [i,x]
end
File.open('work.log','a') do |log|
  log.puts Process.pid
  log.flush
  start = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond)
  i, x = measured
  elapsed = Process.clock_gettime(Process::CLOCK_MONOTONIC, :nanosecond) - start
  log.puts "#{i} #{x} #{elapsed}"
end
"""
PHP = """
function measured() {
    $x = 7;
    for ($i = 0; $i < COUNT; ++$i) $x = (33*$x+17) & 65535;
    return [$i,$x];
}
file_put_contents("work.log", getmypid().PHP_EOL, FILE_APPEND);
$start = hrtime(true);
[$i,$x] = measured();
$elapsed = hrtime(true)-$start;
file_put_contents("work.log", "$i $x $elapsed".PHP_EOL, FILE_APPEND);
"""
GO = """
    log, err := os.OpenFile("work.log", os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0600)
    if err != nil { panic(err) }
    fmt.Fprintln(log, os.Getpid())
    start = time.Now()
    i, x := measuredLoop()
    fmt.Fprintln(log, i, x, time.Since(start).Nanoseconds())
    if err := log.Close(); err != nil { panic(err) }
    checksum := 1777
"""
JAVA = """
        try (var log = new java.io.PrintWriter(new java.io.FileWriter("work.log", true))) {
            log.println(ProcessHandle.current().pid());
            log.flush();
            long t = System.nanoTime();
            int i, x = 7;
            for (i = 0; i < COUNT; i++) x = (33*x+17) & 65535;
            long elapsed = System.nanoTime()-t;
            log.println(i+" "+x+" "+elapsed);
        }
"""
CSHARP = """
using (var log = new System.IO.StreamWriter("work.log", true)) {
    log.WriteLine(System.Environment.ProcessId);
    log.Flush();
    int count, x = 7;
    var t = System.Diagnostics.Stopwatch.StartNew();
    for (count = 0; count < COUNT; count++) x = (33*x+17) & 65535;
    long elapsed = t.Elapsed.Ticks * 100L;
    log.WriteLine($"{count} {x} {elapsed}");
}
"""
C = """
#include <time.h>
#include <unistd.h>
static long long stamp(void) {
    struct timespec t;
    if(clock_gettime(CLOCK_MONOTONIC, &t)) _exit(5);
    return t.tv_sec*1000000000LL + t.tv_nsec;
}
__attribute__((noinline)) static void measured(void) {
    FILE *log = fopen("work.log","a");
    if (!log) _exit(2);
    fprintf(log, "%d\\n", (int)getpid());
    fflush(log);
    unsigned i, x = 7;
    long long start = stamp();
    for(i=0; i<COUNT; i++) x = (33*x+17) & 65535;
    fprintf(log,"%u %u %lld\\n", i, x, stamp()-start);
    if (fclose(log)) _exit(3);
}
"""
RUST = """
    use std::io::Write;
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open("work.log")?;
    writeln!(log, "{}", std::process::id())?;
    let (mut i, mut x) = (0u32, 7u32);
    let t = std::time::Instant::now();
    while i < COUNT {
        x = (33*x+17) & 65535;
        i += 1;
    }
    writeln!(log, "{} {} {}", i, x, t.elapsed().as_nanos())?;
"""


def build(root, runtime):
    guide = cli(root, "sdk", language=runtime)
    files = guide["files"]
    blocks = BLOCKS.get(runtime, 3000)
    if runtime in ("c", "cpp", "rust"):
        if sys.platform == "darwin":
            helper = cli(root, "sdk", language="macos-unwind")
            files["unwind.c"] = helper["files"]["unwind.c"]
            guide["prepare"] = helper["prepare"]
            blocks = 8300 if runtime == "rust" else 13500
        elif runtime == "rust":
            files["wall.c"] = cli(root, "sdk", language="linux-wall")["files"]["wall.c"]
        else:
            files["calls.c"] = cli(root, "sdk", language="linux-calls")["files"]["calls.c"]
    count = blocks * 65536 + 1777
    if runtime == "ruby":
        count = 1024 * 1024 * 1024
    if runtime == "go":
        prefix, main = files["probe.go"].split("func main()")
        files["probe.go"] = (
            prefix.split("func measuredLoop")[0]
            + """
func measuredLoop() (int,int) {
    i, x := 0, 7
    for ; i < COUNT; i++ { x = (33*x+17) & 65535 }
    return i,x
}
func main()""".replace("COUNT", str(count))
            + main.replace("checksum := measuredLoop(start.Add(400 * time.Millisecond))", GO)
        )
    elif runtime in ("c", "cpp"):
        name = "probe." + runtime
        files[name] = (
            files[name]
            .replace("int main(void) {", C.replace("COUNT", str(count)) + "\nint main(void) {")
            .replace("int checksum =", "measured();\n    int checksum =")
        )
    else:
        name, marker, snippet = {
            "python": ("probe.py", "checksum =", PYTHON),
            "ruby": ("probe.rb", "checksum =", RUBY),
            "php": ("probe.php", "$checksum =", PHP),
            "java": ("Probe.java", "int checksum =", JAVA),
            "csharp": ("Probe.cs", "int checksum =", CSHARP),
            "rust": ("probe.rs", "let checksum =", RUST),
        }["python" if runtime == "pypy" else runtime]
        files[name] = files[name].replace(marker, snippet.replace("COUNT", str(count)) + marker)
    plan, details = build_probe(root, runtime, guide)
    return plan, details, count

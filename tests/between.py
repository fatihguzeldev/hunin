"""Control a bounded operation from outside the target's clock and profiler.

The observer creates each input only after reading the preceding response.
The output value depends on that input. This brackets execution in the same
host clock as Hunin's anchor without assuming a runtime's clock epoch.
"""

import json
import subprocess
import sys
import time

from repeated import require

PERIOD_MS = 100
INPUTS = (13, 21, 34)

# Append, never truncate, so a second entry or duplicate completion is visible.
HELPERS = {
    "python": (
        "probe.py",
        'observe("start"',
        """
import time
with open("entries", "a") as log:
    print("start", file=log)
for i in range(3):
    deadline = time.monotonic() + 15
    while not __import__("os").path.exists("in" + str(i)):
        if time.monotonic() > deadline: raise TimeoutError()
        time.sleep(.001)
    with open("in"+str(i)) as src, open("out"+str(i), "a") as dst:
        n = int(src.read())
        if n < 0: raise SystemExit(17)
        print(sum(range(n)), file=dst)
""",
    ),
    "javascript": (
        "probe.mjs",
        "observe('start'",
        """
import * as fs from 'node:fs';
fs.appendFileSync('entries', 'start\\n');
for (let k=0;k<3;k++){
  const until=Date.now()+15000;
  while(!fs.existsSync('in'+k)){
    if(Date.now() > until) throw Error('timeout');
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)),0,0,1);
  }
  const n=Number(fs.readFileSync('in'+k,'utf8'));
  if(n<0) { if(typeof Deno!=="undefined") Deno.exit(17); else process.exit(17); }
  let total=0;
  for(let j=0;j<n;j++) total+=j;
  fs.appendFileSync('out'+k, total+'\\n');
}
""",
    ),
    "ruby": (
        "probe.rb",
        "Hunin.observe('start'",
        """
File.write('entries', "start\\n", mode: 'a')
3.times do |k|
  15000.times do
    break if File.exist?("in#{k}")
    sleep 0.001
  end
  n = Integer(File.read("in#{k}"))
  exit 17 if n < 0
  File.write("out#{k}", (0...n).sum.to_s+"\\n", mode: 'a')
end
""",
    ),
    "php": (
        "probe.php",
        "hunin_observe('start'",
        """
file_put_contents('entries', "start\\n", FILE_APPEND);
for ($k=0;$k<3;$k++){
    for ($j=0;$j<15000 && !file_exists("in$k");$j++) usleep(1000);
    $n=(int)file_get_contents("in$k");
    if ($n<0) exit(17);
    file_put_contents("out$k", array_sum(range(0,$n-1))."\\n", FILE_APPEND);
}
""",
    ),
    "c": (
        "probe.c",
        "int main(void) {",
        """
    FILE *entry=fopen("entries", "a"); if(!entry) return 6;
    fprintf(entry,"start\\n"); fclose(entry);
    for(int k=0;k<3;k++){
        char path[32]; snprintf(path,sizeof(path),"in%d",k);
        FILE *f=NULL;
        for(int tries=0;tries<15000;tries++){
            f=fopen(path,"r");
            if(f) break;
#ifdef _WIN32
            Sleep(1);
#else
            usleep(1000);
#endif
        }
        int n, total=0; if(!f || fscanf(f,"%d",&n)!=1) return 5;
        fclose(f);
        if(n<0) return 17;
        for(int j=0;j<n;j++) total+=j;
        snprintf(path,sizeof(path),"out%d",k);
        f=fopen(path,"a"); if(!f) return 4;
        fprintf(f,"%d\\n",total); fclose(f);
    }
""",
    ),
    "rust": (
        "probe.rs",
        "fn main() -> std::io::Result<()> {",
        """
    use std::{io::Write, fs::OpenOptions};
    let append = |s:&str| OpenOptions::new().create(true).append(true).open(s);
    writeln!(append("entries")?, "start")?;
    for k in 0..3 {
        let path=format!("in{k}");
        for _ in 0..15000 {
            if std::path::Path::new(&path).exists() { break }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let n=std::fs::read_to_string(path)?.parse::<i32>().unwrap();
        if n<0 { std::process::exit(17); }
        writeln!(append(&format!("out{k}"))?, "{}", (0..n).sum::<i32>())?;
    }
""",
    ),
    "java": (
        "Probe.java",
        "throws Exception {",
        """
        java.nio.file.Files.writeString(java.nio.file.Path.of("entries"),"start\\n",CREATE,APPEND);
        for(int k=0;k<3;k++){
            var path=java.nio.file.Path.of("in"+k);
            for(int j=0; j<15000 && !java.nio.file.Files.exists(path);j++) Thread.sleep(1);
            int n=Integer.parseInt(java.nio.file.Files.readString(path)), total=0;
            if(n<0) System.exit(17);
            for(int j=0;j<n;j++) total+=j;
            java.nio.file.Files.writeString(java.nio.file.Path.of("out"+k),total+"\\n",CREATE,APPEND);
        }
""",
    ),
    "csharp": (
        "Probe.cs",
        'Hunin.Observe("start"',
        """
System.IO.File.AppendAllText("entries","start\\n");
for(int k=0;k<3;k++){
    string path="in"+k;
    for(int j=0;j<15000 && !System.IO.File.Exists(path);j++) System.Threading.Thread.Sleep(1);
    int n=int.Parse(System.IO.File.ReadAllText(path)), total=0;
    if(n<0) System.Environment.Exit(17);
    for(int j=0;j<n;j++) total+=j;
    System.IO.File.AppendAllText("out"+k,total+"\\n");
}
""",
    ),
    "go": (
        "probe.go",
        "start := time.Now()",
        """
    put := func(path string,v any) {
        f,err:=os.OpenFile(path,os.O_APPEND|os.O_CREATE|os.O_WRONLY,0600)
        if err != nil {panic(err)}
        fmt.Fprintln(f,v)
        f.Close()
    }
    put("entries","start")
    for k:=0;k<3;k++ {
        path:=fmt.Sprintf("in%d",k)
        for j:=0;j<15000;j++ {
            if _,err:=os.Stat(path); err==nil {break}
            time.Sleep(time.Millisecond)
        }
        raw,err:=os.ReadFile(path)
        if err!=nil {panic(err)}
        var n,total int
        if _,err:=fmt.Sscan(string(raw),&n); err!=nil {panic(err)}
        if n<0 {os.Exit(17)}
        for j:=0;j<n;j++ {total+=j}
        put(fmt.Sprintf("out%d",k),total)
    }
""",
    ),
}


def instrument(runtime, files, argv):
    family = {
        "node": "javascript",
        "deno": "javascript",
        "bun": "javascript",
        "cpp": "c",
        "pypy": "python",
    }.get(runtime, runtime)
    name, marker, code = HELPERS[family]
    if family == "javascript":
        name = argv[-1]
        if runtime == "deno":
            argv.insert(2, "--allow-read=./in0,./in1,./in2")
    if family == "c":
        if runtime == "cpp":
            name = "probe.cpp"
        files[name] = (
            "#ifdef _WIN32\n#include <windows.h>\n#else\n#include <unistd.h>\n#endif\n"
            + files[name]
        )
    if family == "java":
        files[name] = "import static java.nio.file.StandardOpenOption.*;\n" + files[name]
    require(files[name].count(marker) == 1, f"ambiguous entry in {name}")
    body = marker + code if marker.endswith("{") else code + marker
    files[name] = files[name].replace(marker, body)


def wait_for(path, expected):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        try:
            value = path.read_text()
        except (FileNotFoundError, PermissionError):
            value = ""
        if value:
            require(value == expected, f"unexpected {path.name}: {value!r}")
            return
        time.sleep(0.001)
    raise TimeoutError(f"missing {path.name}")


def ready(root):
    wait_for(root / "entries", "start\n")


def reset(root):
    for name in ["entries", *[f"{s}{i}" for s in ("in", "out") for i in range(3)]]:
        (root / name).unlink(missing_ok=True)


def release(root, request):
    ready(root)
    time.sleep(0.11)
    log = []
    for i, n in enumerate(INPUTS):
        time.sleep(0.023)
        scratch = root / "next-input"
        scratch.write_text(str(n))
        before = time.monotonic_ns()
        scratch.rename(root / f"in{i}")
        wait_for(root / f"out{i}", str(sum(range(n))) + "\n")
        after = time.monotonic_ns()
        log.append([before, after, n, sum(range(n))])
    with (root / f"{request}.witness").open("x") as f:
        json.dump(log, f)
    return log


def direct(cli, root, base):
    reset(root)
    with subprocess.Popen(
        base["argv"], cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE
    ) as child:
        try:
            ready(root)
            original = cli(
                root,
                "preview",
                plan=dict(pid=child.pid, mode="attach", interval_ms=PERIOD_MS, duration_ms=350),
            )
            release(root, "direct")
            out, err = child.communicate(timeout=30)
            require(child.returncode == 0 and out.strip() == b"1777", str(err[:300]))
            ready(root)
            return original
        finally:
            if child.poll() is None:
                child.kill()


def confirm(metrics, anchor, log):
    require(
        anchor["clock"] in ("mach_absolute_time", "CLOCK_MONOTONIC", "QueryPerformanceCounter"),
        "unknown sampling clock",
    )
    require(
        [op[2] for op in log] == list(INPUTS) and all(a[1] < b[0] for a, b in zip(log, log[1:])),
        "wrong operation sequence",
    )
    evidence = []
    for metric in ("cpu_time", "resident_memory"):
        rows = [row for row in metrics if row["name"] == metric]
        require(
            all(a["time_ns"] <= b["read_start_ns"] for a, b in zip(rows, rows[1:])),
            "non-monotonic readings",
        )
        require(
            all(r["sampling_period_ns"] == PERIOD_MS * 1_000_000 for r in rows),
            "wrong declared sample period",
        )
        for start, end, n, answer in log:
            require(start < end and answer == sum(range(n)), "wrong independent answer")
            lo = start - anchor["host_ns"] + anchor["session_lower_ns"]
            hi = end - anchor["host_ns"] + anchor["session_upper_ns"]
            for left, right in zip(rows, rows[1:]):
                if left["time_ns"] < lo <= hi < right["read_start_ns"]:
                    evidence.append(
                        dict(
                            name=metric,
                            n=n,
                            lower=lo,
                            upper=hi,
                            prior=left["time_ns"],
                            following=right["read_start_ns"],
                        )
                    )
                    break
        require(any(e["name"] == metric for e in evidence), f"no bracket in {metric}")
    return evidence


def verify(cli, root, trial, request):
    path = root / f"{request}.witness"
    require(
        path.is_file() and not path.is_symlink() and path.stat().st_size <= 4096,
        "missing or invalid independent witness",
    )
    log = json.loads(path.read_text())
    boundary = trial["boundary"]
    require(
        log == boundary["operations"] and boundary["entries"] == ["start"],
        "changed independent witness or extra execution",
    )
    handle = trial["recording"]
    execution = cli(root, "get", id=handle)["summary"]["execution"]
    results = cli(root, "query", id=handle, source="process", limit=1000)
    rows = [
        r
        for r in results["rows"]
        if r["pid"] == execution["pid"] and r["target"] == execution["target"]
    ]
    require(
        boundary["gaps"] == confirm(rows, execution["clock_anchor"], log),
        "changed process intervals",
    )


def fail_separately(cli, root, prepared):
    """One failed driver must prevent application entry. One failed application
    must remain distinguishable after the same driver succeeds.
    """
    reset(root)
    (root / "in0").write_text("-1")
    driver = root / "driver.py"
    driver.write_text(
        'import sys\nwith open("drivers","a") as f: print(sys.argv[1],file=f)\n'
        "if sys.argv[1]=='0': sys.stdout.write('ready')\nsys.exit(int(sys.argv[1]))\n"
    )
    receipts = {}
    for phase, code in (("ready", 19), ("measure", 0)):
        probe = dict(
            argv=[sys.executable, str(driver), str(code)],
            cwd=str(root),
            checks={"exit_code": 0, "stdout": "ready"},
            sources=[],
        )
        method = dict(
            cases=[
                dict(
                    name="probe",
                    plan=prepared,
                    preparation=dict(scope="case", ready=probe, max_probes=1, timeout_ms=15000),
                )
            ]
        )
        approval = cli(root, "schedule", method=method)
        owner = cli(root, "experiment", request="fail-" + phase, method=method, preview=approval)[
            "id"
        ]
        result = cli(root, "wait", id=owner, timeout_ms=45000, expect_failure=True)
        require(result["status"] == "failed", "failure masked")
        slot = result["positions"][0]
        require(len(result["history"]) == 1, "failure lost or retried")
        actual = result["history"][0]["actual"]
        require(
            actual["phase"] == phase and actual["exit_code"] == (code or 17),
            f"wrong phase: {actual.get('phase')} {actual.get('exit_code')}",
        )
        require(actual["recording"] == slot["recordings"][-1], "wrong attempt")
        if code:
            require(
                slot["status"] == "preparation_failed" and len(slot["recordings"]) == 1,
                "application attempted after driver failure",
            )
            require(not (root / "entries").exists(), "work after driver failure")
        else:
            require(
                len(slot["recordings"]) == 2 and actual["preparation"] == "passed",
                "application outcome charged to driver",
            )
            ready(root)
        receipts[phase] = dict(owner=owner, recording=actual["recording"], exit=actual["exit_code"])
    require((root / "drivers").read_text().splitlines() == ["19", "0"], "driver launched again")
    reset(root)
    return receipts


def verify_failures(cli, root, receipts):
    for phase, code in (("ready", 19), ("measure", 17)):
        receipt = receipts[phase]
        result = cli(root, "get", id=receipt["owner"], expect_failure=True)
        failed = cli(root, "get", id=receipt["recording"], expect_failure=True)
        require(
            failed["experiment"] == result["id"]
            and failed["phase"] == phase
            and failed["id"] == result["positions"][0]["recordings"][-1]
            and failed["summary"]["execution"]["exit_code"] == receipt["exit"] == code,
            "failure lost its phase or trial identity",
        )

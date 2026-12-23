"""Record host evidence. A successful smoke check alone never marks support verified.

Windows native prepared/combined runs require a matching PDB and HUNIN_TEST_ETW=system.
This opts into tracing all local processes and retaining the ETL during the check.
"""

import argparse
from contextlib import nullcontext
import json
import hashlib
import shutil
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
import time

import between
from workspace import BIN
from repeated import compare_reopened, require
from browser_matrix import prepare_browser, exercise_browser

HOSTS = ("Linux", "Darwin", "Windows")
RUNTIMES = (
    "python",
    "pypy",
    "node",
    "deno",
    "bun",
    "chromium",
    "firefox",
    "c",
    "cpp",
    "rust",
    "csharp",
    "go",
    "java",
    "php",
    "ruby",
    "safari",
)
WEB = ("node", "deno", "bun", "chromium", "firefox", "safari")
MODES = ("launch", "attach", "prepared", "combined")


def inventory():
    for host in HOSTS:
        for runtime in RUNTIMES:
            if runtime == "safari" and host != "Darwin":
                continue
            for mode in MODES:
                languages = ("js", "ts") if runtime in WEB else ("default",)
                yield {
                    "host": host,
                    "runtime": runtime,
                    "mode": mode,
                    "variants": {lang: {"support": "unknown"} for lang in languages},
                }


def cli(root, operation, *, expect_failure=False, **options):
    cmd = [str(BIN), "--project", str(root / "project"), "--json", operation, "-"]
    result = subprocess.run(
        cmd, input=json.dumps(options), capture_output=True, encoding="utf-8", timeout=45
    )
    if result.returncode != int(expect_failure):
        detail = json.loads(result.stdout or result.stderr.splitlines()[-1])
        raise RuntimeError(str(detail.get("summary", detail))[:1000])
    return json.loads(result.stdout)


def tool_path(name):
    choices = [name]
    if sys.platform == "win32":
        choices += {
            "cl.exe": ["clang-cl.exe"],
            "python": ["python3", "py"],
            "pypy3": ["pypy"],
        }.get(name, [])
    for choice in choices:
        path = shutil.which(choice)
        if path:
            return str(Path(path).absolute())
    raise FileNotFoundError("missing " + " or ".join(choices))


def interpreter(runtime, launcher):
    # A launcher can exec a different image, or select another implementation.
    # Run the target with its own reported executable for both attach and launch.
    if runtime in ("python", "pypy"):
        expected = "PyPy" if runtime == "pypy" else "CPython"
        args = [
            "-c",
            "import json,platform,sys; print(json.dumps([sys.executable,platform.python_implementation(),platform.python_version()]))",
        ]
    else:
        expected = runtime
        args = [
            "eval" if runtime == "deno" else "-e",
            "console.log(JSON.stringify(typeof Deno !== 'undefined' ? [Deno.execPath(), 'deno', Deno.version.deno] : "
            "typeof Bun !== 'undefined' ? [process.execPath, 'bun', Bun.version] : "
            "[process.execPath, process.release.name, process.versions.node]))",
        ]
    path, actual, version = json.loads(subprocess.check_output([launcher, *args], timeout=10))
    if actual != expected:
        raise RuntimeError(f"{launcher} selected {actual}, expected {expected}")
    if not version or not Path(path).is_absolute() or not Path(path).is_file():
        raise RuntimeError(f"unidentified interpreter from {launcher}")
    return path, dict(implementation=actual, version=[version], launcher=launcher)


def tool_version(tool, runtime):
    if Path(tool).name.lower() == "cl.exe":
        # cl prints its compiler banner on stderr when invoked without input.
        flags = []
    else:
        flags = ["version" if runtime == "go" else "--version"]
    info = subprocess.run(
        [tool, *flags], capture_output=True, text=True, errors="replace", timeout=10, check=True
    )
    return (info.stdout or info.stderr).strip().splitlines()[:3]


# Keep managed and interpreted targets alive over several sample periods.
# The control transcript also checks the unchanged command outside Hunin.
def prepare(root, runtime, variant, *, controls=False, customize=None):
    guide = cli(root, "sdk", language=runtime)
    files = guide["files"]
    if runtime in WEB:
        js = files.pop("probe.mjs")
        name = "probe.mts" if variant == "ts" else "probe.mjs"
        files[name] = js.replace(
            "let checksum",
            (
                "function measured() { const end = Date.now() + 450; while (Date.now() < end) {} }\nmeasured();\nlet checksum"
                + (": number" if variant == "ts" else "")
            ),
        )
        args = guide["plan"]["argv"]
        args[-1] = name
        if runtime == "node" and variant == "ts":
            args.insert(1, "--experimental-strip-types")
    elif runtime in ("python", "pypy"):
        files["probe.py"] = files["probe.py"].replace(
            "    return sum",
            "    import time\n    open('python.ready', 'wb').close()\n    deadline=time.monotonic()+0.45\n    while time.monotonic()<deadline: pass\n    return sum",
        )
    elif runtime in ("c", "cpp"):
        name = "probe.c" if runtime == "c" else "probe.cpp"
        files[name] = (
            "#include <time.h>\n"
            + ('extern "C" ' if runtime == "cpp" else "")
            + "void measured(void){clock_t t=clock();while(clock()-t<CLOCKS_PER_SEC*3/2){}}\n"
            + files[name].replace("int checksum", "measured(); int checksum")
        )
    elif runtime == "rust":
        files["probe.rs"] = (
            '#[unsafe(no_mangle)] #[inline(never)] pub extern "C" fn measured(){let t=std::time::Instant::now();while t.elapsed().as_millis()<1500 {}}\n'
            + files["probe.rs"].replace("let checksum", "measured(); let checksum")
        )
    elif runtime == "ruby":
        files["probe.rb"] = "def measured; sleep(0.45); end\n" + files["probe.rb"].replace(
            "checksum =", "measured\nchecksum ="
        )
    elif runtime == "php":
        files["probe.php"] = files["probe.php"].replace(
            "$checksum =", "function measured(){usleep(450000);} measured();\n$checksum ="
        )
    elif runtime == "java":
        files["Probe.java"] = (
            files["Probe.java"]
            .replace(
                "public class Probe {",
                "public class Probe {\n    static void measured() { long end=System.nanoTime()+450000000; while (System.nanoTime()<end) {} }",
            )
            .replace("int checksum", "measured(); int checksum")
        )
    elif runtime == "csharp":
        files["Probe.cs"] = (
            files["Probe.cs"].replace("int checksum", "Fixture.Measured();\nint checksum")
            + """
static class Fixture {
    [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
    public static void Measured() {
        var clock = System.Diagnostics.Stopwatch.StartNew();
        while (clock.ElapsedMilliseconds < 450) {}
    }
}
"""
        )
    if runtime in ("c", "cpp") and sys.platform == "linux":
        files["calls.c"] = cli(root, "sdk", language="linux-calls")["files"]["calls.c"]
    if runtime == "rust" and sys.platform == "linux":
        files["wall.c"] = cli(root, "sdk", language="linux-wall")["files"]["wall.c"]
    if customize:
        customize(runtime, files, guide["plan"]["argv"])
    if controls:
        between.instrument(runtime, files, guide["plan"]["argv"])
    return build_probe(root, runtime, guide)


def build_probe(root, runtime, guide):
    files = guide["files"]
    for path, data in files.items():
        (root / path).write_bytes(data.encode())
    build = guide["build"]
    prebuild = None
    if build:
        build[0] = tool_path(build[0])
        if "unwind.c" in files:
            prebuild = guide["prepare"]
            build += ["-Clink-arg=unwind.o"] if runtime == "rust" else ["unwind.o"]
        if "wall.c" in files:
            prebuild = [tool_path("cc"), "-O2", "-fPIC", "-c", "wall.c", "-o", "wall.o"]
            build += [
                "-C",
                "force-frame-pointers=yes",
                "-C",
                "link-arg=wall.o",
                "-C",
                "link-arg=-lc",
            ]
        if "calls.c" in files:
            prebuild = [tool_path("cc"), "-c", "calls.c", "-o", "calls.o"]
            build += ["-rdynamic", "-finstrument-functions", "calls.o", "-ldl"]
        if prebuild:
            subprocess.run(prebuild, cwd=root, check=True, timeout=30)
        if runtime == "csharp":
            build += ["--disable-build-servers", "-p:UseSharedCompilation=false"]
        subprocess.run(build, cwd=root, timeout=90, capture_output=True, check=True)
    plan = guide["plan"]
    plan.update(cwd=str(root), inputs=list(files), interval_ms=40, preparation_ms=30000)
    if runtime in ("c", "cpp", "rust", "go"):
        # Windows CreateProcess resolves a relative image before applying cwd.
        plan["argv"][0] = str((root / plan["argv"][0]).resolve(strict=True))
    else:
        plan["argv"][0] = tool_path(plan["argv"][0])
    if prebuild:
        plan["inputs"].append(prebuild[-1])
    for path in ("probe.pdb", "probe.dSYM/Contents/Resources/DWARF/probe"):
        if (root / path).is_file():
            plan["inputs"].append(path)
    if runtime == "csharp":
        plan["inputs"] += ["out/Probe.dll", "out/Probe.deps.json", "out/Probe.runtimeconfig.json"]
        if (root / "out/Probe.pdb").is_file():
            plan["inputs"].append("out/Probe.pdb")
    if runtime == "java":
        plan["inputs"] += ["Probe.class", "Hunin.class"]
    if runtime in ("python", "pypy", "node", "deno", "bun"):
        plan["argv"][0], versions = interpreter(runtime, plan["argv"][0])
    else:
        versions = dict(version=tool_version((build or plan["argv"])[0], runtime))
    if runtime == "java":
        versions["runtime_version"] = tool_version(plan["argv"][0], runtime)
    metadata = dict(
        tool=(build or plan["argv"])[0],
        **versions,
        build=build,
        prebuild=prebuild,
        sdk=guide["bundle_sha256"],
        inputs={
            name: hashlib.sha256((root / name).read_bytes()).hexdigest() for name in plan["inputs"]
        },
    )
    return plan, metadata


def profile_evidence(root, handle, profile, execution):
    # Metadata, idle samples and unresolved stacks are not workload observations.
    kind, function = {
        "python.wall": ("sample", "measured_work"),
        "linux.calls": ("sample", "measured"),
        "linux.wall": ("sample", "measured"),
        "macos.sample": ("macos.sample.aggregate", "measured"),
        "windows.etw": ("windows.etw.sample", "measured"),
        "node.cpu": ("cpuprofile.sample", "measured"),
        "deno.cpu": ("cpuprofile.sample", "measured"),
        "bun.cpu": ("cpuprofile.sample", "measured"),
        "go.cpu": ("pprof.sample", "main.measuredLoop"),
        "hotspot.jfr": ("jfr.sample", "Probe.measured"),
        "coreclr.eventpipe": ("eventpipe.sample", "Fixture.Measured()"),
        "ruby.calls": ("total", "measured"),
        "php.calls": ("total", "measured"),
    }[profile]
    where = dict(kind=kind)
    if profile in (
        "windows.etw",
        "linux.calls",
        "linux.wall",
        "python.wall",
        "ruby.calls",
        "php.calls",
    ):
        where.update(pid=execution["pid"], target=execution["target"])
    if kind == "cpuprofile.sample":
        where.update(pid=execution["pid"], worker="0")
    if kind == "eventpipe.sample":
        where.update(pid=execution["pid"])
    query = dict(where=where)
    if kind == "total":
        where.update(name=function, unit="calls", value=1, complete=True)
    else:
        query["anywhere"] = function
    matches = cli(root, "query", id=handle, source=profile, query=query, limit=1)
    if not matches["rows"]:
        return None
    row = matches["rows"][0]
    if any(row.get(k) != v for k, v in where.items()):
        return None
    evidence = dict(kind=kind, function=function, matches=matches["result"]["included"])
    for key in ("pid", "target", "worker", "value", "unit", "sites", "calls"):
        if key in row:
            evidence[key] = row[key]
    if kind != "total":
        frame = next((f for f in row["stack"] if f.get("name") == function), None)
        if not frame or (profile == "windows.etw" and not frame.get("build")):
            return None
        evidence["frame"] = frame
    return evidence


def rejected(root, request, review, plan, reason="reviewed inputs"):
    try:
        cli(root, "record", plan=plan, request=request, preview=review)
    except RuntimeError as error:
        require(reason in str(error), str(error))
        return
    raise ValueError("a stale preview started work")


def exercise(root, runtime, mode, base, *, request=None, previous=None):
    plan = dict(base)
    plan["sources"] = ["process"]
    process = None
    profile = None
    if previous:
        between.reset(root)
    if mode == "launch":
        plan["mode"] = "launch"
        plan["checks"] = {"stdout": base["checks"]["stdout"], "exit_code": 0}
    elif mode == "attach":
        if runtime in ("python", "pypy"):
            (root / "python.ready").unlink(missing_ok=True)
        process = subprocess.Popen(
            base["argv"], cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE
        )
        plan = {"pid": process.pid, "mode": "attach", "interval_ms": 20, "duration_ms": 120}
    else:
        if mode == "combined":
            plan["sources"].append("sdk")
        else:
            plan["checks"] = {"stdout": base["checks"]["stdout"], "exit_code": 0}
        profile = {
            "go": "go.cpu",
            "python": "python.wall",
            "pypy": "python.wall",
            "node": "node.cpu",
            "deno": "deno.cpu",
            "bun": "bun.cpu",
            "ruby": "ruby.calls",
            "php": "php.calls",
            "java": "hotspot.jfr",
            "csharp": "coreclr.eventpipe",
        }.get(runtime)
        if sys.platform == "linux" and runtime in ("c", "cpp"):
            profile = "linux.calls"
        if runtime == "rust" and sys.platform == "linux":
            profile = "linux.wall"
        if runtime in ("c", "cpp", "rust"):
            if sys.platform == "darwin":
                profile = "macos.sample"
            if sys.platform == "win32":
                if os.getenv("HUNIN_TEST_ETW") != "system":
                    return dict(
                        support="blocked",
                        reason="HUNIN_TEST_ETW=system required for machine-wide ETW capture and ETL retention",
                    )
                if "probe.pdb" not in plan["inputs"]:
                    return dict(
                        support="blocked", reason="native ETW attribution requires probe.pdb"
                    )
                plan["etw_scope"] = "system"
                profile = "windows.etw"
        if profile is None:
            return {
                "support": "missing implementation",
                "reason": "no selected independent code source for this runtime",
            }
        plan["sources"].append(profile)
        if runtime == "deno":
            plan["argv"] = [*plan["argv"][:2], "--allow-sys=inspector", *plan["argv"][2:]]
        if profile.endswith(".calls"):
            plan["function"] = "measured"
        if runtime == "php" and os.getenv("HUNIN_XDEBUG"):
            plan["xdebug"] = os.environ["HUNIN_XDEBUG"]
        if runtime == "java" and shutil.which("jfr"):
            plan["jfr_tool"] = str(Path(tool_path("jfr")).resolve())
        if runtime == "csharp" and os.getenv("HUNIN_TRACE_EXPORT"):
            plan["eventpipe_tool"] = os.environ["HUNIN_TRACE_EXPORT"]
    try:
        if previous:
            plan["interval_ms"] = between.PERIOD_MS
            if process:
                plan["duration_ms"] = 350
                between.ready(root)
                require(process.pid != previous["binding"]["target"]["pid"], "replacement PID reused")
                rejected(root, "stale", previous, plan)
        elif process and runtime in ("python", "pypy"):
            # A launcher may exec the real interpreter after Popen returns.
            deadline = time.monotonic() + 5
            while not (root / "python.ready").is_file():
                if process.poll() is not None or time.monotonic() >= deadline:
                    raise ValueError("interpreter did not reach measured work before attach")
                time.sleep(0.001)
        review = cli(root, "preview", plan=plan)
        if not review["admissible"]:
            return {"support": "blocked", "sources": review["sources"]}
        if previous and mode == "prepared":
            fixture = root / plan["inputs"][0]
            original = fixture.read_bytes()
            try:
                fixture.write_bytes(original + b"\n")
                rejected(root, "modified", review, plan)
                fixture.unlink()
                rejected(root, "missing", review, plan, reason="cannot resolve input")
                require(not (root / "entries").exists(), "unexpected work on stale inputs")
            finally:
                fixture.write_bytes(original)
            failures = between.fail_separately(cli, root, plan)
        handle = cli(root, "record", plan=plan, request=request or mode, preview=review)["id"]
        if previous:
            log = between.release(root, request or mode)
        item = cli(root, "wait", id=handle, timeout_ms=30000)
        if process and process.poll() is not None:
            raise ValueError("target did not survive detach")
    finally:
        if process:
            try:
                stdout, stderr = process.communicate(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                raise
            if process.returncode or stdout.strip() != b"1777":
                raise ValueError("independent attach output mismatch")
    summary = item["summary"]
    check = summary["checks"]
    execution = summary["execution"]
    pid = plan["pid"] if process else execution["pid"]
    metrics = cli(root, "query", id=handle, source="process", limit=1000)["rows"]
    metrics = [r for r in metrics if r["pid"] == pid and r["target"] == execution["target"]]
    counts = {
        name: len(
            {row["time_ns"] for row in metrics if row["name"] == name and row["value"] is not None}
        )
        for name in ("cpu_time", "resident_memory")
    }
    verified_output = process is not None or (len(check) >= 2 and all(c["passed"] for c in check))
    passed = (
        min(counts.values()) >= 2
        and verified_output
        and item["status"] == ("stopped" if process else "complete")
    )
    result = {
        "recording": handle,
        "support": "unknown",
        "smoke": passed,
        "counts": counts,
        "application_output": verified_output,
        "sources": [
            {k: s[k] for k in ("id", "status", "reason", "observations")}
            for s in summary["sources"]
        ],
        "mode": plan["mode"],
        "launches": review["effects"]["launches"],
        "profile": profile,
        "program": review["binding"].get("program"),
        "options": plan.get("argv"),
        "execution": execution["target"],
        "pid": pid,
    }
    if previous:
        between.ready(root)
        result["boundary"] = dict(
            operations=log,
            gaps=between.confirm(metrics, execution["clock_anchor"], log),
            entries=(root / "entries").read_text().splitlines(),
            previous_target=previous["binding"]["target"] if process else None,
            stale_attach_rejected=bool(process),
            changed_and_missing_inputs_rejected=mode == "prepared",
            failures=failures if mode == "prepared" else None,
        )
    if profile:
        if profile == "windows.etw":
            result["etw_scope"] = plan["etw_scope"]
        status = next(s for s in summary["sources"] if s["id"] == profile)
        result["code"] = (
            profile_evidence(root, handle, profile, execution) if status["observations"] else None
        )
        result["smoke"] &= bool(result["code"])
    if mode == "combined":
        sdk = cli(root, "query", id=handle, source="sdk")["rows"]
        result["sdk_agrees"] = any(
            e.get("name") == "checksum"
            and e.get("value") == 1777
            and e.get("pid") == pid
            and e.get("target") == execution["target"]
            for e in sdk
        )
        result["smoke"] &= result["sdk_agrees"]
    return result


def receipt(root, recording):
    item = cli(root, "get", id=recording)
    details = {key: item[key] for key in ("version", "status", "summary", "originals")}
    return hashlib.sha256(json.dumps(details, sort_keys=True).encode()).hexdigest()


def verify(directory):
    # Never take executables, CLI operations or project paths from a report.
    os.environ["HUNIN_PERMISSIONS"] = "read"
    folder = directory.resolve(strict=True)
    report = json.loads((folder / "matrix.json").read_text(encoding="utf8"))
    require(report["binary"] == hashlib.sha256(BIN.read_bytes()).hexdigest(), "wrong Hunin build")
    repeat = report.get("repeat", False)
    require(isinstance(repeat, bool), "invalid repeat setting")
    seen = set()
    comparisons = 0
    for row, expected in zip(report["results"], inventory(), strict=True):
        require(
            all(row[k] == expected[k] for k in ("host", "runtime", "mode"))
            and row["variants"].keys() == expected["variants"].keys(),
            "unexpected matrix entry",
        )
        for variant, evidence in row["variants"].items():
            # Older reports only indicate a repeat in the individual result.
            requested = repeat and row["mode"] == "combined" and evidence.get("smoke")
            paired = requested or "repeat" in evidence or "comparison" in evidence
            if "recording" not in evidence:
                require(not paired and not evidence.get("smoke"), "missing recording")
                continue
            if paired:
                trial = evidence.get("repeat")
                require(isinstance(trial, dict) and "recording" in trial, "missing repeat recording")
                require(isinstance(evidence.get("comparison"), dict), "missing comparison details")
            require(row["host"] == report["host"], "unexpected recording host")
            root = folder / f'{row["runtime"]}-{variant}'
            require(root.resolve() == root and not (root / "project").is_symlink(), "moved project")
            before = cli(root, "status")["revision"]
            for trial in (evidence, evidence.get("repeat", {})):
                if "recording" in trial:
                    handle = trial["recording"]
                    require(handle not in seen, "duplicate recording")
                    seen.add(handle)
                    require(receipt(root, handle) == trial["receipt"], "recording receipt changed")
                    if report.get("controls"):
                        between.verify(cli, root, trial, row["mode"] if trial is evidence else "repeat")
                        if row["mode"] == "prepared" and report.get("failure_controls"):
                            between.verify_failures(cli, root, trial["boundary"]["failures"])
            if paired:
                saved = evidence["comparison"]
                observed = compare_reopened(cli, root, evidence, evidence["repeat"], saved=saved)
                require(saved == observed, "changed saved operation comparison")
                comparisons += 1
            require(cli(root, "status")["revision"] == before, "verification changed the project")
    require(seen, "no retained recordings")
    print(json.dumps({"receipts": len(seen), "comparisons": comparisons, "matched": True}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--controls", action="store_true",
                        help="independent inter-sample, stale attach and input controls on CLI workloads")
    parser.add_argument("--run", nargs="+", choices=RUNTIMES, default=[])
    parser.add_argument("--modes", nargs="+", choices=MODES, default=MODES)
    parser.add_argument("--retain", type=Path, help="keep projects and evidence in a new directory")
    parser.add_argument("--verify", type=Path, help="reopen retained receipts and comparisons read-only")
    parser.add_argument(
        "--require-passing", action="store_true",
        help="exit unsuccessfully after reporting any selected smoke check that did not pass",
    )
    parser.add_argument(
        "--repeat",
        action="store_true",
        help="repeat each combined recording and compare saved operation durations",
    )
    parser.add_argument(
        "--journal", type=Path, help="append each attempted mode to a new JSON Lines file"
    )
    args = parser.parse_args()
    if args.controls and (not args.run or {"chromium", "safari", "firefox"}.intersection(args.run)):
        parser.error("--controls requires non-browser runtimes")
    if args.require_passing and not args.run:
        parser.error("--require-passing requires --run")
    if args.verify:
        if args.run or args.retain or args.journal or args.repeat or args.modes != MODES:
            parser.error("--verify cannot be combined with capture options")
        return verify(args.verify)
    if args.retain:
        if not args.run:
            parser.error("--retain requires --run")
        args.retain = args.retain.resolve()
        args.retain.mkdir(mode=0o700, exist_ok=False)
        if not args.journal:
            args.journal = args.retain / "attempts.jsonl"
    if args.repeat and "combined" not in args.modes:
        parser.error("--repeat requires combined mode")
    if args.journal:
        args.journal.touch(mode=0o600, exist_ok=False)
    binary = hashlib.sha256(BIN.read_bytes()).hexdigest() if args.run else None

    def journal(row, variant):
        if args.journal:
            with args.journal.open("a", encoding="utf8") as f:
                print(
                    json.dumps(
                        {
                            "binary": binary,
                            "host": row["host"],
                            "runtime": row["runtime"],
                            "mode": row["mode"],
                            "variant": variant,
                            "result": row["variants"][variant],
                        }
                    ),
                    file=f,
                )

    rows = list(inventory())
    host = platform.system()
    for runtime in dict.fromkeys(args.run):
        selected = [
            r
            for r in rows
            if r["runtime"] == runtime and r["host"] == host and r["mode"] in args.modes
        ]
        if not selected:
            parser.error("no matching host")
        for variant in selected[0]["variants"]:
            if args.retain:
                destination = args.retain / f"{runtime}-{variant}"
                destination.mkdir(mode=0o700)
                location = nullcontext(destination)
            else:
                location = tempfile.TemporaryDirectory()
            with location as tmp:
                root = Path(tmp)
                browser = runtime in ("chromium", "firefox", "safari")
                try:
                    cli(root, "init")
                    previous = None
                    if browser:
                        base, metadata = prepare_browser(cli, root, runtime, variant)
                    elif args.controls:
                        base, metadata = prepare(root, runtime, variant, controls=True)
                        previous = between.direct(cli, root, base)
                    else:
                        base, metadata = prepare(root, runtime, variant)
                        direct = subprocess.run(
                            base["argv"], cwd=root, capture_output=True, timeout=30, check=True
                        )
                        if direct.stdout.strip() != b"1777":
                            raise ValueError("independent control failed")
                except Exception as error:
                    for row in selected:
                        row["variants"][variant] = {"support": "blocked", "reason": str(error)}
                        journal(row, variant)
                    print(runtime, variant, "blocked", error, file=sys.stderr)
                    continue
                for row in selected:
                    try:
                        evidence = (
                            exercise_browser(cli, root, row["mode"], base)
                            if browser
                            else exercise(root, runtime, row["mode"], base, previous=previous)
                        )
                    except Exception as error:
                        evidence = {"support": "failed verification", "reason": str(error)}
                    if args.repeat and row["mode"] == "combined" and evidence.get("recording"):
                        try:
                            repeat = (
                                exercise_browser(cli, root, "combined", base, request="repeat")
                                if browser
                                else exercise(root, runtime, "combined", base, request="repeat", previous=previous)
                            )
                            evidence["repeat"] = repeat
                            evidence["comparison"] = compare_reopened(cli, root, evidence, repeat)
                            evidence["smoke"] &= bool(repeat.get("smoke"))
                        except Exception as error:
                            evidence["smoke"] = False
                            evidence["repeat_error"] = str(error)
                    evidence["configuration"] = metadata
                    if args.retain:
                        for trial in (evidence, evidence.get("repeat", {})):
                            if "recording" in trial:
                                try:
                                    trial["receipt"] = receipt(root, trial["recording"])
                                except Exception as error:
                                    evidence["receipt_error"] = str(error)
                                    evidence["smoke"] = False
                    if evidence.get("smoke") is False:
                        evidence["support"] = "failed verification"
                    row["variants"][variant] = evidence
                    journal(row, variant)
                    print(
                        runtime,
                        variant,
                        row["mode"],
                        evidence.get("smoke", evidence["support"]),
                        file=sys.stderr,
                    )
    assert len(rows) == 184 and len({(r["host"], r["runtime"]) for r in rows}) == 46
    for row in rows:
        for item in row["variants"].values():
            if item["support"] == "unknown" and "missing" not in item:
                item["missing"] = (
                    "negative controls, full source attribution and provider completeness"
                    if item.get("smoke")
                    else "unexercised configuration"
                )
    report = json.dumps(
        {
            "binary": binary,
            "os": platform.platform(),
            "arch": platform.machine(),
            "host": host,
            "uid": os.getuid() if hasattr(os, "getuid") else None,
            "repeat": args.repeat,
            "controls": args.controls,
            "failure_controls": args.controls,
            "results": rows,
        },
        indent=2,
    )
    if args.retain:
        require(binary == hashlib.sha256(BIN.read_bytes()).hexdigest(), "Hunin changed during capture")
        with (args.retain / "matrix.json").open("x", encoding="utf8") as f:
            print(report, file=f)
    print(report)
    if args.require_passing:
        failed = [
            (row["runtime"], variant, row["mode"])
            for row in rows
            if row["host"] == host and row["runtime"] in args.run and row["mode"] in args.modes
            for variant, result in row["variants"].items()
            if result.get("smoke") is not True
        ]
        if failed:
            sys.exit(f"smoke checks did not pass: {failed}")


if __name__ == "__main__":
    main()

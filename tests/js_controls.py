"""Independent start, output, timing, attachment and profiler-loss controls."""

import argparse
from contextlib import contextmanager
from datetime import datetime, timezone
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import platform
import re
import secrets
import shutil
import subprocess
from threading import Event, Thread
import time
import unittest
from unittest.mock import patch

import browser_between
from browser_matrix import browser_version
from workspace import BIN, Client

BROWSERS = {"chromium": "chromium.trace", "firefox": "firefox.profile"}
OUTPUTS = {
    "chromium": "trace.json",
    "firefox": "firefox.json",
    "node": "0.cpuprofile",
    "deno": "0.cpuprofile",
    "bun": "bun.cpuprofile",
}
selected = list(OUTPUTS)
results = []
examples = []
retained = None


def clock_offset():
    before = time.monotonic_ns()
    utc = time.time_ns()
    return before - utc, time.monotonic_ns() - utc


def log_entries(runtime, path):
    # Read only the two markers in this disposable profile. Neither the
    # private URL nor the browser's unrelated requests belong in the report.
    marker = r"/[0-9a-f]{64}/(worker\.js|frame\.html)"
    if runtime == "chromium":
        log = json.loads(path.read_bytes())
        key = log["constants"]["logEventTypes"]["URL_REQUEST_START_JOB"]
        offset = int(log["constants"]["timeTickOffset"])
        for entry in log["events"]:
            if entry["type"] == key and entry["phase"] == 1:
                match = re.fullmatch(r"http://127\.0\.0\.1:\d+" + marker, entry["params"]["url"])
                if match:
                    yield match[1], (offset + int(entry["time"])) * 1_000_000
    else:
        with Path(str(path) + ".moz_log").open(errors="replace") as file:
            for line in file:
                match = re.search(" GET " + marker + " HTTP/1.1", line)
                if match:
                    stamp = datetime.strptime(line[:26], "%Y-%m-%d %H:%M:%S.%f").replace(
                        tzinfo=timezone.utc
                    )
                    yield match[1], int(stamp.timestamp()) * 10**9 + stamp.microsecond * 1000


def checksum(variant):
    number = ":number" if variant == "ts" else ""
    return f"let sum{number}=7;for(let n=0;n<60;n++)sum+=n;"


@contextmanager
def peer():
    """Timestamp the complete operation from a separate host clock."""
    prefix = "/" + secrets.token_hex(16) + "/"
    started, resume, finish = Event(), Event(), Event()
    state = dict(events=[], started=started, resume=resume, finish=finish)

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            if not self.path.startswith(prefix):
                return self.send_error(404)
            event = self.path[len(prefix) :]
            data = state["page"] if event == "index" else b"ok"
            if event.startswith("begin/"):
                # Vary the phase relative to the 100 ms sampler. The page
                # waits for this response before entering the operation.
                time.sleep(0.037)
            if event != "index":
                state["events"].append((event, time.monotonic_ns()))
            if event == "start":
                started.set()
                resume.wait(25)
            if event == "done":
                finish.wait(25)
            self.send_response(200)
            self.send_header("Access-Control-Allow-Origin", "*")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Type", "text/html" if event == "index" else "text/plain")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        state["url"] = f"http://127.0.0.1:{server.server_port}{prefix}"
        thread = Thread(target=server.serve_forever, args=(0.05,))
        thread.start()
        try:
            yield state
        finally:
            resume.set()
            finish.set()
            server.shutdown()
            thread.join()


class Controls(Client):
    def test_typescript_sdk_examples(self):
        for runtime, language in [
            ("node", "typescript"),
            ("chromium", "browser-typescript"),
            ("firefox", "firefox-typescript"),
        ]:
            if runtime not in selected:
                continue
            with self.subTest(language=language):
                folder = self.root / language
                folder.mkdir()
                guide = self.run_op("sdk", language=language)
                for name, body in guide["files"].items():
                    (folder / name).write_bytes(body.encode())
                plan = dict(guide["plan"], cwd=str(folder))
                if runtime == "node":
                    self.assertIn("checksum: number", guide["files"]["probe.mts"])
                    build = ["tsc", "--strict", "--module", "NodeNext", "--noEmit", "probe.mts"]
                    inputs = {"probe.mts", "hunin.d.mts", "hunin.mjs"}
                else:
                    self.assertIn("--headless", plan["argv"])
                    plan["argv"][0] = str(
                        Path(os.environ["HUNIN_" + runtime.upper()]).resolve(strict=True)
                    )
                    build = guide["build"]
                    inputs = {"probe.ts", "hunin.d.ts"}
                    self.assertTrue(inputs <= set(build))
                subprocess.run(build, cwd=folder, timeout=30, check=True)
                self.assertTrue(inputs <= set(plan["inputs"]))
                preview = self.preview(plan)
                bound = {Path(b["path"]).name: b["sha256"] for b in preview["binding"]["inputs"]}
                for name in inputs:
                    self.assertEqual(
                        bound[name], hashlib.sha256((folder / name).read_bytes()).hexdigest()
                    )
                self.start(plan, preview)
                item = self.run_op("wait", id=self.handle, timeout_ms=25000)
                self.assertEqual(item["status"], "complete", item.get("summary", {}).get("sources"))
                self.assertTrue(all(check["passed"] for check in item["summary"]["checks"]))
                reads = {}
                for read in guide["verification"]:
                    args = dict(read["arguments"], id=self.handle)
                    rows = self.run_op(read["operation"], **args)["rows"]
                    self.assertTrue(rows)
                    reads[args["source"]] = len(rows)
                    if args["source"] == "sdk":
                        self.assertEqual([row["value"] for row in rows], [1777])
                    if args["source"] in BROWSERS.values():
                        self.assertTrue(
                            any(
                                frame.get("name") == "checksumLoop"
                                for row in rows
                                if row["kind"].endswith(".sample")
                                for frame in row["stack"]
                            )
                        )
                self.assertEqual(set(plan["sources"]), set(reads))
                examples.append(dict(language=language, bundle=guide["bundle_sha256"], rows=reads))

    def preview(self, plan):
        review = self.run_op("preview", plan=plan)
        self.assertTrue(review["admissible"], review["sources"])
        return review

    def start(self, plan, review):
        key = secrets.token_hex(8)
        self.request = dict(plan=plan, request=key, preview=review)
        self.handle = self.run_op("record", **self.request)["id"]

    def disrupt(self, runtime):
        # The sole writer is our disposable recording. Block only the
        # shutdown export, without signaling the target or deleting a file.
        [directory] = self.scratch.glob("hunin-*")
        self.assertTrue(directory.is_dir() and not directory.is_symlink())
        (directory / OUTPUTS[runtime]).mkdir()

    def check_result(self, record, *, attached=False, profile=None, disrupted=False):
        item = self.run_op("wait", id=self.handle, timeout_ms=25000)
        self.assertFalse(item.get("timed_out"))
        summary = item["summary"]
        execution = summary["execution"]
        outcomes = {s["id"]: s["status"] for s in summary["sources"]}
        record.update(
            recording=self.handle,
            status=item["status"],
            sources=outcomes,
            exit_code=execution.get("exit_code"),
        )
        self.assertEqual(outcomes["process"], "complete", outcomes)
        if not attached:
            # An identical retry must not run the operation a second time.
            self.assertEqual(self.run_op("record", **self.request)["id"], self.handle)
        scope = dict(id=self.handle)
        rows = self.run_op("query", **scope, source="process", limit=1000)["rows"]
        target = self.request["plan"].get("pid") if attached else execution["pid"]
        self.assertEqual({r["pid"] for r in rows}, {target})
        self.assertEqual(len({r["target"] for r in rows}), 1)
        samples = {}
        for metric in ("cpu_time", "resident_memory"):
            series = [r for r in rows if r["name"] == metric and r["value"] is not None]
            self.assertGreater(len(series), 1)
            samples[metric] = series
        cpu = samples["cpu_time"]
        record.update(
            pid=target,
            target=cpu[0]["target"],
            observation_ns=[cpu[0]["read_start_ns"], cpu[-1]["time_ns"]],
            samples={k: len(v) for k, v in samples.items()},
        )
        if "sdk" in outcomes:
            signals = self.run_op("query", **scope, source="sdk")["rows"]
            values = [s["value"] for s in signals if s.get("name") == "checksum"]
            self.assertEqual(values, [1777])
            self.assertEqual(outcomes["sdk"], "complete")
            record["sdk"] = values
            if not record.get("short_work"):
                pair = [s for s in signals if s.get("operation") == "one"]
                self.assertEqual([s["kind"] for s in pair], ["start", "end"])
                field = "source_ms" if "source_ms" in pair[0] else "source_ns"
                record[field] = [s[field] for s in pair]
                self.assertLess(*record[field])
        if not attached:
            self.assertEqual(execution["exit_code"], 0)
        if disrupted:
            self.assertNotEqual(outcomes[profile], "complete")
            self.assertEqual(item["status"], "partial")
        else:
            self.assertEqual(item["status"], "stopped" if attached else "complete", outcomes)

    def stale_script(self, plan, script):
        review = self.preview(plan)
        prior = script.read_bytes()
        script.write_bytes(prior + b"\n")
        self.run_op("record", request=secrets.token_hex(8), plan=plan, preview=review, reject=True)
        current = self.preview(plan)
        self.assertNotEqual(review["binding"], current["binding"])
        return current

    def runtime(self, runtime, variant, record):
        guide = self.run_op("sdk", language=runtime)
        files = guide["files"]
        name = "probe.mts" if variant == "ts" else "probe.mjs"
        files.pop("probe.mjs")
        files[name] = (
            """import {observe} from './hunin.mjs';
import {appendFileSync} from 'node:fs';
function measured(){
 const end=performance.now()+450;while(performance.now()<end){}
 """
            + checksum(variant)
            + """
 return sum;
}
appendFileSync('starts','start\\n');
observe('start','work',null,'','one');
const answer=measured();
observe('end','work',null,'','one');
observe('value','checksum',answer,'count');
appendFileSync('starts','done '+answer+'\\n');
console.log(answer);
"""
        )
        for filename, code in files.items():
            (self.cwd / filename).write_bytes(code.encode())
        plan = guide["plan"]
        plan.update(cwd=str(self.cwd), inputs=list(files), interval_ms=45, preparation_ms=30000)
        plan["argv"][-1] = name
        if runtime == "node" and variant == "ts":
            plan["argv"].insert(1, "--experimental-strip-types")
        if runtime == "bun":
            plan["bun_scripts"] = [name]
        profile = runtime + ".cpu"
        plan["sources"].append(profile)
        if runtime == "deno":
            missing = self.run_op("preview", plan=plan)
            self.assertFalse(missing["admissible"])
            self.assertIn("allow-sys=inspector", missing["sources"][-1]["reason"])
            record["missing_permission"] = missing["sources"][-1]["reason"]
            plan["argv"].insert(2, "--allow-sys=inspector")
        starts = self.cwd / "starts"
        current = self.stale_script(plan, self.cwd / name)
        if runtime == "deno" and variant == "ts":
            subprocess.run(
                [
                    "deno",
                    "transpile",
                    "--no-config",
                    "--no-check",
                    "--no-lock",
                    "--no-remote",
                    "--no-npm",
                    "--source-map",
                    "inline",
                    "-o",
                    "generated.mjs",
                    name,
                ],
                cwd=self.cwd,
                check=True,
                capture_output=True,
                timeout=30,
            )
            plan["inputs"].append("generated.mjs")
            current = self.preview(plan)
        self.assertFalse(starts.exists())
        record["stale_rejected"] = True
        for disrupted in [False, True]:
            run = dict(mode="combined", disrupted=disrupted)
            record["runs"].append(run)
            self.start(plan, current)
            expected = ["start", "done 1777"] * int(disrupted)
            if disrupted:
                deadline = time.monotonic() + 20
                while starts.read_text().splitlines() == expected:
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.005)
                self.disrupt(runtime)
            self.check_result(run, profile=profile, disrupted=disrupted)
            self.assertEqual(starts.read_text().splitlines(), expected + ["start", "done 1777"])
            run["starts"] = 1
            run["outcome"] = 1777
            if not disrupted:
                sample = self.run_op(
                    "query", id=self.handle, source=profile, query={"anywhere": "measured"}, limit=1
                )["rows"][0]
                frame = next(f for f in sample["stack"] if f.get("name") == "measured")
                self.assertEqual(Path(frame["original"]["file"]).name, name)
                self.assertEqual(frame["original"]["lineNumber"], 2)
                run["frame"] = {
                    k: frame.get(k)
                    for k in ("name", "lineNumber", "columnNumber", "build", "mapping")
                }

    def document(self, runtime, variant, peer, short):
        language = (
            runtime
            if variant == "js"
            else ("browser" if runtime == "chromium" else runtime) + "-typescript"
        )
        guide = self.run_op("sdk", language=language)
        script = (
            """function measured(){
 const end=performance.now()+450;while(performance.now()<end){}
 """
            + checksum(variant)
            + """
 return sum;
}
function report(eventName"""
            + (":string" if variant == "ts" else "")
            + """){
 const req=new XMLHttpRequest();
 const peer="""
            + json.dumps(peer["url"])
            + """;
 const short="""
            + json.dumps(short)
            + """;
 if (location.origin===new URL(peer).origin) req.open('GET',peer+eventName,false);
 else {
   // A prepared page permits same-origin requests only. Fetch inert,
   // explicitly bound files before and after work. Never execute them.
   if(short && eventName.startsWith("begin/")){
     const until=performance.now()+37;while(performance.now()<until){}
     req.open('GET','./worker.js',false);
   } else if(short && eventName.startsWith("end/") && eventName.endsWith("/1777")){
     req.open('GET','./frame.html',false);
   } else if(!short && eventName==="start") req.open('GET','./worker.js',false);
   else if(!short && eventName==="after/1777") req.open('GET','./frame.html',false);
   else return;
 }
 req.send();
 if(req.status!==200) throw Error('independent peer unavailable');
}
let before=0;for(let n=1;n<=4;n++)before+=n;
report('early/'+before);
report('start');
"""
        )
        if short:
            script += (
                """let result=0;
for (let i=0;i<10;i++){
 report('begin/'+i);
 """
                + checksum(variant)
                + """
 result=sum;
 report('end/'+i+'/'+sum);
 observe('value','short',sum,'count',String(i));
}
"""
            )
        else:
            script += """observe('start','work',null,'','one');
const result=measured();
observe('end','work',null,'','one');
"""
        script += """observe('value','checksum',result,'count');
document.body.textContent=String(result);
report('done');
let after=7;for(let n=0;n<60;n++)after+=n;
if(document.body.textContent===String(after))report('after/'+after);
"""
        guide["files"]["probe." + variant] = script
        (self.cwd / "frame.html").write_text("completed")
        (self.cwd / "worker.js").write_text("/* entered */")
        for name, content in guide["files"].items():
            (self.cwd / name).write_bytes(content.encode())
        if variant == "ts":
            subprocess.run(guide["build"], cwd=self.cwd, timeout=40, check=True)
        data = (self.cwd / "probe.js").read_bytes()
        peer["page"] = b"<body><script>function observe(){}\n" + data + b"\n</script>"
        plan = guide["plan"]
        plan["argv"][0] = str(Path(os.environ["HUNIN_" + runtime.upper()]).resolve(strict=True))
        self.assertIn("--headless", plan["argv"])
        if runtime == "firefox":
            plan["argv"][-2] = str(self.cwd / "headless.png")
        plan.update(
            cwd=str(self.cwd),
            interval_ms=100,
            duration_ms=24000,
            preparation_ms=30000,
            browser_worker="worker.js",
            browser_frame="frame.html",
        )
        return plan

    def ordinary(self, base, peer):
        profile = self.cwd / secrets.token_hex(8)
        profile.mkdir()
        flags = (
            ["--user-data-dir=" + str(profile)]
            if "--dump-dom" in base["argv"]
            else ["-no-remote", "-profile", str(profile)]
        )
        return [*base["argv"][:1], *flags, *base["argv"][1:-1], peer["url"] + "index"]

    @contextmanager
    def independent(self, argv, peer):
        with subprocess.Popen(
            argv, cwd=self.cwd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        ) as child:
            try:
                self.assertTrue(peer["started"].wait(20), "work never entered")
                yield child
                self.assertEqual(child.wait(timeout=25), 0)
            finally:
                if child.poll() is None:
                    child.terminate()
                    try:
                        child.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        child.kill()

    def between(self, run, events):
        witness = dict(
            runtime=self.runtime_id, variant=self.variant, mode=run["mode"], recording=self.handle
        )
        if "markers_utc_ns" in run:
            for key in ("markers_utc_ns", "offset_ns", "rounding_ns"):
                witness[key] = run[key]
        else:
            witness["requests"] = events
        if retained:
            path = retained / f"{self.runtime_id}-{self.variant}-{run['mode']}.witness"
            with path.open("x") as log:
                json.dump(witness, log)
        run.update(browser_between.prove(self.run_op, witness))

    def attachment(self, base, peer, run):
        with self.independent(self.ordinary(base, peer), peer) as child:
            self.assertEqual(peer["events"][0][0], "early/10")
            plan = dict(
                mode="attach",
                pid=child.pid,
                interval_ms=100,
                duration_ms=1000,
                preparation_ms=30000,
                sources=["process"],
            )
            review = self.preview(plan)
            self.start(plan, review)
            peer["resume"].set()
            self.check_result(run, attached=True)
            self.assertIsNone(child.poll())
            self.assertIn("done", dict(peer["events"]))
            self.assertNotIn("after/1777", dict(peer["events"]))
            peer["finish"].set()
        self.assertEqual(peer["events"][-1][0], "after/1777")
        self.between(run, peer["events"])
        run.update(continued=True, pre_attach=peer["events"][0], after_detach=peer["events"][-1])
        if retained:
            return
        peer["started"].clear()
        peer["resume"].clear()
        with self.independent(self.ordinary(base, peer), peer) as replacement:
            changed = dict(plan, pid=replacement.pid)
            self.assertNotEqual(
                review["binding"]["target"], self.preview(changed)["binding"]["target"]
            )
            self.run_op(
                "record", request=secrets.token_hex(8), plan=plan, preview=review, reject=True
            )
            self.run_op(
                "record", request=secrets.token_hex(8), plan=changed, preview=review, reject=True
            )
            self.assertIsNone(replacement.poll())
            peer["resume"].set()
            run.update(stale_rejected=True, replacement=replacement.pid)

    def marker_events(self, runtime, path, before, after, run, short):
        windows = list(log_entries(runtime, path))
        expected = 10 if short else 1
        self.assertEqual([key for key, _ in windows], ["worker.js", "frame.html"] * expected)
        lo, hi = min(before[0], after[0]), max(before[1], after[1])
        self.assertLess(hi - lo, 5_000_000)
        # NetLog has millisecond ticks and a millisecond epoch offset.
        # Include both rounding errors and the range of measured offsets.
        margin = 2_000_000 if runtime == "chromium" else 1_000
        run.update(
            starts=expected,
            outcome=1777,
            markers_utc_ns=[n for _, n in windows],
            offset_ns=[lo, hi],
            rounding_ns=margin,
        )

    def browser(self, runtime, variant, record):
        profile = BROWSERS[runtime]
        record["scope"] = "browser root process including shared activity"
        with peer() as state:
            for short in [True] if retained else [True, False]:
                base = self.document(runtime, variant, state, short)
                cases = (
                    [("launch", False), ("prepared", False), ("combined", False), ("attach", False)]
                    if short
                    else [("combined", False), ("combined", True)]
                )
                for mode, disrupted in cases:
                    state["events"].clear()
                    state["started"].clear()
                    state["resume"].clear()
                    state["finish"].clear()
                    run = dict(mode=mode, disrupted=disrupted, short_work=short)
                    record["runs"].append(run)
                    if mode == "attach":
                        self.attachment(base, state, run)
                        continue
                    state["finish"].set()
                    if mode == "launch":
                        state["resume"].set()
                        if not retained:
                            with self.independent(self.ordinary(base, state), state):
                                pass
                            independent = [key for key, _ in state["events"]]
                            state["events"].clear()
                            state["started"].clear()
                        plan = dict(
                            mode="launch",
                            cwd=str(self.cwd),
                            argv=self.ordinary(base, state),
                            interval_ms=100,
                            preparation_ms=30000,
                            sources=["process"],
                        )
                    else:
                        path = self.cwd / secrets.token_hex(8)
                        plan = dict(base, argv=base["argv"].copy())
                        if runtime == "chromium":
                            plan["argv"].insert(1, "--log-net-log=" + str(path))
                        else:
                            plan["env"] = {
                                "MOZ_LOG": "timestamp,sync,nsHttp:5",
                                "MOZ_LOG_FILE": str(path),
                            }
                    if mode == "prepared":
                        plan.update(sources=["process", profile], checks={"exit_code": 0})
                        missing = dict(plan, browser_script="missing.js")
                        self.run_op("preview", plan=missing, reject=True)
                        review = self.stale_script(plan, self.cwd / "probe.js")
                        self.assertFalse(state["events"])
                        run.update(missing_rejected=True, stale_rejected=True)
                    else:
                        review = self.preview(plan)
                    before = clock_offset()
                    self.start(plan, review)
                    if disrupted:
                        deadline = time.monotonic() + 20
                        while not any(self.cwd.glob(path.name + "*")):
                            self.assertLess(time.monotonic(), deadline)
                            time.sleep(0.005)
                        self.disrupt(runtime)
                    state["resume"].set()
                    self.check_result(run, profile=profile, disrupted=disrupted)
                    if mode == "launch":
                        log = [key for key, _ in state["events"]]
                        self.assertEqual(log.count("start"), 1)
                        self.assertEqual(log[-2:], ["done", "after/1777"])
                        run.update(starts=1, outcome=1777)
                        if not retained:
                            self.assertEqual(log, independent)
                            run["independent_agrees"] = True
                    else:
                        self.marker_events(runtime, path, before, clock_offset(), run, short)
                    if short:
                        self.between(run, state["events"])
                    elif not disrupted:
                        sample = self.run_op(
                            "query",
                            id=self.handle,
                            source=profile,
                            query={"anywhere": "measured"},
                            limit=1,
                        )["rows"][0]
                        frame = next(f for f in sample["stack"] if f.get("name") == "measured")
                        self.assertEqual(Path(frame["original"]["file"]).name, "probe." + variant)
                        self.assertEqual(frame["original"]["lineNumber"], 0)
                        run["frame"] = {
                            k: frame.get(k)
                            for k in ("name", "lineNumber", "columnNumber", "build", "mapping")
                        }

    def test_controls(self):
        if retained:
            self.project = retained / "project"
            self.identity = self.run_op("init")["project"]
        for runtime in selected:
            for variant in ["js", "ts"]:
                with self.subTest(runtime=runtime, variant=variant):
                    self.runtime_id, self.variant = runtime, variant
                    self.cwd = self.root / (runtime + "-" + variant)
                    self.cwd.mkdir()
                    self.scratch = self.cwd / "private"
                    self.scratch.mkdir()
                    row = dict(runtime=runtime, variant=variant, runs=[], passed=False)
                    results.append(row)
                    if runtime in BROWSERS:
                        row["version"] = browser_version(
                            os.environ["HUNIN_" + runtime.upper()], self.cwd
                        )
                        if variant == "ts":
                            row["compiler"] = subprocess.check_output(
                                ["tsc", "--version"], text=True, timeout=10
                            ).strip()
                    else:
                        row["version"] = subprocess.check_output(
                            [shutil.which(runtime), "--version"], text=True, timeout=10
                        ).strip()
                    with patch.dict(
                        os.environ,
                        TMPDIR=str(self.scratch),
                        TEMP=str(self.scratch),
                        TMP=str(self.scratch),
                    ):
                        if runtime in BROWSERS:
                            self.browser(runtime, variant, row)
                        else:
                            self.runtime(runtime, variant, row)
                    row["passed"] = True


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", choices=list(OUTPUTS), action="append")
    parser.add_argument("--report", type=Path)
    action = parser.add_mutually_exclusive_group()
    action.add_argument(
        "--retain",
        type=Path,
        help="run only independent browser short-work controls in a new directory",
    )
    action.add_argument(
        "--verify",
        type=Path,
        help="reopen short-work controls read-only without starting a browser",
    )
    parser.add_argument("-v", action="store_true")
    args = parser.parse_args()
    if args.verify:
        if args.run or args.report:
            parser.error("verification cannot be combined with capture options")
        browser_between.verify(args.verify, Client(), BIN, BROWSERS)
        raise SystemExit(0)
    retained = args.retain
    selected = args.run or (list(BROWSERS) if retained else selected)
    if retained:
        if set(selected) - set(BROWSERS) or len(selected) != len(set(selected)):
            parser.error("retained controls require distinct browser runtimes")
        retained.mkdir(mode=0o700, parents=True)
        retained = retained.resolve()
    report = dict(
        binary=hashlib.sha256(BIN.read_bytes()).hexdigest(),
        started=datetime.now(timezone.utc).isoformat(),
        host=platform.platform(),
        runtimes=selected,
        cases=results,
        examples=examples,
    )
    result = unittest.TextTestRunner(verbosity=2 if args.v else 1).run(
        Controls("test_controls")
        if retained
        else unittest.defaultTestLoader.loadTestsFromTestCase(Controls)
    )
    if retained:
        (retained / "short.json").write_text(json.dumps(report, indent=2) + "\n")
    if args.report:
        args.report.write_text(json.dumps(report, indent=2) + "\n")
    raise SystemExit(0 if result.wasSuccessful() else 1)

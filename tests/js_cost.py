"""Measure fixed work in isolated headless browsers and reopen all observations."""

import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import platform
import re
import secrets
import subprocess
import tempfile
from threading import Event, Thread
import time

from browser_matrix import browser_version
from cost import (
    BIN,
    child_cpu,
    cli,
    digest,
    disk,
    file_digest,
    now,
    observe_pid,
    observe_worker,
    require,
    wait,
)
from cost_workload import expected
from js_controls import BROWSERS, log_entries
from js_cost_workload import COUNT, LOOP

# The end marker is emitted only after checking both the completed count
# and checksum in the document. The witness is shared by all modes.
SCRIPT = """
function marker(name: string) {
  const req = new XMLHttpRequest();
  req.open("GET", "./" + name, false);
  req.send();
  if (req.status !== 200) throw Error("marker unavailable");
}
function run() {
marker("worker.js");
observe("start","work",null,"","one");
const [steps, answer] = measured();
observe("end","work",null,"","one");
observe("value","checksum",answer,"count");
document.body.textContent = steps + "/" + answer;
if (steps === COUNT && answer === ANSWER) marker("frame.html");
}
if (location.pathname.endsWith("/hold.html")) fetch("./gate").then(run); else run();
"""


def prepare(root, browser, variant):
    language = browser
    if variant == "ts":
        language = "firefox-typescript" if browser == "firefox" else "browser-typescript"
    guide = cli(root, "sdk", language=language)
    files = guide["files"]
    bundle = digest(files)
    script = LOOP + SCRIPT.replace("COUNT", str(COUNT)).replace("ANSWER", str(expected(COUNT)))
    files["probe." + variant] = script if variant == "ts" else script.replace(": string", "")
    files.update({"worker.js": "/* started */", "frame.html": "completed"})
    for name, content in files.items():
        (root / name).write_text(content)
    if guide["build"]:
        subprocess.run(guide["build"], cwd=root, timeout=30, check=True)
    binary = Path(os.environ["HUNIN_" + browser.upper()]).resolve(strict=True)
    plan = guide["plan"]
    require("--headless" in plan["argv"] and plan["argv"][-1] == "{page}", "expected headless plan")
    plan["argv"][0] = str(binary)
    plan.update(
        cwd=str(root), browser_worker="worker.js", browser_frame="frame.html", interval_ms=40
    )
    meta = dict(
        tool=str(binary),
        tool_digest=file_digest(binary),
        version=browser_version(binary, root),
        inputs={k: file_digest(root / k) for k in sorted(set(files) | {"probe.js"})},
        compiler=subprocess.check_output(["tsc", "--version"], text=True).strip()
        if guide["build"]
        else None,
        sdk_files=bundle,
        steps=COUNT,
        checksum=expected(COUNT),
    )
    return plan, meta


@contextmanager
def serve(root):
    """Loopback counterpart of the prepared server for uninstrumented runs."""
    prefix = "/" + secrets.token_hex(32) + "/"
    files = {name: (root / name).read_bytes() for name in ["probe.js", "worker.js", "frame.html"]}
    files.update(
        {"index.html": (root / "probe.html").read_bytes(), "hunin.js": b"function observe(){}"}
    )
    # Load the measured code before attaching so its document ownership
    # is established at both endpoints.
    files["hold.html"] = files["index.html"]
    files["gate"] = b"go"
    state = dict(gate=Event(), ready=Event(), complete=Event())

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            name = self.path.removeprefix(prefix)
            if not self.path.startswith(prefix) or name not in files:
                return self.send_error(404)
            if name == "gate":
                state["ready"].set()
                if not state["gate"].wait(20):
                    return self.send_error(408)
            data = files[name]
            self.send_response(200)
            self.send_header(
                "Content-Type", "text/javascript" if name.endswith(".js") else "text/html"
            )
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(data)
            if name == "frame.html":
                state["complete"].set()

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        state["url"] = f"http://127.0.0.1:{server.server_port}{prefix}index.html"
        thread = Thread(target=server.serve_forever, args=(0.01,))
        thread.start()
        try:
            yield state
        finally:
            state["gate"].set()
            server.shutdown()
            thread.join()


def modes(browser):
    profile = BROWSERS[browser]
    launch = [
        ("direct", None),
        ("launch", []),
        ("launch", ["process"]),
        ("prepared", [profile]),
        ("prepared", [profile, "process"]),
        ("prepared", [profile, "sdk"]),
        ("prepared", [profile, "sdk", "process"]),
    ]

    if browser == "chromium":
        launch += [
            ("attach", sources)
            for sources in (None, [], ["process"], ["chromium.page"], ["chromium.page", "process"])
        ]
    return launch


def witness(root, attempt):
    scope = dict(id=attempt["recording"], revision=attempt["revision"])
    page = cli(root, "query", **scope, limit=100)
    first = now()
    proof = dict(page=digest(page["rows"]), total=page["result"]["total_rows"], sources={})
    for source in attempt["requested"]:
        profile = source in (*BROWSERS.values(), "chromium.page")
        query = {"anywhere": "measured"} if profile else {}
        hit = cli(root, "query", **scope, source=source, limit=1 if profile else 100, query=query)
        require(hit["rows"], f"missing workload evidence from {source}")
        if profile:
            sample = hit["rows"][0]
            require(
                sample["kind"].endswith(".sample")
                and any(frame.get("name") == "measured" for frame in sample.get("stack", [])),
                f"missing measured stack from {source}",
            )
        proof["sources"][source] = dict(
            included=hit["result"]["included"], sample=digest(hit["rows"])
        )
    return first, proof


def record(root, plan, attempt, state=None):
    preview = cli(root, "preview", plan=plan)
    require(preview["admissible"], [(s["id"], s.get("reason")) for s in preview["sources"]])
    before, cpu, begin = disk(root), child_cpu(), now()
    owner = attempt["recording"] = cli(
        root, "record", request="run-" + str(attempt["index"]), plan=plan, preview=preview
    )["id"]
    attempt["submit_ns"] = now() - begin
    with observe_worker(root, owner, 25) as observer:
        if state:
            until = now() + 5_000_000_000
            while now() < until:
                progress = cli(root, "get", id=owner)
                if progress["work"]["state"] == "observing":
                    state["gate"].set()
                    break
                time.sleep(0.015)
            require(state["gate"].is_set(), "attachment never became ready")
            require(state["complete"].wait(3), "work did not finish in observation interval")
            stop = now()
            handle = cli(
                root, "control", id=owner, action="stop", request="stop-" + str(attempt["index"])
            )
            require(wait(root, handle["id"])["status"] == "delivered", "stop failed")
        item = wait(root, owner)
    closed = now()
    attempt.update(
        observer=observer,
        submit_to_closed_ns=closed - begin,
        status=item["status"],
        checks=item["summary"]["checks"],
        worker_pid=item["worker"]["pid"],
        originals=item["originals"],
        summary_digest=digest(item["summary"]),
        sources=item["summary"]["sources"],
    )
    execution = item["summary"]["execution"]
    attempt.update(application_pid=execution["pid"], observation_ns=execution["duration_ns"])
    attempt["revision"] = item["version"]
    first, attempt["evidence"] = witness(root, attempt)
    attempt.update(
        query_ns=first - closed,
        submit_to_result_ns=first - begin,
        evidence_ready_ns=now() - begin,
        cli_cpu_ns=child_cpu() - cpu,
        disk_growth_bytes=disk(root) - before,
    )
    if state:
        attempt["stop_ns"] = closed - stop
        require(item["status"] == "stopped", "unexpected attachment outcome")
    else:
        require(
            item["status"] in ("complete", "partial")
            and execution["exited"] is True
            and execution["exit_code"] == 0,
            "browser launch failed",
        )
    require(all(c["passed"] for c in attempt["checks"]), attempt["checks"])
    require(observer["pid"] == attempt["worker_pid"], "worker identity mismatch")
    require(set(plan["sources"]) == {s["id"] for s in attempt["sources"]}, "unmatched sources")
    return (execution.get("stdout") or "").encode()


def attached(root, state, attempt, temp, args):
    # Hold the document at an asynchronous gate. The browser and its private
    # debugger are already running in every control including direct work.
    profile = temp / "profile"
    profile.mkdir()
    command = [
        args[0],
        "--headless",
        args[1],
        "--no-first-run",
        "--disable-background-networking",
        "--disable-extensions",
        "--remote-debugging-port=0",
        "--user-data-dir=" + str(profile),
        "about:blank",
    ]
    ready = profile / "DevToolsActivePort"
    helper = ["node", str(Path(__file__).resolve().with_name("cost") / "page.mjs"), str(ready)]
    state["gate"].clear()
    state["ready"].clear()
    state["complete"].clear()
    begin = now()
    with subprocess.Popen(
        command,
        cwd=root,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    ) as child:
        try:
            with observe_pid(child.pid, 25) as browser:
                while not ready.exists():
                    require(
                        child.poll() is None and now() - begin < 15_000_000_000,
                        "browser failed to start",
                    )
                    time.sleep(0.025)
                url = state["url"].replace("index.html", "hold.html")
                context = json.loads(subprocess.check_output([*helper, url], timeout=8))
                require(state["ready"].wait(5), "gate not ready")
                sources = attempt["requested"]
                if sources is None:
                    attempt["application_pid"] = child.pid
                    state["gate"].set()
                else:
                    plan = dict(
                        mode="attach",
                        pid=child.pid,
                        duration_ms=5000,
                        sources=sources,
                        interval_ms=40,
                    )
                    if "chromium.page" in sources:
                        plan["browser_context"] = context
                        plan["inputs"] = [str(root / "probe.js")]
                    record(root, plan, attempt, state)
                require(
                    child.poll() is None and state["complete"].wait(4), "no matching live document"
                )
                subprocess.run(helper, check=True, timeout=5)
                require(child.wait(timeout=5) == 0, "browser close failed")
            attempt["browser"] = browser
            attempt["fixture_ns"] = now() - begin
        finally:
            state["gate"].set()
            if child.poll() is None:
                child.kill()
                child.wait(timeout=5)


def launched(root, plan, args, env, attempt):
    sources = attempt["requested"]
    if sources is None:
        begin = now()
        with subprocess.Popen(
            args,
            cwd=root,
            env={**os.environ, **env},
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
        ) as child:
            with observe_pid(child.pid, 25) as observer:
                try:
                    output = child.communicate(timeout=35)[0]
                except subprocess.TimeoutExpired:
                    child.kill()
                    raise
        attempt.update(
            application_pid=child.pid, submit_to_result_ns=now() - begin, observer=observer
        )
        require(child.returncode == 0, "direct browser failed")
        return output
    plan.update(argv=args, env=env, sources=sources, checks={"exit_code": 0})
    if "sdk" in sources:
        plan["checks"]["sdk"] = {"checksum": expected(COUNT)}
    return record(root, plan, attempt)


def trial(root, browser, base, state, attempt, temp):
    mode = attempt["mode"]
    chrome = browser == "chromium"
    log = temp / "network"
    args = list(base["argv"])
    env = {}
    if chrome:
        args.insert(1, "--log-net-log=" + str(log))
    else:
        args[-2] = str(temp / "output.png")
        env.update(MOZ_LOG="timestamp,sync,nsHttp:5", MOZ_LOG_FILE=str(log))
    if mode == "attach":
        attached(root, state, attempt, temp, args)
    elif mode == "prepared":
        plan = dict(base)
    else:
        profile = temp / "profile"
        profile.mkdir()
        args[1:1] = (
            ["--user-data-dir=" + str(profile)]
            if chrome
            else ["-no-remote", "-profile", str(profile)]
        )
        args[-1] = state["url"]
        plan = dict(mode="launch", cwd=str(root), interval_ms=base["interval_ms"])
    if mode != "attach":
        output = launched(root, plan, args, env, attempt)
    witness = list(log_entries(browser, log))
    require(
        [name for name, _ in witness] == ["worker.js", "frame.html"], "missing or repeated work"
    )
    stamps = [stamp for _, stamp in witness]
    require(stamps[1] > stamps[0], "invalid network interval")
    attempt.update(
        markers_utc_ns=stamps,
        application_ns=stamps[1] - stamps[0],
        completed=COUNT,
        checksum=expected(COUNT),
        resolution_ns=1_000_000 if chrome else 1_000,
    )
    if chrome and mode != "attach":
        body = re.search(rb"<body>\s*(\d+/\d+)\s*</body>", output)
        require(
            body and body[1].decode() == f"{COUNT}/{expected(COUNT)}",
            "unexpected DOM",
        )
    elif not chrome:
        attempt["screenshot"] = file_digest(temp / "output.png")
    check_processes(attempt)


def check_processes(attempt):
    for key in ("browser", "observer"):
        if key not in attempt:
            continue
        observed = attempt[key]
        seen = {p["pid"] for p in observed["processes"]}
        require(
            observed["pid"] in seen and not any(k in observed for k in ("reused_pid", "error")),
            "incomplete process witness",
        )
    target = attempt["browser"] if attempt["mode"] == "attach" else attempt["observer"]
    require(
        attempt["application_pid"] in {p["pid"] for p in target["processes"]}, "missing browser"
    )
    if attempt["requested"] is not None:
        require(attempt["observer"]["pid"] == attempt["worker_pid"], "missing worker")


def baseline(attempt):
    return attempt["round"], attempt["mode"] == "attach"


def verify(root):
    os.environ["HUNIN_PERMISSIONS"] = "read"
    report = json.loads((root / "cost.json").read_bytes())
    require(report["binary"] == file_digest(BIN), "changed executable")
    requested = [(b, v) for b in report["browsers"] for v in report["variants"]]
    require(
        requested
        and len(requested) == len(set(requested))
        and all(b in BROWSERS and v in ("js", "ts") for b, v in requested)
        and 1 <= report["rounds"] <= 10
        and requested == [(g["browser"], g["variant"]) for g in report["runs"]],
        "missing or changed browser schedule",
    )
    count = 0
    for group in report["runs"]:
        browser = group["browser"]
        folder = root / (browser + "-" + group["variant"])
        schedule = [
            (r, mode, sources)
            for r in range(report["rounds"])
            for mode, sources in modes(browser)[:: 1 if r % 2 == 0 else -1]
        ]
        require(
            schedule == [(a["round"], a["mode"], a["requested"]) for a in group["attempts"]],
            "schedule mismatch",
        )
        if browser == "firefox":
            require(len({a["screenshot"] for a in group["attempts"]}) == 1, "different page output")
        build = group["build"]
        require(
            build["steps"] == COUNT and build["checksum"] == expected(COUNT), "unexpected inputs"
        )
        require(
            {"probe.js", "probe." + group["variant"], "probe.html", "hunin.js"}
            <= set(build["inputs"]),
            "missing script",
        )
        for path, value in build["inputs"].items():
            require(
                Path(path).name == path and file_digest(folder / path) == value, "changed script"
            )
        seen = set()
        direct = {baseline(a): a for a in group["attempts"] if a["requested"] is None}
        for index, attempt in enumerate(group["attempts"]):
            require(attempt["ok"], attempt.get("error"))
            require(attempt["index"] == index, "changed trial order")
            check_processes(attempt)
            first, last = attempt["markers_utc_ns"]
            require(last - first == attempt["application_ns"] > 0, "changed witness interval")
            require(
                attempt["application_delta_ns"]
                == attempt["application_ns"] - direct[baseline(attempt)]["application_ns"],
                "changed direct comparison",
            )
            require(
                attempt["completed"] == COUNT and attempt["checksum"] == expected(COUNT),
                "changed work",
            )
            if attempt["requested"] is None:
                continue
            key = attempt["recording"]
            require(key not in seen, "recording reused")
            seen.add(key)
            item = cli(folder, "get", id=key)
            summary = item["summary"]
            require(
                item["status"] == attempt["status"]
                and summary["sources"] == attempt["sources"]
                and {s["id"] for s in summary["sources"]} == set(attempt["requested"])
                and summary["execution"]["pid"] == attempt["application_pid"]
                and item["worker"]["pid"] == attempt["worker_pid"],
                "recording does not match trial",
            )
            require(digest(item["summary"]) == attempt["summary_digest"], key)
            require(witness(folder, attempt)[1] == attempt["evidence"], key)
            require(item["originals"] == attempt["originals"], key)
            count += 1
    require(count > 0, "no observations")
    print(json.dumps(dict(reopened_recordings=count, matched=True)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--retain", type=Path)
    group.add_argument("--verify", type=Path)
    parser.add_argument("--run", nargs="+", choices=BROWSERS, default=list(BROWSERS))
    parser.add_argument("--variants", nargs="+", choices=("js", "ts"), default=["js"])
    parser.add_argument("--rounds", type=int, choices=range(1, 11), default=2)
    args = parser.parse_args()
    if args.verify:
        return verify(args.verify)
    if len(set(args.run)) != len(args.run) or len(set(args.variants)) != len(args.variants):
        parser.error("each browser and variant can be selected once")
    root = args.retain.resolve()
    root.mkdir(mode=0o700, parents=True)
    report = dict(
        binary=file_digest(BIN),
        host=platform.platform(),
        arch=platform.machine(),
        started_utc=time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        uid=os.getuid(),
        rounds=args.rounds,
        browsers=args.run,
        variants=args.variants,
        runs=[],
        notes=[
            "Independent timing via browser network log start stamps for two synchronous requests. Includes the first local response, JS and any synchronous SDK delivery. Not isolated execution time.",
            "The document requests the final marker only for the expected count and checksum. Chromium DOM and Firefox screenshot comparisons check launch output.",
            "25 ms resource observations in all controls. CPU and peak memory belong to each observed process through its final snapshot. Browser services may be shared, short-lived children and final drain may be missed.",
            "Application deltas use direct work for launch and preparation and a separate already-running fixture for attachment. Different loopback serving and runtime setup can contribute to differences.",
            "First 100 observations, matching sample and counts at recording closure are rechecked. Disk growth counts retained project file lengths after capture. Temporary browser profiles and witness logs excluded.",
            "Host load uncontrolled, including concurrent validation. Partial coverage and gaps are recorded per source. No causal performance inference.",
        ],
    )
    for browser in args.run:
        for variant in args.variants:
            folder = root / (browser + "-" + variant)
            folder.mkdir()
            run = dict(browser=browser, variant=variant, attempts=[])
            report["runs"].append(run)
            cli(folder, "init")
            base, run["build"] = prepare(folder, browser, variant)
            with serve(folder) as state:
                for r in range(args.rounds):
                    batch = []
                    for mode, sources in modes(browser)[:: 1 if r % 2 == 0 else -1]:
                        attempt = dict(
                            index=len(run["attempts"]), round=r, mode=mode, requested=sources
                        )
                        batch.append(attempt)
                        run["attempts"].append(attempt)
                        try:
                            with tempfile.TemporaryDirectory() as temp:
                                trial(folder, browser, base, state, attempt, Path(temp))
                            attempt["ok"] = True
                        except Exception as err:
                            attempt.update(ok=False, error=str(err)[:600])
                            print(
                                browser,
                                variant,
                                r,
                                mode,
                                sources,
                                attempt["error"][:240],
                                flush=True,
                            )
                            (root / "cost.json").write_text(json.dumps(report, indent=2))
                            # A submitted launch may still be unwinding. Never
                            # start another trial after an uncertain shutdown.
                            raise SystemExit(1) from err
                    baselines = {baseline(t): t for t in batch if t["requested"] is None}
                    for t in batch:
                        direct = baselines[baseline(t)]
                        if t.get("screenshot") != direct.get("screenshot"):
                            t.update(ok=False, error="different page output")
                            (root / "cost.json").write_text(json.dumps(report, indent=2))
                            raise SystemExit(1)
                        t["application_delta_ns"] = t["application_ns"] - direct["application_ns"]
                    (root / "cost.json").write_text(json.dumps(report, indent=2))
                    print(
                        browser,
                        variant,
                        r,
                        sum(t["ok"] for t in batch),
                        "/",
                        len(batch),
                        flush=True,
                    )


if __name__ == "__main__":
    main()

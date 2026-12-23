"""Run isolated browser controls without routing the user's profile through Hunin."""

import hashlib
import os
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Event, Thread


def run(args, root):
    return subprocess.run(args, cwd=root, capture_output=True, check=True, timeout=35).stdout


def browser_version(binary, root):
    if sys.platform == "win32":
        # On Windows a browser invoked with --version may open its default profile.
        shell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        version = subprocess.check_output(
            [
                str(shell),
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "(Get-Item -LiteralPath $env:HUNIN_BROWSER_FILE).VersionInfo.ProductVersion",
            ],
            env=dict(os.environ, HUNIN_BROWSER_FILE=str(binary)),
            cwd=root,
            timeout=10,
        )
    else:
        version = run([str(binary), "--version"], root)
    if not version.strip():
        raise ValueError("browser version unavailable")
    return version.decode().strip()


def direct(base, root, argv, service=None, attach=None):
    """Serve only the control document. Attach after the first completed operation."""
    prefix = "/" + secrets.token_hex(32) + "/"
    page = (root / "standalone.html").read_bytes()
    page = page.replace(
        b"<body>",
        b"<body><script>"
        b"let before=0;for(let i=1;i<=4;i++)before+=i;"
        b"if(before===10){const request=new XMLHttpRequest();"
        b"request.open('GET','./started',false);request.send();}</script>",
    )
    entered = Event()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if self.path == prefix + "index.html":
                data = page
            elif self.path == prefix + "started":
                entered.set()
                data = b""
            else:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.send_header("Referrer-Policy", "no-referrer")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with (
        ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server,
        tempfile.TemporaryDirectory() as tmp,
    ):
        url = f"http://127.0.0.1:{server.server_port}{prefix}index.html"
        env = dict(os.environ)
        if service:
            # Start a separate session ourselves, without a Hunin recording or SDK.
            driver = Path(tmp) / "driver.cjs"
            shutil.copyfile(Path(__file__).parents[1] / "sources/browsers/safari.cjs", driver)
            (driver.parent / "identify-browser").touch()
            (driver.parent / "go").write_text("release")
            env.pop("NODE_OPTIONS", None)
            env.pop("NODE_USE_ENV_PROXY", None)
            env.update(
                HUNIN_SAFARI_TIMELINE=str(driver.parent / "result"),
                HUNIN_SAFARI_SERVICE=service,
                HUNIN_READY=str(driver.parent / "ready"),
                HUNIN_GO=str(driver.parent / "go"),
                HUNIN_PREPARATION_MS="30000",
            )
            command = [base["argv"][0], str(driver), url]
        else:
            command = argv("attach" if attach else "direct", url)
        server_thread = Thread(target=server.serve_forever, args=(0.05,))
        server_thread.start()
        try:
            with subprocess.Popen(
                command, cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE
            ) as child:
                try:
                    deadline = time.monotonic() + 30
                    while not entered.wait(0.01):
                        if child.poll() is not None or time.monotonic() >= deadline:
                            raise RuntimeError("independent browser never reached work")
                    if attach:
                        pid = (
                            int((driver.parent / "browser-pid").read_text())
                            if service
                            else child.pid
                        )
                        attach(pid)
                        if child.poll() is not None:
                            raise RuntimeError("browser workload ended before detach")
                    data, err = child.communicate(timeout=25)
                    if child.returncode:
                        raise RuntimeError(err.decode(errors="replace")[:512])
                    return data
                finally:
                    if child.poll() is None:
                        child.terminate()
                        try:
                            child.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            child.kill()
        finally:
            server.shutdown()
            server_thread.join()


def prepare_browser(cli, root, runtime, variant):
    safari = runtime == "safari"
    chrome = runtime == "chromium"
    key = "SAFARI_NODE" if safari else runtime.upper()
    binary = Path(os.environ["HUNIN_" + key]).resolve(strict=True)
    language = runtime if variant == "js" else ("browser" if chrome else runtime) + "-typescript"
    guide = cli(root, "sdk", language=language)
    script = guide["files"]["probe." + variant]
    # The worker starts during recording. The hidden frame runs the same asset
    # in another realm. All three leave a distinct, independently known leaf.
    script = (
        "function measured(){const end=performance.now()+950;while(performance.now()<end){}}\n"
        "function nested(){const end=performance.now()+450;while(performance.now()<end){}}\n"
        "if (window === top) {\n"
        + script.replace("let checksum", "measured();\nlet checksum")
        + "} else {nested(); observe('mark','frame_done');}\n"
    )
    worker = (
        "function workerTask(){const end=performance.now()+120;while(performance.now()<end){}}\n"
        "importScripts('./hunin.js');workerTask();observe('mark','worker_done');self.postMessage('done');\n"
    )
    if variant == "ts":
        worker += "declare function importScripts(path:string):void;\n"
        guide["build"].append("worker.ts")
    guide["files"]["worker." + variant] = worker
    guide["files"]["probe." + variant] = script
    guide["files"]["frame.html"] = guide["files"]["probe.html"]
    guide["files"]["probe.html"] = guide["files"]["probe.html"].replace(
        '<script src="./probe.js">',
        """<script>
const worker = new Worker('./worker.js');
worker.onmessage = event => {
    if (event.data === 'done') performance.mark('worker finished');
};
const frame = document.createElement('iframe');
frame.hidden = true;
frame.src = './frame.html';
document.documentElement.appendChild(frame);
</script>
<script src="./probe.js">""",
    )
    for name, text in guide["files"].items():
        (root / name).write_bytes(text.encode())
    if guide["build"]:
        compiler = shutil.which(guide["build"][0])
        if not compiler:
            raise FileNotFoundError("missing TypeScript compiler")
        guide["build"][0] = compiler
        run(guide["build"], root)
    base = guide["plan"]
    base["argv"][0] = str(binary)
    if runtime == "firefox":
        base["argv"][-2] = str(root / "hunin-firefox-probe.png")
    base.update(
        cwd=str(root), interval_ms=60, browser_worker="worker.js", browser_frame="frame.html"
    )
    code = (root / "probe.js").read_bytes()
    prefix = '<!doctype html><meta charset="utf-8"><body>'
    plain = root / "standalone.html"
    plain.write_bytes(
        prefix.encode() + b"<script>function observe(...args){}\n" + code + b"\n</script>"
    )
    control = root / "expected.html"
    control.write_text(prefix + "1777")
    version = browser_version("/usr/bin/safaridriver" if safari else binary, root)

    def argv(name, url):
        profile = root / name
        profile.mkdir()
        flags = (
            ["--user-data-dir=" + str(profile)]
            if chrome
            else ["-no-remote", "-profile", str(profile)]
        )
        return [str(binary), *flags, *base["argv"][1:-1], url]

    def output(stdout):
        if safari:
            return stdout.strip()
        if chrome:
            return b"1777" if re.search(rb"<body>\s*1777\s*</body>", stdout) else b""
        path = root / "hunin-firefox-probe.png"
        digest = hashlib.sha256(path.read_bytes()).digest()
        path.unlink()
        return digest

    service = None
    if safari:
        service = cli(root, "preview", plan=base)["binding"]["safari"]["tools"][0]["path"]
    reference = b"1777" if safari else output(run(argv("reference", control.as_uri()), root))
    if not reference or output(direct(base, root, argv, service)) != reference:
        raise ValueError("standalone document differs from independent reference")
    return (base, argv, output, reference, service, variant), dict(
        tool=str(binary),
        version=version,
        build=guide["build"],
        compiler=run([compiler, "--version"], root).decode().strip() if variant == "ts" else None,
        script=hashlib.sha256(code).hexdigest(),
        worker=hashlib.sha256((root / "worker.js").read_bytes()).hexdigest(),
        inputs={
            name: hashlib.sha256((root / name).read_bytes()).hexdigest() for name in guide["files"]
        },
        permissions="existing Safari automation authorization"
        if safari
        else "headless, fresh profile",
    )


def exercise_browser(cli, root, mode, prepared, *, request=None):
    base, argv, output, expected, service, variant = prepared
    profile = base["sources"][-1] if mode in ("combined", "prepared") else None
    safari = service is not None
    plan = dict(base)

    def record(pid=None):
        nonlocal plan, item, preview, handle
        if pid:
            plan = dict(mode="attach", pid=pid, interval_ms=20, duration_ms=175)
        preview = cli(root, "preview", plan=plan)
        if (
            pid
            and safari
            and not preview["binding"]["target"]["image"].endswith(
                "/Safari.app/Contents/MacOS/Safari"
            )
        ):
            raise RuntimeError("unexpected application image")
        handle = cli(root, "record", request=request or mode, preview=preview, plan=plan)["id"]
        item = cli(root, "wait", id=handle, timeout_ms=40000)

    item = preview = handle = None
    if mode == "attach":
        data = direct(base, root, argv, service, record)
    else:
        if mode == "launch":
            plan = dict(mode="launch", cwd=str(root), interval_ms=60, preparation_ms=30000)
            if safari:
                plan.update(
                    argv=base["argv"],
                    sources=["process", "safari.timeline"],
                    browser_page="standalone.html",
                    checks={"stdout": "1777\n", "exit_code": 0},
                )
            else:
                plan["argv"] = argv("launch", (root / "standalone.html").as_uri())
        elif mode == "prepared":
            plan["sources"] = ["process", profile]
            plan["checks"] = {"exit_code": 0}
        if safari and profile:
            if "HUNIN_ACORN" not in os.environ:
                return dict(
                    support="blocked",
                    reason="set HUNIN_ACORN to a trusted Acorn 8 CommonJS distribution",
                )
            plan["browser_wait"] = "worker finished"
            plan["browser_instrument"] = str(Path(os.environ["HUNIN_ACORN"]).resolve(strict=True))
        record()
        data = (item["summary"]["execution"]["stdout"] or "").encode()
    summary = item["summary"]
    result = summary["execution"]
    agrees = output(data) == expected and (mode == "attach" or result["exit_code"] == 0)
    pid = plan["pid"] if mode == "attach" else result["browser"]["pid"] if safari else result["pid"]
    metrics = cli(root, "query", id=handle, source="process", limit=1000)["rows"]
    metrics = [row for row in metrics if row["pid"] == pid]
    counts = {
        name: len(
            {row["time_ns"] for row in metrics if row["name"] == name and row["value"] is not None}
        )
        for name in ("cpu_time", "resident_memory")
    }
    evidence = dict(
        recording=handle,
        support="unknown",
        counts=counts,
        application_output=agrees,
        scope="shared Safari application excluding WebContent"
        if safari
        else "browser root process",
        launches=preview["effects"]["launches"],
        mode=plan["mode"],
        profile=profile,
        sources=summary["sources"],
        execution=metrics[0]["target"] if metrics else None,
        pid=pid,
        observed_ns=[metrics[0]["time_ns"], metrics[-1]["time_ns"]] if metrics else [],
        smoke=agrees
        and min(counts.values()) >= 2
        and len({row["target"] for row in metrics}) == 1
        and item["status"] == ("stopped" if mode == "attach" else "complete"),
        missing="provider completeness, short-work and interruption controls",
    )
    if profile:
        wanted = {"measured": ("probe", 0), "nested": ("probe", 1), "workerTask": ("worker", 0)}
        code = {}
        for name, (source, line) in wanted.items():
            matches = cli(
                root, "query", id=handle, source=profile, query={"anywhere": name}, limit=1
            )
            if not matches["rows"]:
                continue
            sample = matches["rows"][0]
            frame = next(f for f in sample["stack"] if f.get("name") == name)
            original = frame.get("original", {})
            if (
                original.get("lineNumber") == line
                and Path(original.get("file", "")).name == source + "." + variant
                and frame.get("build")
                == hashlib.sha256((root / (source + ".js")).read_bytes()).hexdigest()
            ):
                code[name] = dict(
                    file=Path(original["file"]).name,
                    line=line,
                    column=original["columnNumber"],
                    weight=matches["result"]["included"],
                    build=frame["build"],
                    worker=sample.get("worker"),
                    context=sample.get("context"),
                )
        evidence["code"] = code
        evidence["smoke"] &= set(code) == set(wanted)
        if evidence["smoke"] and not safari:
            evidence["smoke"] &= code["measured"]["worker"] != code["workerTask"]["worker"]
        evidence["method"] = "instrumented entry" if safari else "engine sample"
    if mode == "combined":
        sdk = cli(root, "query", id=handle, source="sdk")["rows"]
        evidence["sdk_agrees"] = any(
            r.get("context_kind") == "page"
            and r.get("name") == "checksum"
            and r.get("value") == 1777
            for r in sdk
        )
        contexts = {r.get("context_kind"): r["context"] for r in sdk}
        evidence["sdk_contexts"] = sorted(contexts)
        if safari:
            evidence["sdk_linked"] = set(contexts.values()) == {
                item["context"] for item in code.values()
            }
            evidence["smoke"] &= evidence["sdk_linked"]
        evidence["smoke"] &= (
            evidence["sdk_agrees"]
            and set(contexts) == {"page", "worker", "frame"}
            and len(set(contexts.values())) == 3
        )
    return evidence

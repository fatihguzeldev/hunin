"""Run isolated browser controls without routing the user's profile through Hunin."""

import hashlib
import os
import re
import subprocess
from pathlib import Path


def run(args, root):
    return subprocess.run(args, cwd=root, capture_output=True, check=True, timeout=35).stdout


def prepare_browser(cli, root, runtime, variant):
    if runtime == "safari":
        node = Path(os.environ["HUNIN_SAFARI_NODE"]).resolve(strict=True)
        lang = "safari-typescript" if variant == "ts" else "safari"
        guide = cli(root, "sdk", language=lang)
        for name, data in guide["files"].items():
            if name == "probe." + variant:
                data = (
                    "const deadline=performance.now()+550;while(performance.now()<deadline){}\n"
                    + data
                )
            (root / name).write_text(data)
        if guide["build"]:
            run(guide["build"], root)
        plan = guide["plan"]
        plan["argv"][0] = str(node)
        plan.update(cwd=str(root), interval_ms=75)
        version = run(["/usr/bin/safaridriver", "--version"], root).decode().strip()
        return plan, dict(
            tool=str(node),
            version=version,
            build=guide["build"],
            script=hashlib.sha256((root / "probe.js").read_bytes()).hexdigest(),
        )
    binary = Path(os.environ["HUNIN_" + runtime.upper()]).resolve(strict=True)
    chrome = runtime == "chromium"
    language = runtime if variant == "js" else ("browser" if chrome else runtime) + "-typescript"
    guide = cli(root, "sdk", language=language)
    for name, text in guide["files"].items():
        if name == "probe." + variant:
            text = (
                "function measured(){const end=performance.now()+550;while(performance.now()<end){}}\nmeasured();\n"
                + text
            )
        (root / name).write_text(text)
    if guide["build"]:
        run(guide["build"], root)
    base = guide["plan"]
    base["argv"][0] = str(binary)
    if not chrome:
        base["argv"][-2] = str(root / "hunin-firefox-probe.png")
    base.update(cwd=str(root), interval_ms=60)
    # Use a stand-alone document and an independent reference with the expected
    # text. The prepared case uses the same compiled JS with the actual SDK.
    script = (root / "probe.js").read_text()
    prefix = '<!doctype html><meta charset="utf-8"><body>'
    plain = root / "standalone.html"
    plain.write_text(prefix + "<script>function observe(...args){}\n" + script + "</script>")
    control = root / "expected.html"
    control.write_text(prefix + "1777")
    version = run([str(binary), "--version"], root).decode().strip()

    def argv(name, url):
        profile = root / name
        profile.mkdir()
        flags = (
            ["--user-data-dir=" + str(profile)]
            if chrome
            else ["-no-remote", "-profile", str(profile)]
        )
        return [str(binary), *flags, *base["argv"][1:-1], url.as_uri()]

    def output(stdout):
        if chrome:
            return b"1777" if re.search(rb"<body>\s*1777\s*</body>", stdout) else b""
        path = root / "hunin-firefox-probe.png"
        digest = hashlib.sha256(path.read_bytes()).digest()
        path.unlink()
        return digest

    reference = output(run(argv("reference", control), root))
    if not reference or output(run(argv("direct", plain), root)) != reference:
        raise ValueError("standalone document differs from independent reference")
    return (base, lambda key: argv(key, plain), output, reference), dict(
        tool=str(binary),
        version=version,
        build=guide["build"],
        script=hashlib.sha256(script.encode()).hexdigest(),
    )


def exercise_browser(cli, root, mode, prepared):
    if isinstance(prepared, dict):
        if mode in ("launch", "attach"):
            return dict(
                support="missing implementation",
                reason="the isolated Safari timeline requires preparation",
            )
        plan = dict(prepared)
        if mode == "prepared":
            plan["sources"] = ["process", "safari.timeline"]
            plan["checks"] = {"exit_code": 0, "stdout": "1777\n"}
        review = cli(root, "preview", plan=plan)
        handle = cli(root, "record", request=mode, plan=plan, preview=review)["id"]
        item = cli(root, "wait", id=handle, timeout_ms=30000)
        summary = item["summary"]
        timeline = cli(root, "query", id=handle, source="safari.timeline", limit=1)
        measured = timeline["result"]["included"]
        agrees = summary["execution"]["stdout"] == "1777\n"
        if mode == "combined":
            sdk = cli(root, "query", id=handle, source="sdk")["rows"]
            agrees &= any(r.get("name") == "checksum" and r.get("value") == 1777 for r in sdk)
        return dict(
            support="unknown",
            application_output=agrees,
            smoke=agrees and item["status"] == "complete" and measured > 0,
            scope="Node coordinator and WebKit page timing only",
            timeline_rows=measured,
            missing="Safari process resource attribution and independent code samples",
            sources=summary["sources"],
        )
    base, argv, output, expected = prepared
    process = None
    profile = base["sources"][-1] if mode in ("combined", "prepared") else None
    if profile:
        plan = dict(base)
        if mode == "prepared":
            plan["sources"] = ["process", profile]
            plan["checks"] = {"exit_code": 0}
    elif mode == "launch":
        plan = dict(
            mode="launch", argv=argv("launch"), cwd=str(root), interval_ms=60, preparation_ms=30000
        )
    else:
        process = subprocess.Popen(
            argv("attach"), cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE
        )
        plan = dict(mode="attach", pid=process.pid, interval_ms=20, duration_ms=150)
    try:
        preview = cli(root, "preview", plan=plan)
        handle = cli(root, "record", request=mode, preview=preview, plan=plan)["id"]
        item = cli(root, "wait", id=handle, timeout_ms=30000)
        if process and process.poll() is not None:
            raise ValueError("borrowed browser exited before detach")
    finally:
        if process:
            try:
                data, _ = process.communicate(timeout=25)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                raise
    summary = item["summary"]
    result = summary["execution"]
    if not process:
        data = (result["stdout"] or "").encode()
    agrees = (
        output(data) == expected and (process.returncode if process else result["exit_code"]) == 0
    )
    metrics = cli(root, "query", id=handle, source="process", limit=1000)["rows"]
    counts = {
        name: sum(r.get("name") == name for r in metrics)
        for name in ("cpu_time", "resident_memory")
    }
    evidence = dict(
        support="unknown",
        counts=counts,
        application_output=agrees,
        scope="browser root process",
        launches=preview["effects"]["launches"],
        mode=plan["mode"],
        profile=profile,
        sources=summary["sources"],
        execution=result["target"],
        smoke=agrees
        and min(counts.values()) >= 2
        and item["status"] == ("stopped" if process else "complete"),
    )
    if profile:
        rows = cli(root, "query", id=handle, source=profile, limit=1)
        evidence["profile_rows"] = rows["result"]["included"]
        evidence["smoke"] &= bool(evidence["profile_rows"])
    if mode == "combined":
        sdk = cli(root, "query", id=handle, source="sdk")["rows"]
        evidence["sdk_agrees"] = any(
            r.get("name") == "checksum" and r.get("value") == 1777 for r in sdk
        )
        evidence["smoke"] &= evidence["sdk_agrees"]
    return evidence

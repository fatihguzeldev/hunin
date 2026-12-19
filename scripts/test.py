"""run hunin test suites against the tests compiled for this host."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


# these entry points are launched by a parent test with a private environment.
CHILDREN = {
    "hunin-app::borrowed": {"fixture_process"},
    "hunin-app::lifecycle": {"interrupted_capture_worker"},
    "hunin-app::measurements": {"jobs::native_workload", "journey::recover_export"},
    "hunin-core::control": {"recovery::crash_worker", "runs::capture_worker", "runs::workload"},
    "hunin-platforms::native": {"windows::etw_busy_child", "windows::etw_privilege_disabled_child"},
    "hunin-platforms::overhead": {"observer_worker"},
    "hunin-platforms::process": {"windows::lifetimes::windows_lifetime_fixture"},
    "hunin-platforms::symbol_budget": {"symbol_budget_fixture"},
}

# when a binary mixes environments, match the more specific module first.
SUITES = {
    "sdk": ("hunin-runtimes::sdk", "hunin-app::sidecar::guide::tests"),
    "browser": (
        "hunin-app::sidecar::guide::browser_tests",
        "hunin-app::capture::stdout_control::browser_driver_stdout_cannot_rewrite_or_complete_the_control_channel",
        "hunin-app::investigation::browsers",
        "hunin::probe::custom",
        "hunin-runtimes::browser",
    ),
    "safari": ("hunin-app::investigation::browsers::safari_asset_investigation",),
    "native": (
        "hunin-platforms::native",
        "hunin-platforms::handoff",
        "hunin-app::investigation::native",
    ),
    "runtime": (
        "hunin-app::capture",
        "hunin-app::investigation::assets",
        "hunin-app::investigation::preview",
        "hunin-app::lifecycle",
        "hunin::mcp",
        "hunin::probe",
        "hunin-runtimes::assets",
        "hunin-runtimes::control",
        "hunin-runtimes::extraction",
        "hunin-runtimes::handoff",
        "hunin-runtimes::mapping",
        "hunin-runtimes::prepared",
    ),
    "scale": (
        "hunin::cli::reads::large_profile_reopens_and_ranks_all_rows",
        "hunin-core::query::scale",
        "hunin-core::retrieval::index",
        "hunin-runtimes::browser::profiles::gecko_large_profile",
        "hunin-core::records::spool::tests",
        "hunin-runtimes::profile::tests::large_v8_profile",
    ),
    "benchmark": ("hunin::observer_cost", "hunin-platforms::overhead"),
}


def classify(binary, name):
    if name in CHILDREN.get(binary, ()):
        return "child"
    path = f"{binary}::{name}"
    matches = [
        (len(prefix), suite)
        for suite, prefixes in SUITES.items()
        for prefix in prefixes
        if path == prefix or path.startswith(prefix + "::")
    ]
    if not matches:
        raise SystemExit(f"unassigned ignored test: {path}")
    return max(matches)[1]


def inventory(build):
    data = subprocess.check_output(["cargo", "nextest", "list", *build, "--message-format", "json"])
    for binary, target in json.loads(data)["rust-suites"].items():
        for name, test in target["testcases"].items():
            if test["ignored"]:
                yield classify(binary, name), binary, name
            elif name in CHILDREN.get(binary, ()):
                raise SystemExit(f"child fixture enabled as a test: {binary}::{name}")


def prepare(suite, root):
    env = os.environ
    env.setdefault("HUNIN_PYTHON", sys.executable)
    env.setdefault("HUNIN_PYTHON3", env["HUNIN_PYTHON"])
    for tool in (
        "node",
        "pypy3",
        "java",
        "javac",
        "ruby",
        "go",
        "php",
        "dotnet",
        "bun",
        "deno",
        "tsc",
        "firefox",
        "geckodriver",
        "safaridriver",
    ):
        path = shutil.which(tool)
        if path:
            env.setdefault("HUNIN_" + tool.upper(), path)
    if "HUNIN_PYPY" in env:
        env["HUNIN_PYPY3"] = env["HUNIN_PYPY"]
    elif "HUNIN_PYPY3" in env:
        env["HUNIN_PYPY"] = env["HUNIN_PYPY3"]
    if "HUNIN_NODE" in env:
        env.setdefault("HUNIN_BABEL_NODE", env["HUNIN_NODE"])
    if suite in ("native", "benchmark") and sys.platform == "darwin":
        env.setdefault("HUNIN_MACOS_SIGN_IDENTITY", "-")
    if suite in ("runtime", "sdk"):
        env.setdefault("HUNIN_CLR_DATA_ROOT", str(root))
    if suite == "benchmark" and "HUNIN_BENCH_RUNTIME" not in env:
        env["HUNIN_BENCH_RUNTIME"] = "node"
        env["HUNIN_BENCH_EXECUTABLE"] = env["HUNIN_NODE"]
    if suite == "browser":
        chrome = env.get("HUNIN_CHROMIUM") or env.get("HUNIN_CHROME")
        chrome = chrome or shutil.which("chromium") or shutil.which("google-chrome")
        if chrome:
            env.setdefault("HUNIN_CHROME", chrome)
            env.setdefault("HUNIN_CHROMIUM", chrome)


def main(root):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("suite", choices=["list", "default", *SUITES])
    parser.add_argument("--exact", help="full test name within the selected suite")
    args = parser.parse_args()
    os.chdir(Path(__file__).resolve().parents[1])
    prepare(args.suite, root)
    build = ["--locked", "--workspace"]
    if args.suite in ("scale", "benchmark", "browser"):
        build.append("--release")
    tests = list(inventory(build))
    if args.suite == "list":
        for suite, binary, name in sorted(tests):
            print(suite, binary, name)
        return

    run = ["cargo", "nextest", "run", *build, "--no-tests", "fail", "--no-fail-fast"]
    if args.suite == "default":
        if args.exact:
            parser.error("--exact is for opt-in suites")
        subprocess.run(run, check=True)
        subprocess.run(["cargo", "test", "--workspace", "--locked", "--doc"], check=True)
        scripts = sorted(Path("runtimes/tests/node").glob("*.cjs"))
        if not scripts:
            raise SystemExit("no node tests found")
        subprocess.run([os.environ.get("HUNIN_NODE", "node"), "--test", *scripts], check=True)
        return

    selected = [
        f"(binary_id(={binary}) & test(={name}))"
        for suite, binary, name in tests
        if suite == args.suite and (args.exact is None or name == args.exact)
    ]
    if not selected:
        parser.error("no matching tests on this host")
    if args.exact and len(selected) != 1:
        parser.error("test name matches more than one binary")
    if args.suite == "browser":
        import browser_fixtures

        browser_fixtures.prepare(
            root,
            [
                name
                for _, binary, name in tests
                if binary == "hunin-runtimes::browser"
                and (args.exact is None or name == args.exact)
            ],
        )
    if args.suite in ("scale", "benchmark", "native", "browser"):
        run.extend(["--test-threads", "1"])
    if args.suite == "benchmark":
        output = tempfile.mkdtemp(prefix="hunin-bench-", dir=os.environ.get("RUNNER_TEMP"))
        print(f"benchmark reports: {output}", flush=True)
        os.environ["HUNIN_BENCH_OUTPUT"] = os.environ["HUNIN_NATIVE_BENCH_OUTPUT"] = output
    subprocess.run([*run, "--run-ignored", "ignored-only", "-E", " | ".join(selected)], check=True)


if __name__ == "__main__":
    try:
        with tempfile.TemporaryDirectory(
            prefix="hn-", dir="/tmp" if os.name == "posix" else None
        ) as work:
            main(Path(work))
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode) from None

"""run hunin test suites against the tests compiled for this host."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile


# these entry points are launched by a parent test with a private environment.
CHILDREN = {
    "hunin-app::borrowed": {"fixture_process"},
    "hunin-app::lifecycle": {"interrupted_capture_worker"},
    "hunin-app::measurements": {"jobs::native_workload", "journey::recover_export"},
    "hunin-core::control": {"recovery::crash_worker", "runs::capture_worker", "runs::workload"},
    "hunin-platforms::native": {"windows::etw_busy_child", "windows::etw_privilege_disabled_child"},
    "hunin-platforms::overhead": {"observer_worker"},
    "hunin-platforms::process": {"windows_lifetimes::windows_lifetime_fixture"},
    "hunin-platforms::symbol_budget": {"symbol_budget_fixture"},
}

# when a binary mixes environments, match the more specific module first.
SUITES = {
    "sdk": ("hunin-runtimes::sdk", "hunin-app::sidecar::guide::tests"),
    "browser": (
        "hunin-app::sidecar::guide::browser_tests",
        "hunin-app::capture::stdout_control::browser_driver_stdout_cannot_rewrite_or_complete_the_control_channel",
        "hunin-app::investigation::browsers",
        "hunin-app::probe::custom",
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
        "hunin-app::mcp",
        "hunin-app::probe",
        "hunin-runtimes::assets",
        "hunin-runtimes::control",
        "hunin-runtimes::extraction",
        "hunin-runtimes::handoff",
        "hunin-runtimes::mapping",
        "hunin-runtimes::prepared",
    ),
    "scale": ("hunin-core::query::scale", "hunin-core::retrieval::index"),
    "benchmark": ("hunin-app::observer_cost", "hunin-platforms::overhead"),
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("suite", choices=["list", "default", *SUITES])
    parser.add_argument("--exact", help="full test name within the selected suite")
    args = parser.parse_args()
    os.chdir(Path(__file__).resolve().parents[1])
    build = ["--locked", "--workspace"]
    if args.suite in ("scale", "benchmark"):
        build.append("--release")
    tests = list(inventory(build))
    if args.suite == "list":
        for suite, binary, name in sorted(tests):
            print(suite, binary, name)
        return

    run = ["cargo", "nextest", "run", *build, "--no-tests", "fail"]
    if args.suite == "default":
        if args.exact:
            parser.error("--exact is for opt-in suites")
        subprocess.run(run, check=True)
        subprocess.run(["cargo", "test", "--workspace", "--locked", "--doc"], check=True)
        scripts = sorted(Path("runtimes/tests").glob("*.cjs"))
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
    if args.suite in ("scale", "benchmark", "native", "browser"):
        run.extend(["--test-threads", "1"])
    if args.suite == "benchmark":
        output = tempfile.mkdtemp(prefix="hunin-bench-")
        print(f"benchmark reports: {output}", flush=True)
        os.environ["HUNIN_BENCH_OUTPUT"] = os.environ["HUNIN_NATIVE_BENCH_OUTPUT"] = output
    subprocess.run([*run, "--run-ignored", "ignored-only", "-E", " | ".join(selected)], check=True)


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode) from None

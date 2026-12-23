"""Run project tests or an opt-in live control on the selected host."""

import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
CONTROLS = {
    "sdk": "installed_bundles",
    "go": "go_profile_and_sdk_are_independent",
    "stacks": "call_counters_and_stacks",
    "page": "browser_page_sdk",
    "linux-cgroup": "cgroup_totals_belong_to_the_group",
    "linux-calls": "instrumented_recursive_calls",
    "linux-perf": "linux_perf_busy_and_sleeping_worker",
    "linux-wall": "sampled_rust_stacks_are_bound_to_the_running_elf",
    "safari": "safari_page_sdk",
    "page-ts": "browser_typescript_sdk",
    "browser": "chromium_startup_trace",
    "managed": "managed_profiles",
    "bun": "bun_cpu",
    "memory": "allocations_and_gc",
    "firefox": "firefox_shutdown_profile",
    "metal": "metal_commands",
    "counters": "hardware_counters",
    "sample": "macos_wall_stacks",
    "windows-etw": "windows_etw_roundtrip",
    "deno": "deno_cpu",
    "xdebug": "xdebug_calls",
}


def run(*command):
    subprocess.run(command, cwd=ROOT, check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("suite", choices=["default", "list", "gui", *CONTROLS])
    args = parser.parse_args()
    if args.suite == "list":
        print("default     workspace, doctests and cross-process contracts")
        print("gui         browser controls with HUNIN_CHROMIUM and playwright-core")
        for name, case in CONTROLS.items():
            print(f"{name:11} {case}")
        return
    if args.suite in {"default", "gui", "go"}:
        run("cargo", "build", "--workspace", "--locked")
    if args.suite == "gui":
        run(
            "node",
            "--test",
            "--test-concurrency=1",
            *map(str, sorted((ROOT / "clients/gui").glob("*.cjs"))),
        )
    elif args.suite == "default":
        if shutil.which("cargo-nextest"):
            run("cargo", "nextest", "run", "--locked", "--workspace")
            run("cargo", "test", "--workspace", "--locked", "--doc")
        else:
            run("cargo", "test", "--workspace", "--locked")
        run(sys.executable, "tests/workspace.py", "Workspace", "-v")
        run(sys.executable, "tests/delivery.py", "-v")
        run(sys.executable, "tests/knowledge.py", "-v")
        run(sys.executable, "tests/admission.py", "-v")
        run(sys.executable, "tests/experiments.py", "-v")
        run(sys.executable, "tests/methods.py", "-v")
        run(sys.executable, "tests/preparation.py", "-v")
        run(sys.executable, "tests/external.py", "-v")
        run(sys.executable, "tests/test_report.py", "-v")
    else:
        case = CONTROLS[args.suite]
        if args.suite == "go" and not shutil.which("go"):
            parser.error("Go must be present on PATH")
        if args.suite == "sdk" and not os.environ.get("HUNIN_TEST_SDK"):
            parser.error("select installed languages via HUNIN_TEST_SDK, e.g. c,cpp,python")
        args_list = ["cargo", "test", "-p", "hunin-capture", "--locked", "--tests"]
        cases = subprocess.check_output(
            [*args_list, "--", "--list", "--ignored"], cwd=ROOT, text=True
        )
        if f"{case}: test" not in cases.splitlines():
            parser.error("missing test on this platform")
        run(*args_list, case, "--", "--ignored", "--exact")
        if args.suite == "go":
            run(sys.executable, "tests/workspace.py", "Profiles", "-v")


if __name__ == "__main__":
    main()

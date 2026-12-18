"""select push checks from the full change between the two push endpoints."""

from fnmatch import fnmatchcase
import json
import os
import subprocess
import sys


LINUX = "ubuntu-24.04"
MACOS = "macos-26"
WINDOWS = "windows-2025"
ALL = [LINUX, MACOS, WINDOWS]

# follow the cfg gates at module declarations. recording parsers can be portable
# even when the platform that produced the recording is part of their name.
PATHS = {
    "README.md": [],
    "AGENTS.md": [],
    "agents/*.md": [],
    ".agents/skills/*.md": [],
    "platforms/src/os/windows/*": [WINDOWS],
    "platforms/src/native/windows/*": [WINDOWS],
    "platforms/src/native/perf/linux/*": [LINUX],
    "platforms/src/native/macos/mach/*": [MACOS],
    "platforms/src/os/linux.rs": [LINUX],
    "platforms/src/os/macos.rs": [MACOS],
    "platforms/src/os/unix.rs": [LINUX, MACOS],
    "platforms/src/native/macos/index.rs": [MACOS],
    "platforms/src/native/macos/profile.rs": [MACOS],
    "platforms/src/native/macos/xctrace/live.rs": [MACOS],
    "platforms/tests/fixtures/native.c": [LINUX, MACOS],
    "platforms/tests/fixtures/native.cpp": [LINUX, MACOS],
    "platforms/tests/fixtures/native.rs": [LINUX, MACOS],
    "platforms/tests/fixtures/native_windows.cpp": [WINDOWS],
    "platforms/tests/fixtures/perf-map-replacement.c": [LINUX],
    "platforms/tests/native/linux.rs": [LINUX],
    "platforms/tests/native/macos.rs": [MACOS],
    "platforms/tests/native/mach_launch.rs": [MACOS],
    "platforms/tests/native/mach_symbols.rs": [MACOS],
    "platforms/tests/native/windows.rs": [WINDOWS],
    "platforms/tests/process/lifetimes.rs": [LINUX, MACOS],
    "platforms/tests/process/windows_lifetimes.rs": [WINDOWS],
    "platforms/tests/process/windows_process.rs": [WINDOWS],
    "runtimes/tests/browser/safari_instrument.rs": [MACOS],
}


def select(paths):
    selected = set()
    for path in paths:
        for pattern, platforms in PATHS.items():
            if fnmatchcase(path, pattern):
                selected.update(platforms)
                break
        else:
            return ALL, True
    return [runner for runner in ALL if runner in selected], False


def plan(before, after):
    if not before or before == "0" * 40:
        return ALL, True
    # treat moves as a deletion and an addition so both platforms are checked.
    diff = subprocess.run(
        ["git", "diff", "--name-only", "--no-renames", "-z", before, after, "--"],
        capture_output=True,
    )
    if diff.returncode:
        print("push diff unavailable, running all checks", file=sys.stderr)
        return ALL, True
    return select(os.fsdecode(path) for path in diff.stdout.split(b"\0") if path)


if __name__ == "__main__":
    runners, helpers = plan(os.environ["BEFORE"], os.environ["GITHUB_SHA"])
    print(f"os={json.dumps(runners)}")
    print(f"helpers={json.dumps(helpers)}")

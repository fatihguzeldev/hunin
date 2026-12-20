import subprocess
import unittest
from unittest.mock import patch

from checks import ALL, LINUX, MACOS, WINDOWS, plan, select


class CheckSelection(unittest.TestCase):
    def test_platforms_follow_module_boundaries(self):
        for path, expected in (
            ("platforms/src/os/windows/job.rs", [WINDOWS]),
            ("platforms/src/os/macos.rs", [MACOS]),
            ("platforms/tests/fixtures/native/affinity.c", [LINUX]),
            ("platforms/tests/fixtures/native/mach_startup.c", [MACOS]),
            ("platforms/src/os/linux.rs", [LINUX]),
            ("platforms/src/os/unix.rs", [LINUX, MACOS]),
            ("platforms/src/native/macos/mach/launch.c", [MACOS]),
            ("platforms/src/native/perf/linux/events.rs", [LINUX]),
            ("platforms/tests/fixtures/native/native_windows.cpp", [WINDOWS]),
            ("platforms/tests/fixtures/native/native.cpp", [LINUX, MACOS]),
            ("platforms/tests/native/macos/launch.rs", [MACOS]),
            ("platforms/tests/process/windows/lifetimes.rs", [WINDOWS]),
        ):
            with self.subTest(path=path):
                self.assertEqual(select([path]), (expected, False))

    def test_docs_do_not_add_builds(self):
        docs = [
            "README.md",
            "agents/commits.md",
            "skills/hunin-performance/SKILL.md",
            "skills/hunin-performance/references/cpu.md",
        ]
        self.assertEqual(select(docs), ([], False))
        self.assertEqual(select([*docs, "platforms/tests/native/windows.rs"]), ([WINDOWS], False))

    def test_shared_or_unrecognized_changes_run_everything(self):
        for path in (
            "core/src/lib.rs",
            "Cargo.lock",
            "platforms/src/os/mod.rs",
            "platforms/src/native/macos/sample.rs",
            "platforms/src/os/windows_backup/new.rs",
            "new/file.md",
        ):
            with self.subTest(path=path):
                self.assertEqual(select(["platforms/src/os/macos.rs", path]), (ALL, True))

    def test_unavailable_base_runs_everything(self):
        self.assertEqual(plan("0" * 40, "HEAD"), (ALL, True))
        with (
            patch("checks.subprocess.run", return_value=subprocess.CompletedProcess([], 1)),
            patch("sys.stderr"),
        ):
            self.assertEqual(plan("missing", "HEAD"), (ALL, True))

    def test_moves_include_both_paths(self):
        paths = b"platforms/src/os/windows/job.rs\0platforms/src/os/macos.rs\0"
        with patch(
            "checks.subprocess.run", return_value=subprocess.CompletedProcess([], 0, paths)
        ) as diff:
            self.assertEqual(plan("before", "after"), ([MACOS, WINDOWS], False))
            self.assertIn("--no-renames", diff.call_args.args[0])

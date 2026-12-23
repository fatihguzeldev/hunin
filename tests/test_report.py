"""Do not let mixed host evidence silently become a support claim."""

import json
from pathlib import Path
import tempfile
import unittest

from report import collect


class Report(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def control(self, name, **outcome):
        path = self.root / name
        data = {
            "binary": "build",
            "host": "Linux",
            "arch": "aarch64",
            "os": "test",
            "uid": 1000,
            "results": [
                {
                    "host": "Linux",
                    "runtime": "python",
                    "mode": "attach",
                    "variants": {"default": outcome},
                }
            ],
        }
        path.write_text(json.dumps(data))
        return path

    def test_reject_wrong_interpreter(self):
        path = self.control("bad", smoke=True, configuration={"implementation": "PyPy"})
        with self.assertRaisesRegex(ValueError, "interpreter"):
            collect([(path, None)])

    def test_all_attempts_keep_their_configuration(self):
        blocked = self.control("normal", support="blocked")
        other = self.control("alternative", smoke=True, configuration={"implementation": "CPython"})
        report = collect([(blocked, None), (other, "alternative")])
        self.assertEqual(report["pairs"], 46)
        self.assertEqual(len(report["results"]), 184)
        self.assertEqual(report["primary_variants"], {"blocked": 1, "unexercised": 247})
        self.assertEqual(report["alternative_only_passes"], 1)
        attempt = report["results"][1]["variants"]["default"]
        self.assertEqual(len(attempt["attempts"]), 2)
        self.assertEqual(attempt["support"], "unknown")
        self.assertEqual(attempt["latest_primary_smoke"], "blocked")


if __name__ == "__main__":
    unittest.main()

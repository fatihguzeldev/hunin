"""Bounded large recording transfer, including a failure after the last row."""

import hashlib
import json
import os
import unittest

from workspace import Client


class Portable(Client):
    def test_large(self):
        profile = self.root / "log.jsonl"
        with profile.open("wb") as f:
            for n in range(512):
                body = (
                    json.dumps({"pad": "", "value": n, "unit": "count"}).encode()
                    + b"\n"
                )
                f.write(body.replace(b'""', b'"' + b"x" * (65536 - len(body)) + b'"'))
        self.assertEqual(profile.stat().st_size, 32 << 20)
        digest = hashlib.sha256(profile.read_bytes()).hexdigest()
        imported = self.run_op(
            "import", request="profile", path=str(profile), format="jsonl"
        )
        profile.unlink()
        self.assertEqual(imported["status"], "complete")
        path = self.root / "case.hunin"
        request = dict(id=imported["id"], request="bundle", path=str(path))
        receipt = self.run_op("export", **request)
        self.assertEqual(receipt["status"], "complete", receipt)
        self.assertEqual(receipt["encoding"], "hunin.recording/3-stream")
        self.assertGreater(receipt["size"], 64 << 20)
        self.assertEqual(
            receipt["sha256"], hashlib.sha256(path.read_bytes()).hexdigest()
        )
        self.assertEqual(self.run_op("export", **request), receipt)
        self.project = self.root / "other"
        self.run_op("init")
        before = self.run_op("status")["revision"]
        with path.open("r+b") as stream:
            stream.seek(-1, os.SEEK_END)
            last = stream.read(1)[0]
            stream.seek(-1, os.SEEK_END)
            stream.write(bytes([last ^ 1]))
        failure = self.run_op("restore", request="damaged", path=str(path), reject=True)
        self.assertIn("digest", failure)
        self.assertEqual(self.run_op("status")["revision"], before)
        self.assertEqual(self.run_op("space")["original_payload_bytes"], 0)
        with path.open("r+b") as stream:
            stream.seek(-1, os.SEEK_END)
            stream.write(bytes([last]))
        restored = self.run_op(
            "restore", request="copy", path=str(path), sha256=receipt["sha256"]
        )
        item = self.run_op("get", id=restored["id"])
        self.assertEqual(item["historical"]["id"], imported["id"])
        self.assertEqual(item["sha256"], receipt["sha256"])
        original = item["originals"][0]
        self.assertEqual(original["projected_rows"], 512)
        result = self.run_op(
            "query",
            id=item["id"],
            artifact=original["id"],
            query={"op": "total", "field": "value"},
        )
        self.assertEqual(result["rows"][0]["value"], sum(range(512)))
        out = self.root / "recovered"
        self.run_op(
            "export",
            id=item["id"],
            artifact=original["id"],
            request="raw",
            path=str(out),
        )
        self.assertEqual(hashlib.sha256(out.read_bytes()).hexdigest(), digest)


if __name__ == "__main__":
    unittest.main()

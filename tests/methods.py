"""An experiment definition alone never dispatches a program."""

import json
import sys
import unittest

from workspace import Client


class Methods(Client):
    def plan(self, label="old"):
        script = self.root / (label + ".py")
        script.write_text(f"open('calls','a').write('{label} '+__import__('sys').argv[1]+'\\n')")
        return dict(
            cwd=str(self.root),
            argv=[sys.executable, str(script), "ordinary"],
            sources=[],
            checks={"exit_code": 0},
        )

    def test_pinned_method_and_portable_import(self):
        plan = self.plan()
        original = dict(cases=[dict(name="one", plan=plan)])
        receipt = self.run_op("save_method", request="one", method=original, title="my method")
        key = receipt["id"]
        ref = dict(method_id=key, method_version=receipt["version"])
        self.assertEqual(self.run_op("status")["methods"][0]["id"], key)
        preview = self.run_op("schedule", **ref)
        update = dict(
            id=key,
            expected_version=receipt["version"],
            method=dict(cases=[dict(name="two", plan=self.plan("new"))]),
        )
        self.run_op("save_method", request="two", **update)
        self.run_op("save_method", request="stale", reject=True, **update)
        self.run_op("experiment", request="mismatch", reject=True, method=update["method"], **ref)
        calls = self.root / "calls"
        self.assertFalse(calls.exists())
        experiment = self.run_op("experiment", request="actual", preview=preview, **ref)
        result = self.wait(experiment["id"])
        self.assertEqual(result["status"], "complete")
        self.assertEqual(result["versions"][key], receipt["version"])
        self.assertEqual(calls.read_text(), "old ordinary\n")
        self.project = self.root / "other"
        self.run_op("init")
        imported = self.run_op("save_method", request="import", definition=receipt["definition"])
        self.assertNotEqual(key, imported["id"])
        self.assertEqual(imported["definition"], receipt["definition"])
        self.assertEqual(calls.read_text(), "old ordinary\n")
        self.run_op(
            "save_method",
            request="wrong",
            definition=dict(receipt["definition"], format="foreign"),
            reject=True,
        )

    def test_private_inputs_require_fresh_binding(self):
        plan = self.plan()
        plan["argv"][2] = "secret"
        plan["redact_args"] = [2]
        method = dict(cases=[dict(name="one", plan=plan)])
        receipt = self.run_op("save_method", request="save", method=method)
        self.assertNotIn("secret", json.dumps(receipt))
        ref = dict(method_id=receipt["id"], method_version=receipt["version"])
        self.run_op("schedule", reject=True, **ref)
        self.run_op("experiment", request="no", reject=True, **ref)
        self.assertFalse((self.root / "calls").exists())
        preview = self.run_op("schedule", method=method, **ref)
        self.assertNotIn("secret", json.dumps(preview))
        plan["argv"][2] = "replacement"
        self.run_op(
            "experiment", request="changed", preview=preview, method=method, reject=True, **ref
        )
        self.assertFalse((self.root / "calls").exists())

    def test_partial_private_bindings_cannot_release_a_saved_method(self):
        plan = self.plan()
        plan["argv"].extend(["--token=private", "--password", "also-private"])
        plan["redact_args"] = [2]
        method = dict(cases=[dict(name="one", plan=plan)])
        saved = self.run_op("save_method", request="save", method=method)
        imported = self.run_op("save_method", request="import", definition=saved["definition"])
        for pinned in (saved, imported):
            ref = dict(method_id=pinned["id"], method_version=pinned["version"])
            args = plan["argv"]
            for index in [2, 3, 5]:
                value, args[index] = args[index], "[redacted]"
                self.run_op("schedule", method=method, reject=True, **ref)
                args[index] = value
            self.run_op("schedule", method=method, **ref)
        self.assertFalse((self.root / "calls").exists())


if __name__ == "__main__":
    unittest.main()

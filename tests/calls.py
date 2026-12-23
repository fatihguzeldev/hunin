"""Live runtime attribution, independent output and historical stream checks."""

import json
import os
import shutil
import sys
import unittest

from workspace import Client


class Calls(Client):
    def trace(self, program, source, expected="complete", **opts):
        ext = source.split(".")[0]
        script = self.root / ("trace." + ext)
        script.write_text(program)
        runtime = opts.pop(
            "runtime", {"python": sys.executable, "ruby": "ruby", "php": "php"}[ext]
        )
        plan = dict(
            mode="prepared",
            argv=[runtime, str(script)],
            sources=[source],
            function="work",
            cwd=str(self.root),
            checks=dict(stdout="1777\n"),
            **opts,
        )
        preview = self.run_op("preview", plan=plan)
        self.assertTrue(preview["admissible"], preview)
        rid = self.run_op(
            "record",
            plan=plan,
            preview=preview,
            request="start-" + runtime.replace("/", "-").replace("\\", "-")[-30:],
        )["id"]
        item = self.run_op("wait", id=rid, timeout_ms=20000)
        self.assertEqual(item["status"], expected, str(item.get("summary"))[:1500])
        self.assertTrue(item["summary"]["checks"][0]["passed"])
        stream = next(a for a in item["originals"] if a["format"] == "jsonl")
        out = self.root / (rid + ".jsonl")
        self.run_op(
            "export",
            request="export-" + rid,
            id=rid,
            artifact=stream["id"],
            path=str(out),
        )
        raw = [json.loads(line) for line in out.read_text().splitlines()]
        rows = self.run_op("query", id=rid, source=source, limit=1000)["rows"]
        self.assertEqual(len(rows), len(raw))
        for row, record in zip(rows, raw):
            for k, v in record.items():
                self.assertEqual(row[k], v)
        self.assertEqual([r["sequence"] for r in rows[1:]], list(range(1, len(rows))))
        self.assertEqual(rows[0]["kind"], "total")
        return rows

    def python_runtime(self, exe):
        rows = self.trace(
            """import threading
def work():
    return sum(range(60))+7
def left(): assert work()==1777
def right(): assert work()==1777
left()
t=threading.Thread(target=right)
t.start()
t.join()
print(1777)
""",
            "python.calls",
            runtime=exe,
        )
        self.assertEqual(rows[0]["value"], 2)
        calls = [r for r in rows if r["name"] == "call"]
        self.assertEqual([r["caller"]["name"] for r in calls], ["left", "right"])
        self.assertNotEqual(calls[0]["worker"], calls[1]["worker"])
        self.assertLessEqual(calls[0]["source_ns"], calls[1]["source_ns"])
        self.assertEqual(
            rows[0]["interpreter"], "pypy" if exe == "pypy3" else "cpython"
        )
        self.assertEqual(
            any(r["name"] == "c_call" and r["function"] == "sum" for r in rows),
            rows[0]["builtin_sum_c_call"],
        )

    def test_cpython(self):
        self.python_runtime(sys.executable)

    @unittest.skipUnless(shutil.which("pypy3"), "PyPy required")
    def test_pypy(self):
        self.python_runtime("pypy3")

    @unittest.skipUnless(shutil.which("ruby"), "CRuby required")
    def test_ruby(self):
        rows = self.trace(
            """def work
  begin
    raise "test"
  rescue
    [1777].first
  end
end
raise unless Fiber.new { work }.resume == 1777
puts Thread.new { work }.value
""",
            "ruby.calls",
        )
        self.assertEqual(rows[0]["value"], 2)
        self.assertEqual(
            len({r["worker"] for r in rows if r["name"] == "call" and r["selected"]}), 2
        )
        self.assertTrue(
            {
                "thread_begin",
                "thread_end",
                "c_call",
                "c_return",
                "raise",
                "fiber_switch",
                "return",
            }
            <= {r["name"] for r in rows}
        )
        self.assertEqual(
            sum(
                r["name"] == "raise" and r["exception"] == "RuntimeError" for r in rows
            ),
            2,
        )

    @unittest.skipUnless(os.getenv("HUNIN_XDEBUG"), "Xdebug required")
    def test_monitor_disabled_is_not_zero(self):
        rows = self.trace(
            """<?php
function work() {}
xdebug_stop_function_monitor();
work();
echo "1777\\n";
""",
            "php.calls",
            "partial",
            xdebug=os.environ["HUNIN_XDEBUG"],
        )
        self.assertFalse(rows[0]["complete"] or rows[0]["monitor_active_at_close"])

    @unittest.skipUnless(os.getenv("HUNIN_XDEBUG"), "Xdebug required")
    def test_monitor_zero_and_units(self):
        rows = self.trace(
            """<?php echo "1777\\n";""", "php.calls", xdebug=os.environ["HUNIN_XDEBUG"]
        )
        self.assertTrue(rows[0]["complete"])
        self.assertEqual(rows[0]["value"], 0)
        self.assertEqual(rows[0]["units"]["elapsed_ns"], "ns")
        self.assertEqual(rows[0]["units"]["allocator_after"], "bytes")


if __name__ == "__main__":
    unittest.main()

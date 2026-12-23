"""Live runtime attribution, independent output and historical stream checks."""

import json
import os
import shutil
import subprocess
import sys
import unittest
from unittest.mock import patch

from workspace import Client


class Calls(Client):
    def trace(self, program, source, expected="complete", **opts):
        ext = source.split(".")[0]
        script = self.root / ("trace." + ext)
        script.write_text(program)
        runtime = opts.pop(
            "runtime", {"python": sys.executable, "ruby": "ruby", "php": "php"}[ext]
        )
        stdout = opts.pop("stdout", "1777" + (os.linesep if ext == "python" else "\n"))
        plan = dict(
            mode="prepared",
            argv=[runtime, str(script)],
            sources=[source],
            function="work",
            cwd=str(self.root),
            checks=dict(stdout=stdout),
            **opts,
        )
        preview = self.run_op("preview", plan=plan)
        self.assertTrue(preview["admissible"], preview)
        self.started = getattr(self, "started", 0) + 1
        rid = self.run_op(
            "record",
            plan=plan,
            preview=preview,
            request=f"start-{self.started}",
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

    def test_fixed_totals_variable_order_and_native_calls(self):
        runtimes = [sys.executable]
        if shutil.which("pypy3"):
            runtimes.append("pypy3")
        program = """import json,math,os,threading
log=[]
def work():
    try:
        math.sqrt(-1)
    except ValueError:
        return int(math.sqrt(100))+1767
def left():
    log.append(("left",threading.get_native_id(),threading.get_ident()))
    assert work()==1777
def right():
    log.append(("right",threading.get_native_id(),threading.get_ident()))
    assert work()==1777
first,second=(right,left) if os.getenv("REVERSE_WORK") else (left,right)
first()
worker=threading.Thread(target=second)
worker.start()
worker.join()
with open("observed","w") as out:
    json.dump(log,out)
print(1777)
"""
        for runtime in runtimes:
            baseline = None
            for order in [("left", "right"), ("right", "left")]:
                env = {"REVERSE_WORK": "yes" if order[0] == "right" else ""}
                with self.subTest(runtime=runtime, order=order):
                    rows = self.trace(program, "python.calls", runtime=runtime, env=env)
                    self.assertEqual(rows[0]["value"], 2)
                    log = json.loads((self.root / "observed").read_text())
                    calls = [r for r in rows if r["name"] == "call"]
                    self.assertEqual([r["caller"]["name"] for r in calls], list(order))
                    self.assertEqual(len({r["frame_code_instance"] for r in calls}), 1)
                    self.assertEqual(len({r["worker"] for r in calls}), 2)
                    for (name, tid, ident), entry in zip(log, calls):
                        self.assertEqual(entry["native_tid"], tid)
                        self.assertEqual(entry["ident"], str(ident))
                        self.assertEqual(entry["domain"], "python_frame")
                        self.assertEqual(entry["caller"]["name"], name)
                        transitions = [
                            r
                            for r in rows
                            if r.get("native_tid") == tid
                            and r.get("function") == "sqrt"
                        ]
                        self.assertEqual(
                            [r["name"] for r in transitions],
                            ["c_call", "c_exception", "c_call", "c_return"],
                        )
                        for r in transitions:
                            self.assertEqual(r["native_module"], "math")
                            self.assertEqual(r["domain"], "native_call")
                            self.assertEqual(
                                r["caller"]["code_instance"],
                                entry["frame_code_instance"],
                            )
                            self.assertNotIn("generation", r)
                    if runtime == sys.executable and hasattr(sys, "_jit"):
                        self.assertEqual(
                            rows[0]["jit_settings"]["available"],
                            sys._jit.is_available(),
                        )
                    total = self.aggregate_comparison(runtime, env, order)
                    if baseline is not None:
                        self.assertEqual(baseline, total)
                    baseline = total

    def aggregate_comparison(self, runtime, env, order):
        plan = {
            "mode": "prepared",
            "argv": [runtime, "trace.python"],
            "cwd": str(self.root),
            "sources": ["python.cprofile"],
            "env": env,
            "checks": {"exit_code": 0, "stdout": "1777" + os.linesep},
        }
        rid = self.run_op("record", plan=plan, request=f"aggregate-{self.started}")[
            "id"
        ]
        item = self.wait(rid)
        self.assertEqual(item["status"], "complete", item["summary"]["sources"])
        rows = self.run_op(
            "query", id=rid, source="python.cprofile", query={"where": {"name": "work"}}
        )["rows"]
        totals = [r for r in rows if r["kind"] == "cprofile.function"]
        self.assertEqual(len(totals), 1, rows)
        calls = totals[0]["value"]
        # Some builds include only the profiler's current thread.
        self.assertIn(calls, (1, 2))
        self.assertEqual(
            calls, sum(r["value"] for r in rows if r["kind"] == "cprofile.caller")
        )
        self.assertFalse(
            any(
                {"worker", "sequence", "time_ns", "source_ns"}.intersection(r)
                for r in rows
            )
        )

        callers = {r["caller"]["name"] for r in rows if r["kind"] == "cprofile.caller"}
        self.assertEqual(callers, set(order[:calls]))
        if order[0] == "left":
            for query in ({"where": {"worker": 1}}, {"interval": [0, 1]}):
                self.run_op(
                    "query", id=rid, source="python.cprofile", query=query, reject=True
                )
        return calls

    def test_wall_paths_and_weights_match_original_worker_intervals(self):
        script = self.root / "overlap.py"
        script.write_text("""import json, sys, threading, time
n = int(sys.argv[1])
barrier = threading.Barrier(n)
observed = []
def blocked():
    start = time.monotonic_ns()
    time.sleep(.32)
    observed.append((threading.get_native_id(), start, time.monotonic_ns()))
def worker(index):
    barrier.wait()
    time.sleep(index * .09)
    blocked()
threads = [threading.Thread(target=worker, args=(i,)) for i in range(n)]
for t in threads: t.start()
for t in threads: t.join()
with open("intervals", "w") as f: json.dump(observed, f)
""")
        for workers in (1, 2):
            with self.subTest(workers=workers):
                plan = dict(
                    cwd=str(self.root),
                    argv=[sys.executable, str(script), str(workers)],
                    mode="prepared",
                    sources=["python.wall"],
                    interval_ms=15,
                )
                rid = self.run_op("record", request=f"n{workers}", plan=plan)["id"]
                item = self.wait(rid)
                self.assertEqual(item["status"], "complete", item["summary"]["sources"])
                log = json.loads((self.root / "intervals").read_text())
                expected = {tid for tid, _, _ in log}
                self.assertEqual(len(expected), workers)
                begin = max(start for _, start, _ in log)
                end = min(stop for _, _, stop in log)
                self.assertLess(begin, end)
                original = self.root / f"{workers}.jsonl"
                self.run_op(
                    "export",
                    id=rid,
                    request=f"raw{workers}",
                    artifact=item["originals"][0]["id"],
                    path=str(original),
                )
                raw = [json.loads(line) for line in original.read_text().splitlines()]

                def query(**selection):
                    return self.run_op(
                        "query",
                        id=rid,
                        source="python.wall",
                        limit=1000,
                        query=selection,
                    )

                retained = query()["rows"]
                self.assertEqual(len(raw), len(retained))
                for sample, row in zip(raw, retained):
                    self.assertEqual(sample, {k: row[k] for k in sample})
                    self.assertEqual(
                        sample["source_ns"], row["clock_origin_ns"] + row["time_ns"]
                    )
                blocked = [
                    r
                    for r in retained
                    if r.get("stack") and r["stack"][-1]["name"] == "blocked"
                ]
                self.assertEqual({r["native_tid"] for r in blocked}, expected)
                self.assertEqual(len({r["worker"] for r in blocked}), workers)
                for worker in {r["worker"] for r in blocked}:
                    rows = [r for r in blocked if r["worker"] == worker]
                    actual = query(leaf="blocked", where={"worker": worker})
                    self.assertEqual(actual["rows"], rows)
                    self.assertEqual(len({r["native_tid"] for r in rows}), 1)
                origin = retained[0]["clock_origin_ns"]
                overlap = query(leaf="blocked", interval=[begin - origin, end - origin])
                self.assertEqual({r["native_tid"] for r in overlap["rows"]}, expected)
                self.assertEqual(
                    overlap["rows"],
                    [
                        r
                        for r in blocked
                        if begin <= r["source_ns"] - r["alignment_uncertainty_ns"]
                        and r["source_ns"] + r["alignment_uncertainty_ns"] < end
                    ],
                )
                path = [f["name"] for f in blocked[0]["stack"]]
                self.assertEqual(query(path=path)["rows"], blocked)
                count = query(leaf="blocked", op="count")["rows"][0]
                self.assertEqual(count["value"], len(blocked))
                for op in ("ranking", "paths"):
                    answer = query(op=op, leaf="blocked")
                    self.assertEqual(answer["result"]["measure"], "wall/count")
                    self.assertEqual(answer["result"]["total"], len(blocked))
                    leaf = [
                        r for r in answer["rows"] if r["frame"]["name"] == "blocked"
                    ]
                    self.assertEqual(sum(r["self"] for r in leaf), len(blocked))
                    self.assertEqual(
                        {ref["_row"] for r in leaf for ref in r["refs"]},
                        {r["_row"] for r in blocked},
                    )

    def test_python_wall_tracks_lifetimes(self):
        script = self.root / "threads.py"
        script.write_text("""import threading,time,json
log=[]
def blocked():
    log.append(threading.get_native_id())
    time.sleep(.12)
for _ in range(2):
    t=threading.Thread(target=blocked)
    t.start()
    t.join()
with open("tids","w") as out:
    json.dump(log,out)
""")
        runtimes = [sys.executable]
        if shutil.which("pypy3"):
            runtimes.append("pypy3")
        for index, runtime in enumerate(runtimes):
            with self.subTest(runtime=runtime):
                plan = {
                    "mode": "prepared",
                    "cwd": str(self.root),
                    "argv": [runtime, str(script)],
                    "sources": ["python.wall"],
                    "interval_ms": 10,
                }
                rid = self.run_op("record", plan=plan, request=f"wall-{index}")["id"]
                item = self.wait(rid)
                tids = json.loads((self.root / "tids").read_text())
                rows = self.run_op("query", id=rid, source="python.wall", limit=1000)[
                    "rows"
                ]
                self.assertEqual(rows[-1]["name"], "wall_end")
                self.assertEqual(rows[-1]["samples"], len(rows) - 1)
                self.assertTrue(rows[-1]["complete"])
                self.assertEqual(
                    [r["sequence"] for r in rows], list(range(1, len(rows) + 1))
                )
                frames = [
                    r
                    for r in rows
                    if any(f["name"] == "blocked" for f in r.get("stack", []))
                ]
                self.assertTrue(frames, item["summary"]["sources"])
                self.assertEqual(len({r["worker"] for r in frames}), 2)
                self.assertEqual(set(tids), {r["native_tid"] for r in frames})
                for row in frames:
                    self.assertEqual(row["name"], "wall")
                    self.assertEqual(row["lifetime"], "thread object")
                    self.assertTrue(
                        all(f["domain"] == "python_frame" for f in row["stack"])
                    )
                    self.assertIn("time_ns", row)

    def test_python_wall_loses_snapshot_hook(self):
        script = self.root / "lost.py"
        script.write_text("""import sys, time
time.sleep(.12)
def replacement():
    raise RuntimeError("the sampler should never call this")
sys._current_frames = replacement
time.sleep(.12)
assert sys._current_frames is replacement
print(1777)
""")
        plan = {
            "mode": "prepared",
            "cwd": str(self.root),
            "argv": [sys.executable, str(script)],
            "sources": ["python.wall"],
            "interval_ms": 10,
            "checks": {"stdout": "1777" + os.linesep},
        }
        rid = self.run_op("record", plan=plan, request="lost")["id"]
        item = self.wait(rid)
        self.assertEqual(item["status"], "partial", item["summary"]["sources"])
        self.assertTrue(item["summary"]["checks"][0]["passed"])
        rows = self.run_op("query", id=rid, source="python.wall", limit=1000)["rows"]
        self.assertGreater(len(rows), 1)
        end = rows[-1]
        self.assertEqual(end["name"], "wall_end")
        self.assertEqual(end["error"], "thread snapshot hook changed")
        self.assertEqual(end["samples"], len(rows) - 1)
        self.assertGreater(end["dropped"], 0)
        self.assertFalse(end["complete"])

    def test_equal_recompiled_code_has_separate_sites(self):
        rows = self.trace(
            """for i in range(2):
    ns={}
    exec(compile("def work(): return 1777","same.py","exec"),ns)
    assert ns["work"]()==1777
print(1777)
""",
            "python.calls",
        )
        self.assertEqual(rows[0]["value"], 2)
        self.assertEqual(
            len({r["frame_code_instance"] for r in rows[0]["locations"]}), 2
        )

    def test_cpython(self):
        self.python_runtime(sys.executable)

    @unittest.skipUnless(shutil.which("pypy3"), "PyPy required")
    def test_pypy(self):
        self.python_runtime("pypy3")

    def test_replaced_profiles_match_direct_shutdown(self):
        program = """import atexit, sys, threading
def work(): pass
def replacement(frame, event, arg): pass
@atexit.register
def verify():
    main = sys.getprofile() is replacement
    workers = threading.getprofile() is replacement
    print(main, workers)
work()
threading.setprofile(replacement)
sys.setprofile(replacement)
work()
"""
        runtimes = [sys.executable]
        if shutil.which("pypy3"):
            runtimes.append("pypy3")
        for runtime in runtimes:
            with self.subTest(runtime=runtime):
                # PyPy may turn off the main thread profiler before atexit.
                baseline = subprocess.check_output([runtime, "-c", program]).decode()
                self.assertIn(baseline.strip(), ("True True", "False True"))
                rows = self.trace(
                    program,
                    "python.calls",
                    runtime=runtime,
                    stdout=baseline,
                    expected="partial",
                )
                self.assertFalse(rows[0]["complete"])
                self.assertFalse(rows[0]["main_hook_at_end"])
                self.assertFalse(rows[0]["worker_hook_at_end"])
                self.assertEqual(rows[0]["value"], 1)

    @unittest.skipUnless(shutil.which("pypy3"), "PyPy required")
    def test_pypy_jit_notifications_match_native_loop_log(self):
        script = self.root / "work.py"
        script.write_text(
            r"""import threading, sys, os
def worker():
    with open("worker", "w") as out:
        print(threading.get_ident(), threading.get_native_id(), file=out)
    namespace = {}
    for shift in (1, 2):
        body = "def measured(n):\n    s = 0\n    for i in range(n): s += i+" + str(shift) + "\n    return s"
        exec(compile(body, "payload.py", "exec"), namespace)
        assert namespace["measured"](100000) == 4999950000 + 100000 * shift
    body = ("def huge():\n    n=0\n    for i in range(2000):\n"
            + "        n += i\n" * 2500 + "    return n\n")
    exec(compile(body, "huge.py", "exec"), namespace)
    assert namespace["huge"]() == 4997500000
    results.append(1777)
results = []
t = threading.Thread(target=worker)
t.start()
t.join()
print(results[0], flush=True)
if len(sys.argv) > 1:
    os._exit(0)
import atexit, pypyjit
seen = []
@atexit.register
def verify():
    total = 0
    for i in range(100000):
        total += i
    with open("after", "w") as out:
        print(total, "loop" in seen, file=out)
pypyjit.set_compile_hook(lambda info: seen.append(info.type), operations=False)
sys.exit(0)
"""
        )
        plan = dict(
            mode="prepared",
            argv=["pypy3", str(script)],
            cwd=str(self.root),
            sources=["pypy.jit"],
            checks=dict(stdout="1777" + os.linesep),
            env={"PYPYLOG": "jit-log-opt-loop:loops.log"},
        )
        for alternate in (
            dict(argv=[sys.executable, str(script)]),
            dict(sources=["python.wall", "pypy.jit"]),
            dict(argv=["pypy3", "-c", "pass"]),
        ):
            self.assertFalse(
                self.run_op("preview", plan=plan | alternate)["admissible"]
            )
        inventory = self.run_op("discover", runtime="pypy", observation="jit")
        self.assertIn("pypy.jit", [s["id"] for s in inventory["sources"]])
        for mode in ["normal", "abrupt"]:
            if mode == "abrupt":
                plan["argv"].append(mode)
            preview = self.run_op("preview", plan=plan)
            self.assertTrue(preview["admissible"], preview)
            rid = self.run_op("record", plan=plan, preview=preview, request=mode)["id"]
            item = self.wait(rid)
            self.assertEqual(
                item["status"],
                "complete" if mode == "normal" else "partial",
                str(item["summary"])[:1200],
            )
            self.assertTrue(item["summary"]["checks"][0]["passed"])
            rows = self.run_op("query", id=rid, source="pypy.jit", limit=1000)["rows"]
            self.assertTrue(
                all(r["kind"] == "event" and "weight" not in r for r in rows)
            )
            self.assertEqual(
                [r["sequence"] for r in rows], list(range(1, len(rows) + 1))
            )
            compiled = [
                r
                for r in rows
                if r["name"] == "jit_compile"
                and r.get("function") == "measured"
                and r["trace_type"] == "loop"
            ]
            self.assertEqual(len({r["code_instance"] for r in compiled}), 2, compiled)
            self.assertEqual(len({r["generation"] for r in compiled}), len(compiled))
            if mode == "abrupt":
                self.assertFalse(any(r["name"] == "jit_end" for r in rows))
                self.assertIn(
                    "missing PyPy JIT", item["summary"]["sources"][0]["reason"]
                )
                continue
            end = rows[-1]
            self.assertEqual(
                (self.root / "after").read_text().strip(), "4999950000 True"
            )
            self.assertEqual(end["name"], "jit_end")
            self.assertEqual(end["coverage"], "unknown")
            self.assertEqual(end["events"], len(rows) - 1)
            self.assertEqual(end["dropped"], 0)
            self.assertEqual(
                end["counts"]["jit_compile"],
                sum(r["name"] == "jit_compile" for r in rows),
            )
            worker, tid = (self.root / "worker").read_text().split()
            aborted = [
                r
                for r in rows
                if r["name"] == "jit_abort" and r.get("function") == "huge"
            ]
            self.assertTrue(aborted)
            for r in aborted:
                self.assertEqual(r["ident"], worker)
                self.assertEqual(r["native_tid"], int(tid))
                self.assertTrue(r["reason"])
                self.assertNotIn("generation", r)
                self.assertNotIn("assembly_address", r)
            log = (self.root / "loops.log").read_text()
            for r in compiled:
                self.assertEqual(r["ident"], worker)
                self.assertEqual(r["native_tid"], int(tid))
                self.assertIsNone(r["retired_ns"])
                self.assertGreater(int(r["assembly_address"], 16), 0)
                self.assertGreater(r["assembly_bytes"], 0)
                self.assertLessEqual(end["start_source_ns"], r["source_ns"])
                self.assertLessEqual(r["source_ns"], end["end_source_ns"])
                self.assertIn(f"# Loop {r['loop_no']} (measured;payload.py:1-", log)
                self.assertIn(f"~#{r['bytecode_position']} FOR_ITER", log)
            stream = next(a for a in item["originals"] if a["format"] == "jsonl")
            original = self.root / "jit.jsonl"
            self.run_op(
                "export",
                id=rid,
                artifact=stream["id"],
                path=str(original),
                request="raw-jit",
            )
            raw = [json.loads(line) for line in original.read_text().splitlines()]
            self.assertEqual(len(raw), len(rows))
            for event, projected in zip(raw, rows):
                self.assertEqual(event, {k: projected[k] for k in event})

    @unittest.skipUnless(shutil.which("ruby"), "CRuby required")
    def test_ruby(self):
        rows = self.trace(
            """def work
  File.open("workers","a") do |out|
    out.puts [Thread.current.object_id,Fiber.current.object_id,
              (Thread.current.native_thread_id if Thread.current.respond_to?(:native_thread_id))].join(" ")
  end
  begin
    raise "test"
  rescue
    Math.sqrt(1777*1777).to_i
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
        self.assertTrue(rows[0]["events_complete"])
        events = rows[1:]
        self.assertEqual(
            [r["source_ns"] for r in events], sorted(r["source_ns"] for r in events)
        )
        observed = [
            list(map(int, line.split()))
            for line in (self.root / "workers").read_text().splitlines()
        ]
        self.assertEqual(len(observed), 2)
        for index, (worker, fiber, *tid) in enumerate(observed):
            own = [r for r in events if r["worker"] == worker]
            work = [r for r in own if r["fiber"] == fiber]
            if tid:
                self.assertTrue(all(r["native_tid"] == tid[0] for r in work))
            if os.name == "posix":
                self.assertTrue(all(r["time_ns"] <= r["received_ns"] for r in own))
            names = [
                r["name"]
                for r in work
                if r["selected"] or r["method"] == "sqrt" or r["name"] == "raise"
            ]
            self.assertEqual(names, ["call", "raise", "c_call", "c_return", "return"])
            if index == 1:
                self.assertEqual(own[0]["name"], "thread_begin")
                self.assertEqual(own[-1]["name"], "thread_end")
            else:
                self.assertIn("fiber_switch", [r["name"] for r in own])

    @unittest.skipUnless(shutil.which("ruby"), "CRuby required")
    def test_disabled_tracepoint_is_not_zero(self):
        rows = self.trace(
            """def work; 1777; end
ObjectSpace.each_object(TracePoint) { |t| t.disable if t.enabled? }
puts work
""",
            "ruby.calls",
            "partial",
        )
        self.assertEqual(rows[0]["value"], 0)
        self.assertFalse(rows[0]["trace_active_at_close"])
        self.assertFalse(rows[0]["events_complete"] or rows[0]["complete"])

    @unittest.skipUnless(shutil.which("ruby"), "CRuby required")
    def test_ruby_wall_observes_both_sleepers(self):
        script = self.root / "blocked.rb"
        script.write_text("""def blocked
  sleep 0.22
end
a = Thread.new {blocked}
b = Thread.new {blocked}
File.write("workers", [a.object_id,b.object_id].join(" "))
a.join
b.join
puts 1777
""")
        plan = {
            "mode": "prepared",
            "cwd": str(self.root),
            "argv": ["ruby", str(script)],
            "sources": ["ruby.wall"],
            "interval_ms": 12,
            "checks": {"stdout": "1777\n"},
        }
        conflict = dict(plan, sources=["ruby.calls", "ruby.wall"], function="work")
        self.assertFalse(self.run_op("preview", plan=conflict)["admissible"])
        rid = self.run_op("record", plan=plan, request="wall")["id"]
        item = self.wait(rid)
        rows = self.run_op("query", id=rid, source="ruby.wall", limit=1000)["rows"]
        self.assertTrue(rows, item["summary"]["sources"])
        self.assertEqual(rows[-1]["name"], "wall_end")
        self.assertEqual(rows[-1]["samples"], len(rows) - 1)
        self.assertTrue(rows[-1]["complete"])
        observed = set(map(int, (self.root / "workers").read_text().split()))
        blocked = [
            row
            for row in rows
            if any(f["name"] == "blocked" for f in row.get("stack", []))
        ]
        self.assertEqual({r["worker"] for r in blocked}, observed)
        self.assertTrue(
            all(
                r["kind"] == "sample" and r["name"] == "wall" and r["value"] == 1
                for r in blocked
            )
        )
        for worker in observed:
            selected = self.run_op(
                "query", id=rid, source="ruby.wall", query={"where": {"worker": worker}}
            )["rows"]
            self.assertEqual(
                [r["_row"] for r in selected],
                [r["_row"] for r in rows if r.get("worker") == worker],
            )

    @unittest.skipUnless(shutil.which("ruby"), "CRuby required")
    def test_ruby_buffer_loss_preserves_the_method_total(self):
        script = self.root / "overflow.rb"
        script.write_text("def work; end\n4200.times { work }\nputs 1777\n")
        plan = {
            "mode": "prepared",
            "cwd": str(self.root),
            "argv": ["ruby", str(script)],
            "sources": ["ruby.calls"],
            "function": "work",
            "checks": {"stdout": "1777\n"},
        }
        rid = self.run_op("record", plan=plan, request="overflow")["id"]
        item = self.run_op("wait", id=rid, timeout_ms=30000)
        self.assertEqual(item["status"], "partial", item["summary"]["sources"])
        row = self.run_op("query", id=rid, source="ruby.calls", limit=1)["rows"][0]
        self.assertTrue(row["complete"])
        self.assertFalse(row["events_complete"])
        self.assertEqual(row["value"], 4200)
        self.assertEqual(row["events"], 8192)
        self.assertGreaterEqual(row["dropped"], 208)
        self.assertEqual(
            item["summary"]["sources"][0]["reason"], "producer dropped events"
        )

    @unittest.skipUnless(os.getenv("HUNIN_XDEBUG"), "Xdebug required")
    def test_inactive_monitor_never_releases_target(self):
        script = self.root / "inactive.php"
        script.write_text("<?php file_put_contents('started', 'yes');")
        plan = {
            "mode": "prepared",
            "cwd": str(self.root),
            "argv": ["php", str(script)],
            "sources": ["php.calls"],
            "function": "work",
            "xdebug": os.environ["HUNIN_XDEBUG"],
        }
        with patch.dict(os.environ, XDEBUG_MODE="off"):
            preview = self.run_op("preview", plan=plan)
            self.assertTrue(preview["admissible"], preview)
            self.assertFalse((self.root / "started").exists())
            rid = self.run_op("record", plan=plan, preview=preview, request="off")["id"]
        item = self.run_op("wait", id=rid, timeout_ms=20000, expected_exit=1)
        self.assertEqual(item["status"], "failed")
        self.assertFalse((self.root / "started").exists())
        self.assertIn("inactive Xdebug monitor", str(item["summary"]["execution"]))
        self.assertEqual(item["summary"]["sources"][0]["observations"], 0)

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
    def test_monitor_clear_loses_coverage(self):
        rows = self.trace(
            """<?php
function work() {}
work();
xdebug_get_monitored_functions(true);
echo "1777\\n";
""",
            "php.calls",
            "partial",
            xdebug=os.environ["HUNIN_XDEBUG"],
        )
        self.assertEqual(rows[0]["value"], 0)
        self.assertTrue(rows[0]["monitor_active_at_close"])
        self.assertFalse(rows[0]["complete"])
        self.assertEqual(rows[0]["monitor_markers"], 1)

    @unittest.skipUnless(os.getenv("HUNIN_XDEBUG"), "Xdebug required")
    def test_monitor_replacement_cannot_supply_other_counts(self):
        rows = self.trace(
            """<?php
function other() {}
function work() {}
work();
xdebug_stop_function_monitor();
xdebug_start_function_monitor(['other']);
other();
other();
echo "1777\\n";
""",
            "php.calls",
            "partial",
            xdebug=os.environ["HUNIN_XDEBUG"],
        )
        self.assertFalse(rows[0]["complete"])
        self.assertEqual(rows[0]["unexpected_entries"], 2)
        self.assertEqual([r["function"] for r in rows[0]["calls"]], ["work"])

    @unittest.skipUnless(os.getenv("HUNIN_XDEBUG"), "Xdebug required")
    def test_monitor_shutdown_is_a_partial_interval(self):
        rows = self.trace(
            """<?php
function work() {}
work();
echo "1777\\n";
exit(0);
""",
            "php.calls",
            "partial",
            xdebug=os.environ["HUNIN_XDEBUG"],
        )
        self.assertEqual(rows[0]["value"], 1)
        self.assertFalse(rows[0]["script_returned"] or rows[0]["complete"])
        self.assertEqual(rows[0]["monitor_markers"], 2)

    @unittest.skipUnless(os.getenv("HUNIN_XDEBUG"), "Xdebug required")
    def test_monitor_time_and_allocator_bound_the_workload(self):
        rows = self.trace(
            """<?php
function other() {}
function work($i) { if ($i > 0) work($i-1); }
$begin = hrtime(true);
$before = memory_get_usage(false);
$payload = str_repeat('z',1048576);
other();
work(3);
usleep(30000);
$after = memory_get_usage(false);
$end = hrtime(true);
file_put_contents('bounds',json_encode([$begin,$end,$before,$after]));
echo "1777\\n";
""",
            "php.calls",
            xdebug=os.environ["HUNIN_XDEBUG"],
        )
        row = rows[0]
        self.assertEqual(row["value"], 4)
        self.assertEqual(row["monitor_markers"], 2)
        self.assertTrue(row["script_returned"] and row["complete"])
        self.assertEqual([e["function"] for e in row["calls"]], ["work"] * 4)
        self.assertEqual([e["lineno"] for e in row["calls"]], [8, 3, 3, 3])
        begin, end, before, after = json.loads((self.root / "bounds").read_text())
        self.assertLessEqual(row["start_source_ns"], begin)
        self.assertLessEqual(end, row["end_source_ns"])
        self.assertEqual(
            row["elapsed_ns"], row["end_source_ns"] - row["start_source_ns"]
        )
        self.assertGreaterEqual(end - begin, 30000000)
        self.assertEqual(row["units"]["elapsed_ns"], "ns")
        self.assertGreaterEqual(after - before, 1048576)
        self.assertLessEqual(after, row["allocator_process_peak"])
        for field, expected in (
            ("allocator_before", before),
            ("allocator_after", after),
        ):
            self.assertEqual(row["units"][field], "bytes")
            self.assertLess(abs(row[field] - expected), 256 * 1024)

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

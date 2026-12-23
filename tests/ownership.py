"""Passive reads, interrupted observers and profiles arriving after closure."""

import base64
from contextlib import ExitStack, closing
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import sqlite3
import subprocess
import sys
import time
import unittest
from unittest.mock import patch

from workspace import BIN, Client


class Ownership(Client):
    def test_process_membership_and_detach(self):
        service = """
import subprocess, sys
children = []
try:
    for command in sys.stdin:
        if command.strip() == 'spawn':
            c = subprocess.Popen(
                [sys.executable, '-c', 'import time; time.sleep(30)'],
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
            )
            children.append(c)
            print(c.pid, flush=True)
        elif command.strip() == 'retire':
            c = children.pop()
            c.terminate()
            c.wait(timeout=3)
            print(c.pid, flush=True)
        else:
            print([c.pid for c in children if c.poll() is None], flush=True)
finally:
    for c in children:
        c.terminate()
        c.wait(timeout=3)
"""

        def sleeper():
            p = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
            self.addCleanup(p.wait, timeout=3)
            self.addCleanup(p.terminate)
            return p

        peer, unrelated = sleeper(), sleeper()
        with subprocess.Popen(
            [sys.executable, "-c", service],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        ) as root:

            def command(name):
                print(name, file=root.stdin, flush=True)
                return json.loads(root.stdout.readline())

            initial = command("spawn")
            plan = dict(
                pid=root.pid,
                peers=[peer.pid],
                descendants=True,
                interval_ms=35,
                sources=["process"],
                duration_ms=10000,
            )
            for extra in (
                dict(sources=["threads"]),
                dict(peers=[root.pid]),
                dict(peers=[peer.pid, peer.pid]),
            ):
                self.run_op("preview", plan=plan | extra, reject=True)
            review = self.run_op("preview", plan=plan)
            scope = review["sources"][0]["membership"]
            self.assertTrue(scope["follow_descendants"])
            rid = self.run_op("record", request="attach", preview=review, plan=plan)["id"]

            def rows():
                return self.run_op("query", id=rid, source="process", limit=1000)["rows"]

            def observed(pid, name="cpu_time"):
                self.until(
                    rid, lambda _: any(r["name"] == name and r["pid"] == pid for r in rows())
                )

            observed(initial)
            late = command("spawn")
            observed(late)
            self.assertEqual(command("retire"), late)
            observed(late, "process_lost")
            self.run_op("control", id=rid, request="detach", action="stop")
            item = self.wait(rid)
            self.assertEqual(item["status"], "stopped")
            self.assertIsNone(root.poll())
            self.assertIsNone(peer.poll())
            self.assertIsNone(unrelated.poll())
            self.assertEqual(command("alive"), [initial])
            root.stdin.close()
            self.assertEqual(root.wait(timeout=4), 0)

        members = item["summary"]["execution"]["process_membership"]
        self.assertEqual(members["lost_members"], 1)
        self.assertEqual(members["descendants_at_last_poll"], 1)
        roles = {root.pid: "root", peer.pid: "peer", initial: "descendant", late: "descendant"}
        records = rows()
        self.assertEqual({r["pid"] for r in records}, set(roles))
        targets = {r["pid"]: r["target"] for r in records}
        self.assertEqual(scope["peers"], [targets[peer.pid]])
        self.assertEqual(members["last_observed_descendants"], [targets[initial]])
        for row in records:
            self.assertEqual(row["process_role"], roles[row["pid"]])
            if row["process_role"] == "descendant":
                self.assertEqual(row["parent_at_discovery"], targets[root.pid])
                self.assertLessEqual(row["discovered_ns"], row["time_ns"])

    @unittest.skipUnless(sys.platform.startswith("linux") and shutil.which("cc"), "Linux pthreads")
    def test_group_memory_and_cpu_survive_initial_thread_exit(self):
        source = self.root / "group.c"
        source.write_text("""
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <unistd.h>
static void *work(void *unused) {
    usleep(120000);
    volatile char *mem=malloc(8*1024*1024);
    for (int i=0;i<8*1024*1024;i+=4096) mem[i]=1;
    printf("%ld\\n",syscall(SYS_gettid));
    fflush(stdout);
    for(int i=0;i<200 && access("finish",F_OK);i++){
        // Cross multiple procfs CPU ticks during the 200 ms observation.
        for (int j=0;j<2500000;j++) mem[j%4096]=1;
        usleep(10000);
    }
    free((void *)mem);
    return NULL;
}
int main(void) {
    pthread_t t;
    if (pthread_create(&t,NULL,work,NULL)) return 1;
    usleep(50000);
    pthread_exit(NULL);
}
""")
        subprocess.run(["cc", "-pthread", str(source), "-o", str(self.root / "group")], check=True)
        with subprocess.Popen(
            [str(self.root / "group")], cwd=self.root, stdout=subprocess.PIPE
        ) as child:
            try:
                tid = int(child.stdout.readline())
                proc = Path("/proc") / str(child.pid)
                state = (proc / "stat").read_text().rsplit(")", 1)[1].split()
                self.assertEqual(state[0], "Z")
                self.assertEqual(int(state[21]), 0)
                thread = proc / "task" / str(tid) / "stat"
                resident = int(thread.read_text().rsplit(")", 1)[1].split()[21])
                self.assertGreater(resident * os.sysconf("SC_PAGE_SIZE"), 7 * 1024 * 1024)
                plan = dict(pid=child.pid, interval_ms=20, duration_ms=200)
                review = self.run_op("preview", plan=plan)
                rid = self.run_op("record", request="live-group", plan=plan, preview=review)["id"]
                result = self.wait(rid)
                self.assertIsNone(child.poll())
                rows = self.run_op("query", id=rid, source="process")["rows"]
                self.assertEqual(result["summary"]["execution"]["stop_reason"], "duration")
                self.assertEqual({r["pid"] for r in rows}, {child.pid})
                cpu = [r for r in rows if r["name"] == "cpu_time"]
                self.assertGreater(len(cpu), 2)
                self.assertGreater(cpu[-1]["value"], cpu[0]["value"])
                for row in rows:
                    if row["name"] == "resident_memory":
                        self.assertEqual(row["address_space_tid"], tid)
                        self.assertGreater(row["value"], 7 * 1024 * 1024)
            finally:
                (self.root / "finish").touch()
                child.wait(timeout=4)
        self.assertEqual(child.returncode, 0)
        self.run_op("record", request="after-exit", plan=plan, preview=review, reject=True)

    def setUp(self):
        super().setUp()
        private = patch.dict(os.environ, {key: str(self.root) for key in ("TMPDIR", "TMP", "TEMP")})
        private.start()
        self.addCleanup(private.stop)

    def until(self, subject, ready):
        end = time.monotonic() + 5
        while time.monotonic() < end:
            item = self.run_op("get", id=subject)
            if ready(item):
                return item
            time.sleep(0.02)
        self.fail(str(item)[:1500])

    def test_wait_uses_the_requested_budget_during_database_contention(self):
        item = self.run_op("contribute", request="r", source="local", rows=[{"value": 8}])
        with sqlite3.connect(self.project / "project.sqlite") as writer:
            writer.execute("BEGIN EXCLUSIVE")
            start = time.monotonic()
            self.assertIn("locked", self.run_op("wait", id=item["id"], timeout_ms=150, reject=True))
            self.assertLess(time.monotonic() - start, 3)
            with subprocess.Popen(
                [str(BIN), "--project", str(self.project), "--json", "wait", "-"],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True
            ) as child:
                child.stdin.write(json.dumps(dict(id=item["id"], timeout_ms=10000)))
                child.stdin.close()
                # Hold the exclusive lock beyond the normal five second budget.
                time.sleep(5.3)
                writer.rollback()
                self.assertEqual(child.wait(timeout=6), 0, child.stderr.read())
                self.assertEqual(json.load(child.stdout)["id"], item["id"])
        self.assertEqual(self.run_op("status")["revision"],item["revision"])

    def test_direct_read_and_search_respect_field_grants_and_revisions(self):
        rid = self.run_op(
            "contribute", request="open", source="scope", rows=[], close=False
        )["id"]
        old = self.run_op("status")["revision"]
        self.run_op(
            "contribute",
            id=rid,
            source="scope",
            request="publish",
            rows=[dict(name="allowed-key", secret="hidden-key")],
        )
        row = self.run_op("query", id=rid)["rows"][0]["_row"]
        args = dict(id=rid, row=row, pointer="/name")
        self.run_op("read", revision=old, reject=True, **args)
        self.assertEqual(self.run_op("status", revision=old, search="allowed-key")["total"], 0)
        policy = self.root / "policy.json"
        policy.write_text(
            json.dumps(dict(project=self.identity, items={rid: {"sources": {"scope": ["name"]}}}))
        )
        with patch.dict(os.environ, {"HUNIN_SCOPE_FILE": str(policy)}):
            result = self.run_op("read", **args)
            self.assertEqual(json.loads(base64.b64decode(result["base64"])), "allowed-key")
            self.assertEqual(self.run_op("status", search="allowed-key")["total"], 1)
            self.assertEqual(self.run_op("status", search="hidden-key")["total"], 0)
            self.run_op("read", id=rid, row=row, pointer="/secret", reject=True)
            policy.write_text(json.dumps(dict(project=self.identity, items={})))
            self.run_op("read", reject=True, **args)
            self.assertEqual(self.run_op("status", search="allowed-key")["total"], 0)

    def test_search_cites_projected_fields_and_pins_membership(self):
        ids = []
        for i in range(2):
            ids.append(self.run_op(
                "contribute", request=f"receipt-{i}", source="worker", generation=f"v{i}",
                rows=[{"frames": [{"module/name~id": "Café.cpp", "line": i}], "secret": "hidden"}],
            )["id"])
        query = dict(search="CAFÉ", limit=1)
        page = self.run_op("status", **query)
        self.assertEqual(page["total"], 2)
        self.assertEqual(page["scope"], "project")
        first = page["recordings"][0]
        match = first["match"]
        self.assertEqual(match["pointer"], "/frames/0/module~1name~0id")
        self.assertEqual(match["_generation"], "v1")
        data = self.run_op(
            "read", id=first["id"], row=match["row"], pointer=match["pointer"], revision=page["revision"]
        )
        self.assertEqual(json.loads(base64.b64decode(data["base64"])), "Café.cpp")
        self.run_op("contribute", request="new", source="worker", rows=[{"name":"Café.cpp"}])
        next_page = self.run_op("status", **query, cursor=page["cursor"])
        self.assertEqual(next_page["revision"], page["revision"])
        self.assertEqual(next_page["recordings"][0]["id"], ids[0])
        self.assertIsNone(next_page["cursor"])
        self.run_op("status", search="other", cursor=page["cursor"], reject=True)
        self.assertEqual(self.run_op("status", **query)["total"], 3)
        policy = self.root / "policy.json"
        grants = {rid: {"sources": {"worker": ["frames"]}} for rid in ids}
        policy.write_text(json.dumps(dict(project=self.identity, items=grants)))
        with patch.dict(os.environ, HUNIN_SCOPE_FILE=str(policy)):
            self.run_op("status", **query, cursor=page["cursor"], reject=True)
            restricted = self.run_op("status", **query)
            self.assertEqual(restricted["scope"], "visible evidence only")
            self.assertNotIn("_generation", restricted["recordings"][0]["match"])
            self.assertEqual(self.run_op("status", search="hidden")["total"], 0)
            policy.write_text(json.dumps(dict(project=self.identity, items={ids[0]: True})))
            self.run_op("status", **query, cursor=restricted["cursor"], reject=True)

    def test_exit_profile_requires_explicit_late_import(self):
        # Exercise the file protocol with an intentionally undecodable profile.
        code = """import os,time
from pathlib import Path
Path(os.environ["HUNIN_READY"]).write_text("fixture")
end = time.monotonic() + 5
while not Path(os.environ["HUNIN_GO"]).exists():
    if time.monotonic()>end: raise TimeoutError()
    time.sleep(.01)
Path("started").touch()
while not Path("finish").exists():
    if time.monotonic()>end: raise TimeoutError()
    time.sleep(.01)
Path(os.environ["HUNIN_PPROF"]).write_bytes(b"late output")
"""
        plan = dict(
            mode="prepared",
            argv=[sys.executable, "-c", code],
            cwd=str(self.root),
            sources=["go.cpu"],
        )
        rid = self.run_op("record", request="file", plan=plan)["id"]
        try:
            self.until(rid, lambda _: (self.root / "started").exists())
            self.run_op("control", id=rid, request="stop", action="stop")
            first = self.wait(rid)
            self.assertEqual(first["cleanup"]["status"], "pending")
            self.assertEqual(first["summary"]["sources"][0]["status"], "partial")
            if sys.platform == "linux":
                import fcntl

                # Reopen just like a separate recovering process. Some
                # mounts use a different lock domain for the creator's fd.
                with (self.project / f"{rid}.lock").open("r+b") as lock:
                    meta = os.fstat(lock.fileno())
                    self.assertEqual(first["worker"]["lock"], [meta.st_dev, meta.st_ino])
                    with self.assertRaises(BlockingIOError):
                        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.run_op("remove_preview", reject=True, id=rid)
            self.run_op("recover", reject=True, request="early", id=rid)
        finally:
            (self.root / "finish").touch()
        item = self.until(rid, lambda i: i["cleanup"]["status"] != "pending")
        self.assertEqual(item["cleanup"]["status"], "retained")
        space = self.run_op("space")["cleanup"]
        self.assertEqual(space["retained"], 1)
        self.assertEqual(space["last_reported_late_file_bytes"], len(b"late output"))
        self.assertEqual(first["summary"], item["summary"])
        self.assertEqual(item["originals"], [])
        held = self.run_op("get", id=rid, revision=first["version"])
        self.assertEqual(held["cleanup"]["status"], "pending")
        folder = Path(item["cleanup"]["directory"])
        self.assertEqual(folder.resolve().parent, self.root.resolve())
        (late,) = item["cleanup"]["late_files"]
        native = folder / late["file"]
        self.assertEqual(native.read_bytes(), b"late output")
        sha = hashlib.sha256(native.read_bytes()).hexdigest()
        self.assertEqual(late["sha256"], sha)
        args = dict(path=str(native), late_for=rid, format="pprof", request="late")
        self.run_op("import", reject=True, **args)
        self.run_op("import", reject=True, sha256="0" * 64, **args)
        self.run_op("import", reject=True, sha256=sha, **dict(args, format="json"))
        saved = self.run_op("import", sha256=sha, **args)
        self.assertEqual(saved["status"], "partial")
        self.assertEqual(self.run_op("get", id=saved["id"])["links"], [rid])
        self.assertEqual(self.run_op("get", id=rid)["version"], item["version"])
        copy = self.root / "copy.bin"
        self.run_op(
            "export",
            id=saved["id"],
            request="copy",
            path=str(copy),
            artifact=saved["original"]["id"],
        )
        self.assertEqual(copy.read_bytes(), native.read_bytes())
        bundle = self.root / "bundle.json"
        self.run_op("export", id=saved["id"], request="pack", path=str(bundle))
        data = json.loads(bundle.read_bytes())
        data["originals"][0]["metadata"]["sha256"] = "0" * 64
        bundle.write_text(json.dumps(data))
        self.run_op("restore", request="restore", path=str(bundle), reject=True)

    @unittest.skipUnless(
        os.name == "posix" and shutil.which("ps"), "requires process status and signals"
    )
    def test_recovery_is_local_to_the_lost_observer(self):
        target = subprocess.Popen(
            [sys.executable, "-c", "import time; print('ready', flush=True); time.sleep(15)"],
            stdout=subprocess.PIPE,
        )
        self.addCleanup(target.wait, timeout=3)
        self.addCleanup(target.terminate)
        with target.stdout:
            self.assertEqual(target.stdout.readline(), b"ready\n")
        plan = dict(
            mode="attach", pid=target.pid, sources=["process"], interval_ms=25, duration_ms=8000
        )
        args = dict(request="one", plan=plan)
        first = self.run_op("record", **args)
        rid = first["id"]
        other = self.run_op("record", request="two", plan=plan)["id"]
        for subject in (rid, other):
            self.until(
                subject,
                lambda i: (
                    i.get("work", {}).get("state") == "observing"
                    and self.run_op("query", id=subject, limit=1)["rows"]
                ),
            )
        item = self.run_op("get", id=rid)
        lock = self.project / (rid + ".lock")
        backup = lock.with_suffix(".held")
        lock.rename(backup)
        try:
            lock.touch()
            self.assertIn(
                "lock replaced", self.run_op("recover", id=rid, request="race", reject=True)
            )
        finally:
            backup.replace(lock)
        worker = item["worker"]["pid"]
        command = subprocess.check_output(
            ["ps", "-ww", "-p", str(worker), "-o", "command="], text=True
        ).strip()
        self.assertTrue(command.endswith(" __worker"), command)
        self.assertTrue(Path(command.removesuffix(" __worker")).samefile(BIN))
        # Even a suspended reader blocks the control commit in rollback journal mode.
        # Exclude readers and writers until the OS confirms the stop took effect.
        with ExitStack() as interrupted:
            with closing(sqlite3.connect(self.project / "project.sqlite")) as db:
                db.execute("BEGIN EXCLUSIVE")
                os.kill(worker, signal.SIGSTOP)
                interrupted.callback(os.kill, worker, signal.SIGKILL)
                deadline = time.monotonic() + 2
                while time.monotonic() < deadline:
                    state = subprocess.check_output(
                        ["ps", "-p", str(worker), "-o", "state="], timeout=1
                    )
                    if state.strip().startswith(b"T"):
                        break
                    time.sleep(0.01)
                else:
                    self.fail("observer did not stop before releasing the project lock")
            control = self.run_op("control", request="stop", action="stop", id=rid)["id"]
        self.assertEqual(self.run_op("get", id=rid)["status"], "active")
        self.assertEqual(self.run_op("get", id=control)["status"], "pending")
        self.assertEqual(first, self.run_op("record", **args))
        rows = self.run_op("query", id=rid, limit=1000)["rows"]
        self.assertTrue(rows)
        recovered = self.run_op("recover", id=rid, request="settle", expected_exit=3)
        self.assertEqual(recovered["status"], "uncertain")
        item = self.run_op("get", id=rid, expected_exit=3)
        (source,) = item["summary"]["sources"]
        self.assertEqual(source["confirmed"]["rows"], len(rows))
        self.assertEqual(source["status"], "interrupted")
        self.assertEqual(self.run_op("get", id=control, expected_exit=3)["status"], "unconfirmed")
        self.assertEqual(self.run_op("get", id=other)["status"], "active")
        self.assertEqual(first, self.run_op("record", **args))
        self.run_op("control", request="detach", action="stop", id=other)
        self.assertEqual(self.wait(other)["status"], "stopped")
        self.assertIsNone(target.poll())

        # Delivery to a second store cannot upgrade the interrupted source,
        # acquire its target or grant cleanup authority over the first store.
        portable = self.root / "interrupted.hunin"
        self.run_op("export", request="carry", id=rid, path=str(portable))
        self.project = self.root / "destination"
        self.run_op("init")
        for n in range(2):
            restored = self.run_op("restore", request=f"copy{n}", path=str(portable))
            portable.unlink()
            self.assertEqual(restored["status"], "complete")
            self.assertEqual(restored["historical_status"], "uncertain")
            copied = restored["id"]
            local = self.run_op("get", id=copied)
            self.assertEqual(local["status"], "partial")
            self.assertEqual(local["summary"]["delivery"], "complete")
            self.assertEqual(local["summary"]["coverage"], "unknown")
            history = local["summary"]["historical"]
            self.assertEqual(history["status"], "uncertain")
            self.assertEqual(history["recording"], rid)
            self.assertEqual(history["cleanup"], "unconfirmed")
            self.assertEqual(history["sources"][0]["status"], "interrupted")
            self.assertEqual(history["sources"][0]["confirmed"], source["confirmed"])
            self.assertNotIn("worker", local)
            self.assertNotIn("cleanup", local)
            result = self.run_op("query", id=copied, limit=1)
            self.assertEqual(result["summary"]["historical"], history)
            self.assertEqual(result["result"]["total_rows"], len(rows))
            self.run_op("control", request=f"stop{n}", action="stop", id=copied, reject=True)
            self.run_op("recover", request=f"settle{n}", id=copied, reject=True)
            self.assertIsNone(target.poll())
            if n == 0:
                self.run_op("export", request="again", id=copied, path=str(portable))


if __name__ == "__main__":
    unittest.main()

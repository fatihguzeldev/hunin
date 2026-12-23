"""Check isolated browser activity against an HTTP peer and compiler outputs."""

from collections import Counter
import gzip
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
from threading import Event, Thread
import unittest

from workspace import Client


PAGE = b"""<!doctype html><body><script>
// Keep the V8 startup sampler active long enough for a nonempty profile.
const ready = performance.now() + 180;
while (performance.now() < ready) {}
(async () => {
  // These user timing names are deliberately identical to native labels.
  performance.mark('Paint');
  performance.mark('ResourceFinish');
  const box = document.createElement('div');
  document.body.append(box);
  requestAnimationFrame(() => performance.mark('frame callback'));
  await new Promise(resolve => setTimeout(resolve, 10));
  let width;
  for (let n=0;n<12;n++) {
    const values = Array.from({length:64000},(_,j)=>({item:j+n}));
    box.style.width = 177 + values[0].item + 'px';
    width = box.getBoundingClientRect().width;
  }
  if (width !== 188) return;
  const controller = new AbortController();
  const pending = await fetch('./cancel', {signal:controller.signal});
  const reader = pending.body.getReader();
  const first = await reader.read();
  const a = await (await fetch('./one?token=query-secret')).text();
  const b = await (await fetch('./two')).text();
  controller.abort();
  let status;
  try { await reader.read(); } catch (e) { status = e.name; }
  if (a === 'a'.repeat(321) && b === 'b'.repeat(654) && first.value.length === 1000)
    await fetch('./finished?'+status);
})();
</script><script src="./barrier.js"></script>"""


class Network(Client):
    @unittest.skipUnless(shutil.which("tsc"), "requires tsc")
    def test_declared_sibling_maps(self):
        for source, language, key in (
            ("chromium.trace", "browser-typescript", "HUNIN_CHROMIUM"),
            ("firefox.profile", "firefox-typescript", "HUNIN_FIREFOX"),
        ):
            with self.subTest(source=source):
                guide = self.run_op("sdk", language=language)
                guide["files"]["probe.ts"] = (
                    "interface Counter { value:number }\n"
                    "function measured():void {const until=performance.now()+400;"
                    "while(performance.now()<until){}}\nmeasured();\n" + guide["files"]["probe.ts"]
                )
                for name, content in guide["files"].items():
                    (self.root / name).write_text(content)
                build = guide["build"]
                build[build.index("--inlineSourceMap")] = "--sourceMap"
                subprocess.run(build, cwd=self.root, check=True, timeout=30, capture_output=True)
                plan = guide["plan"]
                self.assertIn("--headless", plan["argv"])
                plan["argv"][0] = str(Path(os.environ[key]).resolve(strict=True))
                if source == "firefox.profile":
                    plan["argv"][-2] = str(self.root / "probe.png")
                plan.update(cwd=str(self.root), inputs=["probe.js.map"], duration_ms=25000)
                review = self.run_op("preview", plan=plan)
                self.assertTrue(review["admissible"], review["sources"])
                handle = self.run_op(
                    "record", request="map-" + language, plan=plan, preview=review
                )["id"]
                item = self.run_op("wait", id=handle, timeout_ms=25000)
                self.assertEqual(item["status"], "complete", item.get("summary", {}).get("sources"))
                sample = self.run_op(
                    "query", id=handle, source=source, query={"anywhere": "measured"}, limit=1
                )["rows"][0]
                frame = next(f for f in sample["stack"] if f.get("name") == "measured")
                self.assertEqual(frame["original"]["file"], "probe.ts")
                self.assertEqual(frame["original"]["lineNumber"], 1)
                for field, name in (("build", "probe.js"), ("mapping", "probe.js.map")):
                    self.assertEqual(
                        frame[field], hashlib.sha256((self.root / name).read_bytes()).hexdigest()
                    )

    def capture(self, source, binary, flags):
        prefix = "/" + secrets.token_hex(16) + "/"
        done = Event()
        log = []
        sent = {}

        class Peer(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                pass

            def do_GET(self):
                if not self.path.startswith(prefix):
                    self.send_error(404)
                    return
                name = self.path[len(prefix) :]
                log.append((name, self.client_address))
                extra = b""
                status = 200
                content = "text/plain"
                if name == "":
                    data = PAGE
                    content = "text/html"
                elif name == "barrier.js":
                    done.wait(8)  # Delay load until the operations have settled.
                    content = "text/javascript"
                    data = b""
                elif name == "cancel":
                    data, status = b"c" * 1000, 203
                elif name == "one?token=query-secret":
                    data, status = gzip.compress(b"a" * 321), 201
                    extra = b"Content-Encoding: gzip\r\n"
                elif name == "two":
                    data, status = b"b" * 654, 202
                elif name == "finished?AbortError":
                    done.set()
                    data = b"ok"
                else:
                    self.send_error(404)
                    return
                length = 100_000 if name == "cancel" else len(data)
                headers = (
                    (
                        f"HTTP/1.1 {status} OK\r\nContent-Type: {content}\r\n"
                        f"Content-Length: {length}\r\nX-Marker: header-secret\r\n"
                    ).encode()
                    + extra
                    + b"\r\n"
                )
                self.wfile.write(headers + data)
                sent[status] = len(headers), len(data)
                if name == "cancel":
                    # Leave the response open. The client must initiate the abort.
                    self.close_connection = True
                    done.wait(8)

        with ThreadingHTTPServer(("127.0.0.1", 0), Peer) as server:
            thread = Thread(target=server.serve_forever, args=(0.05,))
            thread.start()
            try:
                url = f"http://127.0.0.1:{server.server_port}{prefix}"
                plan = dict(
                    mode="prepared",
                    sources=[source],
                    duration_ms=20000,
                    preparation_ms=20000,
                    argv=[
                        str(Path(os.environ[binary]).resolve(strict=True)),
                        "--headless",
                        *flags,
                        url,
                    ],
                    cwd=str(self.root),
                    checks={"exit_code": 0},
                )
                preview = self.run_op("preview", plan=plan)
                self.assertTrue(preview["admissible"], preview["sources"])
                self.assertFalse(log)
                handle = self.run_op("record", request="network", preview=preview, plan=plan)["id"]
                for _ in range(3):
                    item = self.run_op("wait", id=handle, timeout_ms=20000)
                    if not item.get("timed_out"):
                        break
            finally:
                server.shutdown()
                thread.join()
        self.assertEqual(item["status"], "complete", item.get("summary", {}).get("sources"))
        self.assertTrue(done.is_set(), log)
        names = ("", "barrier.js", "cancel", "one?token=query-secret", "two", "finished?AbortError")
        self.assertEqual(Counter(name for name, _ in log), Counter(names))
        peers = dict(log)
        self.assertEqual(peers["one?token=query-secret"], peers["two"])
        self.assertNotEqual(peers["two"], peers["cancel"])
        scope = dict(id=handle, source=source, revision=self.run_op("get", id=handle)["revision"])
        self.activity(scope, source, url)
        query = dict(where={"kind": "browser.network"})
        # A browser can emit more than one page of unrelated startup markers
        # before loading the controlled document. Keep the original revision.
        page = self.run_op("query", **scope, query=query, limit=1000)
        rows = page["rows"]
        while page["cursor"]:
            page = self.run_op("query", **scope, query=query, limit=1000, cursor=page["cursor"])
            rows.extend(page["rows"])
        self.assertTrue(rows)
        self.assertNotIn("secret", json.dumps(rows))
        self.assertNotIn(prefix, json.dumps(rows))
        self.assertTrue(all(row["additive"] is False for row in rows))
        field = "gecko_count_bytes" if source == "firefox.profile" else "encoded_total_bytes"
        self.run_op("query", **scope, query=dict(query, op="total", field=field), reject=True)
        return rows, sent

    def activity(self, scope, source, url):
        def query(where, **extra):
            return self.run_op("query", **scope, query=dict(where=where, **extra), limit=1000)[
                "rows"
            ]

        phases = query({"browser_phase": {"present": True}}, op="count", group_by="browser_phase")
        available = {r["group"]["browser_phase"] for r in phases}
        self.assertLessEqual({"layout", "style", "task", "gc"}, available)
        if source == "chromium.trace":
            self.assertLessEqual({"memory", "paint", "timer", "compositor", "script"}, available)
            frame = query({"name": "CommitLoad", "url": url})[0]["frame"]
            self.assertTrue(query({"browser_phase": "layout", "frame": frame, "name": "Layout"}))
            self.assertTrue(query({"browser_phase": "timer", "frame": frame, "name": "TimerFire"}))
            self.assertTrue(query({"browser_phase": "user timing", "name": "Paint"}))
            submits = query({"frame_stage": "submitted"})
            self.assertTrue(submits)
            links = query({"frame_stage": "aggregated"}, op="relations")
            self.assertTrue(
                any(
                    r["link"]["from"].get("surface_frame") in {s["surface_frame"] for s in submits}
                    for r in links
                    if r["link"]["type"] == "surface aggregation"
                )
            )
            metric = "js_heap_bytes"
        else:
            document = query({"kind": "gecko.page", "native.url": url})[0]
            self.assertTrue(query({"browser_phase": "style", "context": document["context"]}))
            self.assertTrue(query({"browser_phase": "layout", "context": document["context"]}))
            metric = "nursery_used_bytes"
        observations = query({metric: {"present": True}})
        self.assertTrue(observations)
        self.assertTrue(all(r["fields"][metric]["additive"] is False for r in observations))

    def test_chromium(self):
        rows, sent = self.capture(
            "chromium.trace", "HUNIN_CHROMIUM", ["--disable-background-networking", "--dump-dom"]
        )
        response = {row["http_status"]: row for row in rows if "http_status" in row}
        self.assertTrue(response[202]["connection_reused"])
        self.assertEqual(response[202]["connection_id"], response[201]["connection_id"])
        self.assertNotEqual(response[203]["connection_id"], response[201]["connection_id"])
        self.assertEqual(len({response[n]["request_id"] for n in sent if n != 200}), 3)
        for status in (201, 202, 203):
            r = response[status]
            self.assertEqual(r["protocol"], "http/1.1")
            self.assertIn("send", r["timing"])
            self.assertIn("response_headers", r["timing"])
            self.assertNotIn("tls", r["timing"])
            related = [
                x for x in rows if x.get("request_id") == r["request_id"] and x["pid"] == r["pid"]
            ]
            self.assertEqual(
                [row["stage"] for row in related], ["dispatch", "response", "data", "finish"]
            )
            headers, body = sent[status]
            self.assertEqual(r["encoded_at_response_bytes"], headers)
            self.assertEqual(related[2]["reported_chunk_bytes"], 321 if status == 201 else body)
            finish = related[-1]
            if status == 203:
                self.assertEqual(finish["outcome"], "failed")
                self.assertNotIn("encoded_total_bytes", finish)
            else:
                self.assertEqual(finish["outcome"], "complete")
                self.assertEqual(finish["encoded_total_bytes"], headers + body)
                self.assertEqual(finish["decoded_body_bytes"], 321 if status == 201 else 654)

    def test_firefox(self):
        rows, sent = self.capture(
            "firefox.profile", "HUNIN_FIREFOX", ["--screenshot", str(self.root / "probe.png")]
        )
        for status in (201, 202):
            markers = [row for row in rows if row.get("http_status") == status]
            self.assertEqual(len({r["request_id"] for r in markers}), 1)
            self.assertGreaterEqual(len({r["clock"] for r in markers}), 2)
            self.assertTrue(all(r["outcome"] == "complete" for r in markers))
            self.assertTrue(all("request_to_response" in r["timing"] for r in markers))
            self.assertTrue(all("connection_reused" not in r for r in markers))
            counts = {r["process_type"]: r["gecko_count_bytes"] for r in markers}
            headers, body = sent[status]
            self.assertEqual(counts["tab"], headers + body)
            self.assertEqual(counts["default"], body)
        cancelled = [row for row in rows if row.get("outcome") == "cancelled"]
        self.assertEqual(len(cancelled), 1)
        self.assertEqual(cancelled[0]["request_status"], "NS_BINDING_ABORTED")
        self.assertEqual(cancelled[0]["gecko_count_bytes"], sent[203][1])
        self.assertTrue(
            any(
                row.get("request_id") == cancelled[0]["request_id"]
                and row.get("outcome") == "aborted"
                for row in rows
            )
        )


if __name__ == "__main__":
    unittest.main()

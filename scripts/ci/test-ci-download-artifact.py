#!/usr/bin/env python3
"""Exercise the resuming artifact download against a local server that stalls."""

import hashlib
import http.server
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import zipfile

from guard_scratch import SCRATCH_ROOT


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/ci/ci-download-artifact.py"
NAME = "nextest-archive-2"
FILE = "nextest-transfer.tar.zst.2"
PAYLOAD = bytes(range(256)) * 256
LISTING = "/api/repos/fixture/orbit/actions/runs/7/artifacts"
TOKEN = "fixture-token"


def zipped(members):
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w") as bundle:
        for name, data in members.items():
            bundle.writestr(name, data)
    return stream.getvalue()


class Handler(http.server.BaseHTTPRequestHandler):
    """The API and the storage host. Each storage GET takes the next scripted reply."""

    def log_message(self, *_args):
        pass

    def send(self, status, headers, body=b""):
        self.send_response(status)
        for key, value in headers.items():
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        fixture = self.server.fixture
        if self.path.startswith("/api/"):
            fixture.api_tokens.append(self.headers.get("Authorization"))
            if self.path.startswith(LISTING + "?"):
                if fixture.api_status != 200:
                    self.send(fixture.api_status, {"Content-Length": "0"})
                    return
                body = json.dumps({"artifacts": fixture.artifacts}).encode()
                self.send(200, {"Content-Length": str(len(body))}, body)
            else:
                fixture.redirected.append(self.path)
                self.send(302, {"Location": f"{fixture.url}/storage?sig=secret", "Content-Length": "0"})
            return
        fixture.storage_tokens.append(self.headers.get("Authorization"))
        wanted = self.headers.get("Range")
        fixture.ranges.append(wanted)
        reply = fixture.replies.pop(0) if fixture.replies else {}
        if "status" in reply:
            self.send(reply["status"], {"Content-Length": "0"})
            return
        body = reply.get("body", fixture.body)
        start = 0 if wanted is None or reply.get("ignore_range") else int(wanted[len("bytes="):-1])
        headers = {"Content-Length": str(len(body) - start)}
        if start:
            headers["Content-Range"] = f"bytes {start}-{len(body) - 1}/{len(body)}"
        self.send(206 if start else 200, headers)
        rest = body[start:]
        if "pause" in reply:
            size = -(-len(rest) // reply["pieces"])
            for offset in range(0, len(rest), size):
                self.wfile.write(rest[offset:offset + size])
                time.sleep(reply["pause"])
            return
        self.wfile.write(rest[:reply.get("stop_after", len(rest))])
        if reply.get("stall"):
            # Silent but open: only the client can end this connection.
            fixture.released.wait(60)
        self.close_connection = True


class DownloadArtifactTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT, prefix="artifact-test-")
        self.addCleanup(temporary.cleanup)
        self.destination = Path(temporary.name)
        self.body = zipped({FILE: PAYLOAD})
        self.api_status = 200
        self.artifacts = [self.artifact(1)]
        self.replies, self.ranges, self.redirected = [], [], []
        self.api_tokens, self.storage_tokens = [], []
        self.released = threading.Event()
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        server.daemon_threads = True
        server.fixture = self
        self.url = f"http://127.0.0.1:{server.server_address[1]}"
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        self.addCleanup(self.released.set)
        threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True).start()

    def artifact(self, identifier, **changes):
        return {"id": identifier, "name": NAME,
                "digest": "sha256:" + hashlib.sha256(self.body).hexdigest(), **changes}

    def download(self, budget=30, stall=0.5):
        env = {key: value for key, value in os.environ.items() if not key.lower().endswith("_proxy")}
        env.update(GITHUB_API_URL=f"{self.url}/api", GITHUB_REPOSITORY="fixture/orbit",
                   GITHUB_RUN_ID="7", GITHUB_TOKEN=TOKEN)
        result = subprocess.run(
            [sys.executable, str(SCRIPT), NAME, FILE, str(self.destination),
             "--budget-seconds", str(budget), "--stall-seconds", str(stall)],
            env=env, capture_output=True, text=True, timeout=60)
        self.assertNotIn("sig=secret", result.stderr)
        self.assertNotIn(TOKEN, result.stderr)
        self.assertNotIn("Traceback", result.stderr)
        return result

    def assert_published(self, result):
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([path.name for path in self.destination.iterdir()], [FILE])
        self.assertEqual((self.destination / FILE).read_bytes(), PAYLOAD)

    def assert_refused(self, result):
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(list(self.destination.iterdir()), [], "no bytes of a refused part may remain")

    def test_a_stalled_transfer_is_dropped_and_resumed_at_the_byte_it_reached(self):
        self.replies = [{"stop_after": 1000, "stall": True}, {"stop_after": 500, "stall": True}]
        result = self.download()
        self.assert_published(result)
        self.assertEqual(self.ranges, [None, "bytes=1000-", "bytes=1500-"])
        self.assertEqual(result.stderr.count("stalled: no data for 0.5 s"), 2, result.stderr)
        self.assertEqual(len(self.redirected), 3, "each try takes a fresh storage URL")
        self.assertEqual(set(self.api_tokens), {f"Bearer {TOKEN}"})
        self.assertEqual(set(self.storage_tokens), {None}, "the token must not reach the storage host")

    def test_a_slow_transfer_that_keeps_moving_outlives_the_stall_limit(self):
        # Eight pieces 0.2 s apart: over three stall limits in total, none between pieces.
        self.replies = [{"pieces": 8, "pause": 0.2}]
        result = self.download()
        self.assert_published(result)
        self.assertEqual(self.ranges, [None])
        self.assertNotIn("stalled", result.stderr)

    def test_an_endless_stall_ends_at_the_budget_and_publishes_nothing(self):
        self.replies = [{"stop_after": 1000, "stall": True}] + [{"stop_after": 0, "stall": True}] * 20
        started = time.monotonic()
        result = self.download(budget=2)
        self.assert_refused(result)
        self.assertIn("2 s budget spent", result.stderr)
        self.assertGreaterEqual(time.monotonic() - started, 2)

    def test_an_incomplete_or_altered_part_is_never_published(self):
        altered = self.body[:100] + bytes([self.body[100] ^ 1]) + self.body[101:]
        for name, reply in (("closed early", {"stop_after": 1000}), ("altered", {"body": altered}),
                            ("short but complete", {"body": self.body[:-1]})):
            with self.subTest(name):
                self.replies = [dict(reply, ignore_range=True)] * 20
                self.assert_refused(self.download(budget=1))

    def test_a_bad_try_recovers(self):
        altered = bytes(len(self.body))
        for name, replies, ranges in (
                ("mismatch restarts from zero", [{"body": altered}], [None, None]),
                ("range ignored", [{"stop_after": 1000}, {"ignore_range": True}], [None, "bytes=1000-"]),
                ("range refused", [{"stop_after": 1000}, {"status": 416}], [None, "bytes=1000-", None]),
                ("expired storage URL", [{"status": 403}], [None, None])):
            with self.subTest(name):
                self.ranges.clear()
                self.replies = replies
                self.assert_published(self.download())
                self.assertEqual(self.ranges, ranges)
                (self.destination / FILE).unlink()

    def test_the_newest_artifact_of_the_name_is_used(self):
        self.artifacts = [self.artifact(5), self.artifact(9), self.artifact(12, name="other")]
        self.assert_published(self.download())
        self.assertEqual(self.redirected, ["/api/repos/fixture/orbit/actions/artifacts/9/zip"])

    def test_a_failure_no_retry_can_clear_ends_at_once(self):
        def missing():
            self.artifacts = []

        def undigested():
            self.artifacts = [self.artifact(1, digest=None)]

        def forbidden():
            self.api_status = 403

        def other_members():
            self.api_status = 200
            self.body = zipped({FILE: PAYLOAD, "../escape": b"x"})
            self.artifacts = [self.artifact(1)]

        for change in (missing, undigested, forbidden, other_members):
            with self.subTest(change.__name__):
                change()
                result = self.download()
                self.assert_refused(result)
                self.assertNotIn("outcome=retry", result.stderr)


if __name__ == "__main__":
    unittest.main()

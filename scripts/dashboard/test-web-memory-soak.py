#!/usr/bin/env python3
"""CLI edges of the dashboard memory soak that must fail before any measurement."""

import importlib.util
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from guard_scratch import SCRATCH_ROOT


ROOT = Path(__file__).resolve().parents[2]
SOAK = ROOT / "scripts" / "dashboard/web-memory-soak.py"


def proc_identity(pid: int):
    """Return ``(pgrp, start_time)`` for *pid* from /proc, or ``None``.

    The start time is the STD-03 §R14 start identity that distinguishes a
    live process from a later process reusing the same numeric pid.
    """
    try:
        text = Path(f"/proc/{pid}/stat").read_text()
    except (FileNotFoundError, ProcessLookupError, PermissionError):
        return None
    try:
        fields = text.rsplit(")", 1)[1].split()
        return int(fields[2]), int(fields[19])
    except (IndexError, ValueError):
        return None


def load_soak():
    spec = importlib.util.spec_from_file_location("web_memory_soak", SOAK)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


PARTIAL_ANNOUNCEMENT = b"http://127.0.0.1:"


def startup_mode_action(mode: str) -> str:
    """Return the fixture backend code executed after the release wait.

    For ``partial``, every byte of ``PARTIAL_ANNOUNCEMENT`` is written to
    stdout before ``entered_path`` is recorded, so an announcement timeout
    between release and a completed write cannot leave a ``partial`` marker.
    The marker does not show that the reader got the bytes before its
    deadline; ``assert_startup_mode`` takes that from the timeout message.
    """
    if mode == "partial":
        return (
            f"partial = memoryview({PARTIAL_ANNOUNCEMENT!r})\n"
            "while partial:\n"
            "    written = os.write(1, partial)\n"
            "    if written <= 0:\n"
            "        raise OSError('partial startup write made no progress')\n"
            "    partial = partial[written:]\n"
            "entered_path.write_text('partial')\n"
            "signal.pause()\n"
        )
    body = f"entered_path.write_text({mode!r})\n"
    if mode == "invalid":
        body += "os.write(1, b'not an announcement\\n')\n"
    if mode == "exited":
        body += "stop()\n"
    else:
        body += "signal.pause()\n"
    return body


def assert_startup_mode(mode: str, stderr: str, entered: str | None) -> None:
    """Prove *mode* ran and produced its own startup failure.

    ``entered`` is the marker the fixture backend writes after the release
    wait. For ``silent``, ``invalid``, and ``exited`` it is written before the
    mode action; for ``partial`` it is written only after every intended
    unterminated byte has been written to stdout, so a deadline firing before
    release (or before the partial write completes) leaves it absent. A
    timeout is the correct failure only for ``silent``/``partial`` (with the
    marker present); it must never stand in for an invalid announcement or a
    child exit (STD-04 §R5). The backend can still finish writing after the
    deadline and before it is stopped, so ``partial`` also requires the
    timeout to name every intended byte as received by the reader.
    """
    if entered != mode:
        raise AssertionError(
            f"mode {mode!r} never entered (marker: {entered!r}); stderr: {stderr!r}"
        )
    if mode in ("silent", "partial"):
        if "timed out" not in stderr:
            raise AssertionError(f"mode {mode!r} did not time out; stderr: {stderr!r}")
        if mode == "partial" and f"(received {PARTIAL_ANNOUNCEMENT!r})" not in stderr:
            raise AssertionError(
                f"partial bytes not received before the timeout; stderr: {stderr!r}"
            )
    elif mode == "invalid":
        if "'not an announcement'" not in stderr or "timed out" in stderr:
            raise AssertionError(
                f"invalid announcement not observed (timeout must not substitute); stderr: {stderr!r}"
            )
    elif mode == "exited":
        # The real announcement loop reads EOF ("stdout closed") ahead of
        # its exit check when the leader exits and its child dies with it;
        # a fake leader surfaces "exited 0" instead. Both name the exit;
        # a timeout names neither.
        if ("exited 0" not in stderr and "stdout closed" not in stderr) or "timed out" in stderr:
            raise AssertionError(
                f"child exit not observed (timeout must not substitute); stderr: {stderr!r}"
            )
    else:
        raise AssertionError(f"unknown startup mode {mode!r}")


class WebMemorySoakCliTests(unittest.TestCase):
    def run_soak(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-B", str(SOAK), "--bin", "/bin/true", *args],
            text=True,
            capture_output=True,
            timeout=30,
        )

    def assert_usage(self, result: subprocess.CompletedProcess[str], needle: str) -> None:
        combined = result.stdout + result.stderr
        self.assertEqual(result.returncode, 2, combined)
        self.assertIn("usage:", combined)
        self.assertIn(needle, combined)
        self.assertNotIn("Traceback", combined)
        self.assertNotIn("ValueError", combined)

    def test_exact_measurements_set_budget_results(self):
        module = load_soak()
        class FakeServer:
            pid = 1

            def __init__(self, *args):
                pass

            def get(self, path):
                return {"ms": 1, "bytes": 1}

            def stop(self):
                pass
        def status(rss, hwm=None):
            return {"rss_kb": rss, "hwm_kb": hwm if hwm is not None else rss, "threads": 1}
        with mock.patch.object(module, "Server", FakeServer), mock.patch.object(module, "settle"), \
             mock.patch.object(module, "arena_like_mappings", return_value=0):
            for offset in (-1, 0, 1):
                with self.subTest(offset=offset):
                    peak = 512 * 1024 + offset
                    growth = 20 * 1024 + offset
                    with mock.patch.object(module, "proc_status", side_effect=[status(100000), status(100000 + growth)]):
                        fresh = module.fresh_request_growth(None, "/sample", {})
                    samples = [status(100000)] * 4 + [status(115000 + offset), status(115000 + offset, peak)]
                    with mock.patch.object(module, "proc_status", side_effect=samples):
                        report = module.soak(None, 4, 0, {})
                    checks = module.budget_checks(report, [fresh])
                    self.assertEqual(checks["single_request_under_20mb:/sample"], offset < 0)
                    self.assertEqual(checks["peak_rss_under_512mb"], offset < 0)
                    self.assertEqual(checks["soak_drift_within_15pct"], offset <= 0)

    def test_rounds_below_3_are_a_usage_error(self):
        for rounds in ("1", "2"):
            with self.subTest(rounds=rounds):
                result = self.run_soak("--rounds", rounds)
                self.assert_usage(result, "at least 3")

    def test_rounds_3_passes_the_parser(self):
        # A bad --server-env stops argparse, so round 3 never starts a soak.
        result = self.run_soak("--rounds", "3", "--server-env", "NOEQUALS")
        self.assert_usage(result, "KEY=VALUE")
        self.assertNotIn("at least 3", result.stdout + result.stderr)

    def test_server_env_without_equals_is_a_usage_error(self):
        result = self.run_soak("--server-env", "MALLOC_ARENA_MAX")
        self.assert_usage(result, "KEY=VALUE")

    def test_server_env_binding_is_accepted_when_it_has_equals(self):
        # argparse converts in argument order: validate the binding before the
        # deliberately bad rounds value stops execution without a fixture.
        for binding in ("MALLOC_ARENA_MAX=2", "EMPTY=", "VALUE=a=b"):
            with self.subTest(binding=binding):
                result = self.run_soak("--server-env", binding, "--rounds", "2")
                self.assert_usage(result, "at least 3")
                self.assertNotIn("error: argument --server-env", result.stdout + result.stderr)

    @unittest.skipUnless(sys.platform.startswith("linux"), "soak startup uses Linux /proc")
    def test_unannounced_backend_is_stopped_and_reaped(self):
        for mode in ("silent", "partial", "invalid", "exited"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory(dir=SCRATCH_ROOT) as tmp:
                work = Path(tmp)
                for name in ("home", "repo", "root"):
                    (work / name).mkdir()
                (work / "fixture.json").write_text(json.dumps({"counts": {}}))
                record = work / "pids.json"
                release = work / "release"
                entered = work / "entered"
                backend = work / "idle-backend"
                # The backend publishes its PID record by renaming a finished
                # temporary file into place, then waits for the release file
                # before its mode action. A reader therefore never sees a
                # partial record, and the soak cannot stop the backend before
                # its record and SIGTERM handler are in place.
                backend.write_text(
                    f"#!{sys.executable}\n"
                    "import json, os, signal, time\n"
                    "from pathlib import Path\n"
                    "child = os.fork()\n"
                    "if child == 0:\n"
                    "    signal.pause()\n"
                    "    os._exit(0)\n"
                    "def stop(*_):\n"
                    "    os.kill(child, signal.SIGTERM)\n"
                    "    os.waitpid(child, 0)\n"
                    "    os._exit(0)\n"
                    "signal.signal(signal.SIGTERM, stop)\n"
                    "def start_time(pid):\n"
                    "    return int(Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()[19])\n"
                    f"record_path = Path({str(record)!r})\n"
                    f"release_path = Path({str(release)!r})\n"
                    f"entered_path = Path({str(entered)!r})\n"
                    "payload = json.dumps({'pids': [os.getpid(), child], 'start_times': [start_time(os.getpid()), start_time(child)]})\n"
                    "tmp_path = record_path.with_name(record_path.name + '.tmp')\n"
                    "tmp_path.write_text(payload)\n"
                    "os.replace(tmp_path, record_path)\n"
                    "wait_deadline = time.monotonic() + 30\n"
                    "while not release_path.exists() and time.monotonic() < wait_deadline:\n"
                    "    time.sleep(0.01)\n"
                    # Record entry after the release wait; for partial, after
                    # all unterminated bytes are written (see
                    # startup_mode_action).
                    + startup_mode_action(mode)
                )
                backend.chmod(0o755)
                process = subprocess.Popen(
                    [sys.executable, "-B", str(SOAK), "--bin", str(backend),
                     "--work-dir", str(work), "--startup-timeout", "10"],
                    cwd=work, env={**os.environ, "HOME": str(work / "home")},
                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                    start_new_session=True,
                )
                try:
                    # Release the backend only once its complete record is in
                    # place (exists() implies complete after the rename), so
                    # a loaded host's startup speed no longer decides whether
                    # the backend is stopped before or while it publishes.
                    deadline = time.monotonic() + 30
                    while not record.exists() and process.poll() is None and time.monotonic() < deadline:
                        time.sleep(0.01)
                    if record.exists():
                        release.write_text("")
                    stdout, stderr = process.communicate(timeout=30)
                    self.assertTrue(record.exists(), stdout + stderr)
                    # Atomic publish completed: the rename consumed the
                    # temporary file and the record parses as a whole.
                    self.assertFalse(
                        record.with_name(record.name + ".tmp").exists(),
                        stdout + stderr,
                    )
                    pids = json.loads(record.read_text())["pids"]
                    self.assertEqual(process.returncode, 1, stdout + stderr)
                    self.assertIn("did not announce its address", stderr)
                    # The specific failure must be this mode's own: its
                    # marker was written after release (and after the partial
                    # write completes for partial) and its stderr names the
                    # timeout, invalid line, or exit it produced. A deadline
                    # that fired before release leaves no marker, and one that
                    # fired before the reader got every partial byte does not
                    # name them, so the helper rejects the timeout instead of
                    # passing vacuously.
                    entered_mode = entered.read_text() if entered.exists() else None
                    assert_startup_mode(mode, stderr, entered_mode)
                    self.assertNotIn("Traceback", stderr)
                    for pid in pids:
                        self.assertFalse(Path(f"/proc/{pid}").exists(), f"backend PID {pid} not reaped")
                    self.assertNotIn("Soak:", stdout)
                finally:
                    # A failing candidate must not leak either the harness or
                    # its backend (which owns a separate process group). The
                    # backend group is signalled only while its recorded
                    # start identity still matches: after the pids above are
                    # verified absent (or the id was reused) there is nothing
                    # owned left to signal (STD-03 §R14).
                    if record.exists():
                        try:
                            data = json.loads(record.read_text())
                            leader = data["pids"][0]
                            identity = proc_identity(leader)
                            if identity is not None and identity == (leader, data["start_times"][0]):
                                os.killpg(leader, signal.SIGTERM)
                        except (ProcessLookupError, KeyError, TypeError, ValueError):
                            pass
                    if process.poll() is None:
                        os.killpg(process.pid, signal.SIGKILL)
                    process.communicate(timeout=5)

    @unittest.skipUnless(sys.platform.startswith("linux"), "soak startup uses Linux /proc")
    def test_non_200_dashboard_response_is_a_named_failure(self):
        # urlopen raises for 4xx/5xx, so a failing route must surface as the
        # harness's own message with its status, never as a traceback.
        with tempfile.TemporaryDirectory(dir=SCRATCH_ROOT) as tmp:
            work = Path(tmp)
            for name in ("home", "repo", "root"):
                (work / name).mkdir()
            (work / "fixture.json").write_text(json.dumps({"counts": {}}))
            backend = work / "failing-backend"
            backend.write_text(
                f"#!{sys.executable}\n"
                "import http.server\n"
                "class Handler(http.server.BaseHTTPRequestHandler):\n"
                "    def do_GET(self):\n"
                "        self.send_error(500)\n"
                "    def log_message(self, *args):\n"
                "        pass\n"
                "server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)\n"
                "print(f'http://127.0.0.1:{server.server_address[1]}', flush=True)\n"
                "server.serve_forever()\n"
            )
            backend.chmod(0o755)
            result = subprocess.run(
                [sys.executable, "-B", str(SOAK), "--bin", str(backend),
                 "--work-dir", str(work), "--startup-timeout", "10"],
                cwd=work, env={**os.environ, "HOME": str(work / "home")},
                text=True, capture_output=True, timeout=120,
            )
        combined = result.stdout + result.stderr
        self.assertEqual(result.returncode, 1, combined)
        self.assertIn("web-memory-soak: GET /api/workspaces returned 500", result.stderr, combined)
        self.assertNotIn("Traceback", combined)


class _RecordingStdout:
    def __init__(self, events):
        self.events = events

    def close(self):
        self.events.append("stdout-close")


class _FakeProcess:
    """Leader whose exit (returncode set) is decoupled from reaping.

    ``wait``/``poll`` are the reaping operations, as on ``Popen``; a
    recording ``killpg`` sets the exit status on SIGTERM without reaping,
    mirroring a leader that died but is still an unreaped zombie.
    """

    def __init__(self, events, pid=987_654, stdout=None):
        self.events = events
        self.pid = pid
        self.returncode = None
        self.reaped = False
        self.stdout = stdout if stdout is not None else _RecordingStdout(events)

    def wait(self, timeout=None):
        self.events.append("wait")
        self.reaped = True
        if self.returncode is None:
            self.returncode = 0
        return self.returncode

    def poll(self):
        self.events.append("poll")
        self.reaped = True
        if self.returncode is None:
            self.returncode = 0
        return self.returncode


class ServerOwnershipTests(unittest.TestCase):
    """Deterministic signal/reap ordering through the Server boundary.

    No real process is signalled and no pid churn or load is used: a fake
    leader records whether it had been reaped at each group signal.
    """

    def make_server(self, soak, fake):
        server = object.__new__(soak.Server)
        server.process = fake
        server._stopped = False
        server._leader_wait_unavailable = False
        return server

    def recording_killpg(self, fake, events):
        def killpg(pgid, sig):
            events.append((sig, fake.reaped))
            if sig == signal.SIGTERM and fake.returncode is None:
                fake.returncode = 0

        return killpg

    def test_stop_signals_group_before_reaping_leader(self):
        soak = load_soak()
        events = []
        fake = _FakeProcess(events)
        server = self.make_server(soak, fake)
        with mock.patch("os.killpg", self.recording_killpg(fake, events)):
            server.stop()
            server.stop()
        signals = [entry for entry in events if isinstance(entry, tuple)]
        self.assertEqual(
            signals,
            [(signal.SIGTERM, False), (signal.SIGKILL, False)],
            f"every group signal must precede reaping: {events}",
        )
        self.assertNotIn("poll", events)
        self.assertEqual(events.count("wait"), 1, events)
        self.assertLess(events.index("wait"), events.index("stdout-close"))
        self.assertTrue(fake.reaped)

    @unittest.skipUnless(sys.platform.startswith("linux"), "announcement uses /proc-era waitid")
    def test_announcement_does_not_reap_before_constructor_cleanup(self):
        soak = load_soak()
        events = []
        read_fd, write_fd = os.pipe()
        fake = _FakeProcess(events, stdout=os.fdopen(read_fd, "rb"))
        fake.returncode = 7
        server = self.make_server(soak, fake)
        try:
            with self.assertRaisesRegex(RuntimeError, "exited 7"):
                server.announcement(timeout=5)
            self.assertFalse(fake.reaped, events)
            self.assertNotIn("poll", events)
            self.assertNotIn("wait", events)
            with mock.patch("os.killpg", self.recording_killpg(fake, events)):
                server.stop()
        finally:
            os.close(write_fd)
            if not fake.reaped:
                try:
                    fake.stdout.close()
                except Exception:
                    pass
        signals = [entry for entry in events if isinstance(entry, tuple)]
        self.assertEqual(
            signals,
            [(signal.SIGTERM, False), (signal.SIGKILL, False)],
            f"constructor cleanup must signal before reaping: {events}",
        )

    @unittest.skipUnless(sys.platform.startswith("linux"), "announcement uses /proc-era waitid")
    def test_timeout_before_release_cannot_stand_in_for_a_mode(self):
        # Deterministic release/deadline ordering, no backend subprocess:
        # drive the real Server.announcement with a fake leader whose pipe
        # stays open. When the deadline expires before release, the fixture
        # never entered its mode (no marker), so the guard must reject the
        # timeout for every mode — above all invalid/exited, where the old
        # generic assertions passed on the timeout alone. For partial, execute
        # the real fixture mode action so a release followed by an aborted or
        # incomplete write also leaves no marker and is rejected.
        soak = load_soak()
        partial_code = compile(startup_mode_action("partial"), "<partial-fixture>", "exec")

        class _Paused(Exception):
            pass

        class _Interrupted(Exception):
            pass

        def announcement_stderr(
            pipe_bytes, returncode, timeout, *, before_announcement=None, before_shutdown=None
        ):
            read_fd, write_fd = os.pipe()
            try:
                if before_announcement is not None:
                    before_announcement(write_fd)
                if pipe_bytes:
                    os.write(write_fd, pipe_bytes)
                fake = _FakeProcess([], stdout=os.fdopen(read_fd, "rb"))
                read_fd = -1
                fake.returncode = returncode
                server = self.make_server(soak, fake)
                try:
                    try:
                        line = server.announcement(timeout=timeout)
                    except RuntimeError as error:
                        if before_shutdown is not None:
                            before_shutdown(write_fd, fake.stdout.fileno())
                        return f"web-memory-soak: {error}"
                    # Server.__init__ rejects a line with no http:// address.
                    self.assertNotIn("http://", line)
                    return f"web-memory-soak: dashboard did not announce its address: {line!r}"
                finally:
                    fake.stdout.close()
            finally:
                if read_fd != -1:
                    os.close(read_fd)
                os.close(write_fd)

        def run_partial_action(entered_path, write_fn):
            def pause():
                raise _Paused()

            namespace = {
                "os": SimpleNamespace(write=write_fn),
                "signal": SimpleNamespace(pause=pause),
                "entered_path": entered_path,
            }
            exec(partial_code, namespace)

        with self.subTest(ordering="deadline before release"):
            timeout_stderr = announcement_stderr(b"", None, timeout=0.3)
            self.assertIn("timed out after 0.3s", timeout_stderr)
            for mode in ("silent", "partial", "invalid", "exited"):
                with self.subTest(mode=mode, entered=None):
                    with self.assertRaises(AssertionError):
                        assert_startup_mode(mode, timeout_stderr, None)
            # Even with a marker, a timeout is not an invalid announcement
            # or a child exit.
            for mode in ("invalid", "exited"):
                with self.subTest(mode=mode, entered="marker-but-timeout"):
                    with self.assertRaises(AssertionError):
                        assert_startup_mode(mode, timeout_stderr, mode)
            assert_startup_mode("silent", timeout_stderr, "silent")

        with self.subTest(ordering="release before partial write"), tempfile.TemporaryDirectory(dir=SCRATCH_ROOT) as tmp:
            entered = Path(tmp) / "entered"

            def abort_before_write(write_fd):
                def write(fd, data):
                    self.assertEqual(fd, 1)
                    raise _Interrupted()

                with self.assertRaises(_Interrupted):
                    run_partial_action(entered, write)

            timeout_stderr = announcement_stderr(
                b"", None, timeout=0.3, before_announcement=abort_before_write
            )
            self.assertIn("timed out after 0.3s", timeout_stderr)
            entered_mode = entered.read_text() if entered.exists() else None
            self.assertIsNone(entered_mode)
            with self.assertRaises(AssertionError):
                assert_startup_mode("partial", timeout_stderr, entered_mode)

        with self.subTest(ordering="release before partial write completes"), tempfile.TemporaryDirectory(dir=SCRATCH_ROOT) as tmp:
            entered = Path(tmp) / "entered"
            calls = []

            def abort_after_short_write(write_fd):
                def write(fd, data):
                    self.assertEqual(fd, 1)
                    calls.append(bytes(data))
                    if len(calls) == 1:
                        return os.write(write_fd, bytes(data)[:7])
                    raise _Interrupted()

                with self.assertRaises(_Interrupted):
                    run_partial_action(entered, write)

            timeout_stderr = announcement_stderr(
                b"", None, timeout=0.3, before_announcement=abort_after_short_write
            )
            self.assertEqual(len(calls), 2)
            self.assertIn("timed out after 0.3s", timeout_stderr)
            entered_mode = entered.read_text() if entered.exists() else None
            self.assertIsNone(entered_mode)
            with self.assertRaises(AssertionError):
                assert_startup_mode("partial", timeout_stderr, entered_mode)

        with self.subTest(ordering="partial write makes no progress"), tempfile.TemporaryDirectory(dir=SCRATCH_ROOT) as tmp:
            entered = Path(tmp) / "entered"

            def zero_progress(write_fd):
                def write(fd, data):
                    self.assertEqual(fd, 1)
                    return 0

                with self.assertRaises(OSError):
                    run_partial_action(entered, write)

            timeout_stderr = announcement_stderr(
                b"", None, timeout=0.3, before_announcement=zero_progress
            )
            self.assertIn("timed out after 0.3s", timeout_stderr)
            entered_mode = entered.read_text() if entered.exists() else None
            self.assertIsNone(entered_mode)
            with self.assertRaises(AssertionError):
                assert_startup_mode("partial", timeout_stderr, entered_mode)

        with self.subTest(ordering="partial bytes then deadline"), tempfile.TemporaryDirectory(dir=SCRATCH_ROOT) as tmp:
            entered = Path(tmp) / "entered"
            written_bytes = bytearray()

            def write_in_chunks(write_fd):
                def write(fd, data):
                    self.assertEqual(fd, 1)
                    chunk = bytes(data)[:7]
                    count = os.write(write_fd, chunk)
                    written_bytes.extend(chunk[:count])
                    return count

                with self.assertRaises(_Paused):
                    run_partial_action(entered, write)

            partial_stderr = announcement_stderr(
                b"", None, timeout=0.3, before_announcement=write_in_chunks
            )
            self.assertEqual(bytes(written_bytes), PARTIAL_ANNOUNCEMENT)
            self.assertNotIn(b"\n", written_bytes)
            self.assertIn("timed out after 0.3s", partial_stderr)
            entered_mode = entered.read_text() if entered.exists() else None
            self.assertEqual(entered_mode, "partial")
            assert_startup_mode("partial", partial_stderr, entered_mode)

        with self.subTest(ordering="partial write after deadline"), tempfile.TemporaryDirectory(dir=SCRATCH_ROOT) as tmp:
            entered = Path(tmp) / "entered"
            unread = []

            def write_late(write_fd, read_fd):
                def write(fd, data):
                    self.assertEqual(fd, 1)
                    return os.write(write_fd, data)

                with self.assertRaises(_Paused):
                    run_partial_action(entered, write)
                unread.append(os.read(read_fd, 4096))

            late_stderr = announcement_stderr(b"", None, timeout=0.3, before_shutdown=write_late)
            self.assertEqual(unread, [PARTIAL_ANNOUNCEMENT])
            self.assertIn("timed out after 0.3s", late_stderr)
            self.assertEqual(entered.read_text(), "partial")
            with self.assertRaisesRegex(AssertionError, "not received before the timeout"):
                assert_startup_mode("partial", late_stderr, entered.read_text())

        with self.subTest(ordering="invalid announcement"):
            invalid_stderr = announcement_stderr(b"not an announcement\n", None, timeout=5)
            assert_startup_mode("invalid", invalid_stderr, "invalid")
            with self.assertRaises(AssertionError):
                assert_startup_mode("invalid", invalid_stderr, None)
            with self.assertRaises(AssertionError):
                assert_startup_mode("exited", invalid_stderr, "exited")

        with self.subTest(ordering="child exit"):
            exited_stderr = announcement_stderr(b"", 0, timeout=5)
            self.assertIn("exited 0", exited_stderr)
            assert_startup_mode("exited", exited_stderr, "exited")
            with self.assertRaises(AssertionError):
                assert_startup_mode("exited", exited_stderr, None)
            with self.assertRaises(AssertionError):
                assert_startup_mode("invalid", exited_stderr, "invalid")


if __name__ == "__main__":
    unittest.main()

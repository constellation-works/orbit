#!/usr/bin/env python3
"""Regress relative use-tree escapes through the public dependency guard."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, redirect_stderr
import ast
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import shlex
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import zlib
from unittest import mock

import app_order
import dependency_guard_batches as batches
import dependency_guard_fixture


SCRIPTS = Path(__file__).resolve().parent
CHECKOUT = SCRIPTS.parents[1]


def fixture_parent():
    """Return the first temp directory outside the checkout.

    Fixture trees are built in the system temp directory, never in the checkout.
    docs/standards/check.sh walks the whole repository while this suite runs beside it;
    a tree built under .orbit/tmp was removed mid-walk and failed that check. TMPDIR may
    point inside the checkout (`TMPDIR=$PWD/.orbit/tmp`), so fall back to /tmp then.
    Resolved, so paths compare with the resolved checkout where the temp directory is a
    symlink (macOS)."""
    for candidate in (tempfile.gettempdir(), "/tmp"):
        resolved = Path(candidate).resolve()
        if not resolved.is_relative_to(CHECKOUT):
            return resolved
    raise RuntimeError(f"no temporary directory outside the checkout {CHECKOUT}")


FIXTURE_PARENT = fixture_parent()

# macOS /bin/bash is Bash 3.2 [ORB-32125]. Cases that must hold there pass it
# as `shell`; every other case runs the guard under `bash` from PATH.
SYSTEM_BASH = "/bin/bash"

# Every guard launch goes through `run_guard`, so the summary line reports how
# many the suite made.
GUARD_RUNS = [0]
GUARD_RUNS_LOCK = threading.Lock()

# `None` runs each batch at once. The concurrent runner replaces it with a dict
# of lists, and `test_deferred_batches_report_as_expected` runs the batches the
# other cases handed over in few guard runs (see dependency_guard_batches.py).
DEFERRED = None
# Bounded wait for the runtime fixture compilers, macro-scope and always-active
# alike (STD-03 §R17, §R22): a stalled rustc must not block the guard assertions
# or fixture cleanup. The variable lets the deadline regression run a child
# self-test with a short deadline; leave it unset otherwise.
RUSTC_TIMEOUT_ENV = "ORBIT_DEPENDENCY_DIRECTION_RUSTC_TIMEOUT_SECONDS"
GUARD_TIMEOUT_ENV = "ORBIT_DEPENDENCY_DIRECTION_GUARD_TIMEOUT_SECONDS"


def parse_timeout_seconds(env_name, default):
    raw = os.environ.get(env_name)
    if raw is None:
        return default
    try:
        value = int(raw)
    except ValueError as error:
        raise ValueError(f"{env_name} must be a positive integer, got {raw!r}") from error
    if value <= 0:
        raise ValueError(f"{env_name} must be a positive integer, got {raw!r}")
    return value


RUSTC_COMPILE_TIMEOUT_SECONDS = parse_timeout_seconds(RUSTC_TIMEOUT_ENV, 60)
GUARD_TIMEOUT_SECONDS = parse_timeout_seconds(GUARD_TIMEOUT_ENV, 120)
TERMINATION_GRACE_SECONDS = 1.0
GROUP_REAP_TIMEOUT_SECONDS = 5
STREAM_JOIN_TIMEOUT_SECONDS = 2
MAX_CAPTURED_CHARS = 8 * 1024 * 1024
DEFERRED_LOCK = threading.Lock()
DEFERRED_CASE = "test_deferred_batches_report_as_expected"
UNKNOWN_PROCESS_STATE = "?"


def _drain_stream(stream, chunks, lock, failures, name):
    """Read a child pipe to EOF within MAX_CAPTURED_CHARS so waits never deadlock.

    A read or decode failure is appended to `failures` as `name: error` so the
    supervisor reports a capture failure instead of an empty capture.
    """
    captured = 0
    truncated = False
    try:
        while True:
            chunk = stream.read(65536)
            if not chunk:
                break
            if captured < MAX_CAPTURED_CHARS:
                remaining = MAX_CAPTURED_CHARS - captured
                if len(chunk) > remaining:
                    chunk = chunk[:remaining]
                    truncated = True
                with lock:
                    chunks.append(chunk)
                captured += len(chunk)
            else:
                truncated = True
        if truncated:
            with lock:
                chunks.append("\n...[truncated]")
    except Exception as error:
        with lock:
            failures.append(f"{name}: {type(error).__name__}: {error}")
    finally:
        stream.close()



# On interpreters without waitid/WNOWAIT, a small group leader waits for the
# command and reports its status, then stays alive until the final group sweep.
# Reaping the command is safe because the wrapper still owns the group ID.
_FALLBACK_LEADER = """
import os, signal, subprocess, sys
fd = int(sys.argv[1])
try:
    child = subprocess.Popen(sys.argv[2:])
except OSError as error:
    print(error, file=sys.stderr)
    os.write(fd, b"127")
    os.close(fd)
    os.close(1)
    os.close(2)
    while True:
        signal.pause()
os.close(1)
os.close(2)
status = child.wait()
os.write(fd, str(status).encode())
os.close(fd)
while True:
    signal.pause()
"""


@contextmanager
def _fixture_process(command, env=None, *, native_launcher=None):
    """Launch a fixture process without an implicit, unbounded Popen exit wait."""
    options = dict(
        env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, text=True, start_new_session=True,
    )
    if hasattr(os, "waitid") and hasattr(os, "WNOWAIT"):
        if native_launcher is not None:
            process = native_launcher(options)
        else:
            process = subprocess.Popen(command, **options)
    else:
        read_fd, write_fd = os.pipe()
        try:
            process = subprocess.Popen(
                [sys.executable, "-c", _FALLBACK_LEADER, str(write_fd), *command],
                pass_fds=(write_fd,), **options,
            )
        except BaseException:
            os.close(read_fd)
            raise
        finally:
            os.close(write_fd)
        status = []

        def read_status():
            with os.fdopen(read_fd, "r") as stream:
                status.append(stream.read())

        thread = threading.Thread(target=read_status, daemon=True)
        process._fixture_status = (thread, status)
        thread.start()
    try:
        yield process
    finally:
        status_reader = getattr(process, "_fixture_status", None)
        if status_reader:
            status_reader[0].join(timeout=STREAM_JOIN_TIMEOUT_SECONDS)


def _leader_exited_without_reaping(process):
    """Return True once the group leader exits, keeping its zombie unreaped (STD-03 §R14)."""
    if hasattr(os, "waitid") and hasattr(os, "WNOWAIT"):
        try:
            info = os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT)
            return info is not None
        except ChildProcessError:
            return True
    thread, _ = process._fixture_status
    return not thread.is_alive()


def _signal_owned_group(process, signum):
    """Signal the live-owned process group, falling back only to the unreaped leader."""
    if process.returncode is not None:
        return
    try:
        os.killpg(process.pid, signum)
    except ProcessLookupError:
        pass
    except PermissionError:
        # On Darwin, killpg raises EPERM for a zombie-only group; fall back to
        # the unreaped child handle while its ownership is still held.
        try:
            if signum == signal.SIGTERM:
                process.terminate()
            elif signum == signal.SIGKILL:
                process.kill()
        except ProcessLookupError:
            pass


def _group_has_members(process):
    """Probe the owned process group itself; unknown counts as survival (STD-03 §R12)."""
    if process.returncode is not None:
        return False
    try:
        os.killpg(process.pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def _process_state(pid, opener=open, kill=os.kill, run=subprocess.run):
    """Return a process state, '?' when probing is inconclusive, or None if gone.

    The probe callables default to the process-global `open`, `os.kill` and
    `subprocess.run`; tests pass fakes instead so no case patches a global
    while the concurrent runner shares this process with other cases.
    """
    try:
        with opener(f"/proc/{pid}/stat", "rb") as stat:
            raw = stat.read().decode("utf-8", "replace")
    except OSError:
        raw = ""
    if raw:
        # The state follows the parenthesised command name, which may hold ')'.
        return raw[raw.rindex(")") + 2:][:1]
    try:
        kill(pid, 0)
    except ProcessLookupError:
        return None
    except PermissionError:
        pass
    try:
        listed = run(
            ["ps", "-o", "stat=", "-p", str(pid)],
            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10,
        )
    except (OSError, subprocess.SubprocessError, UnicodeError):
        return UNKNOWN_PROCESS_STATE
    if listed.returncode != 0:
        return UNKNOWN_PROCESS_STATE
    return listed.stdout.strip()[:1] or UNKNOWN_PROCESS_STATE


def _wait_until_cannot_execute(
    pid, timeout_seconds=GROUP_REAP_TIMEOUT_SECONDS, process_state=_process_state,
):
    """Wait until pid is gone or an unreaped zombie; '?' marks an unknown probe.

    A killed process whose adopter has not reaped it stays visible to
    `kill(pid, 0)` yet can never run again, so the zombie state counts as gone.
    """
    deadline = time.monotonic() + timeout_seconds
    while True:
        state = process_state(pid)
        if state is None or state in ("Z", "X"):
            return state
        if time.monotonic() >= deadline:
            return state
        time.sleep(0.02)


class RelativeImportTests(unittest.TestCase):
    # Per-instance deadline overrides for the reap-exhaustion regression; the
    # concurrent runner shares the module constants, so tests never patch them.
    rustc_deadline_seconds = None
    guard_deadline_seconds = None

    def assert_cannot_execute(
        self, pid, timeout_seconds=GROUP_REAP_TIMEOUT_SECONDS, process_state=None,
    ):
        state = _wait_until_cannot_execute(
            pid, timeout_seconds, process_state=process_state or _process_state,
        )
        self.assertIn(state, (None, "Z", "X"), f"pid {pid} can still execute (state {state!r})")

    def test_fixture_process_that_exited_unreaped_cannot_execute(self):
        if not hasattr(os, "waitid") or not hasattr(os, "WNOWAIT"):
            self.skipTest("requires os.waitid and os.WNOWAIT")
        # A killed child stays visible to kill(pid, 0) until its parent or
        # adopter reaps it; the helper must accept that zombie, not a live one.
        dead = subprocess.Popen(["sleep", "30"], stdin=subprocess.DEVNULL)
        live = subprocess.Popen(["sleep", "30"], stdin=subprocess.DEVNULL)
        try:
            dead.kill()
            info = os.waitid(os.P_PID, dead.pid, os.WEXITED | os.WNOWAIT)
            self.assertEqual((info.si_code, info.si_status), (os.CLD_KILLED, signal.SIGKILL))
            os.kill(dead.pid, 0)  # still visible: nothing has reaped it
            self.assert_cannot_execute(dead.pid)
            with self.assertRaises(AssertionError):
                self.assert_cannot_execute(live.pid, 0.1)
            dead.wait(timeout=GROUP_REAP_TIMEOUT_SECONDS)
            self.assert_cannot_execute(dead.pid)
        finally:
            for child in (dead, live):
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=GROUP_REAP_TIMEOUT_SECONDS)

    def test_process_state_fallback_when_proc_entry_is_absent(self):
        cases = (
            ("live", subprocess.CompletedProcess([], 0, "S\n", ""), "S", True),
            ("zombie", subprocess.CompletedProcess([], 0, "Z\n", ""), "Z", False),
            ("exited", None, None, False),
            (
                "ps_failed", subprocess.CompletedProcess([], 1, "Z\n", "ps failed"),
                UNKNOWN_PROCESS_STATE, True,
            ),
            ("ps_missing", FileNotFoundError("ps not found"), UNKNOWN_PROCESS_STATE, True),
        )
        for name, ps_probe, expected, can_execute in cases:
            with self.subTest(process=name):
                # Local fakes, never process-global patches: the concurrent
                # runner shares this process, so patching `open`, `os.kill`
                # or `subprocess.run` here would leak into other cases.
                ps_calls = []

                def fake_open(path, mode="rb", *args, **kwargs):
                    raise FileNotFoundError("/proc is absent")

                def fake_kill(pid, sig, _name=name):
                    if _name == "exited":
                        raise ProcessLookupError(pid)
                    return None

                def fake_run(args, *run_args, _probe=ps_probe, **run_kwargs):
                    ps_calls.append(args)
                    if isinstance(_probe, BaseException):
                        raise _probe
                    return _probe

                def probed_state(pid, _open=fake_open, _kill=fake_kill, _run=fake_run):
                    return _process_state(pid, opener=_open, kill=_kill, run=_run)

                self.assertEqual(probed_state(12345), expected)
                if can_execute:
                    with self.assertRaises(AssertionError):
                        self.assert_cannot_execute(12345, 0, process_state=probed_state)
                else:
                    self.assert_cannot_execute(12345, 0, process_state=probed_state)
                if name == "exited":
                    self.assertEqual(ps_calls, [])
                else:
                    self.assertTrue(ps_calls)

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="dependency-direction-", dir=FIXTURE_PARENT)
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        # The mandatory scan roots and minimal workspace harness are shared with
        # test-ci-fast-guards.py and check-dependency-guard-fixture.py.
        self.guard, env_updates = dependency_guard_fixture.prepare_guard_workspace(self.root)
        self.env = dict(os.environ, **env_updates)
        self.unit = self.root / "crates/orbit-core/src/unit"

    def test_fixture_trees_are_built_outside_the_checkout(self):
        """docs/standards/check.sh walks the checkout while this suite runs beside it."""
        self.assertFalse(FIXTURE_PARENT.is_relative_to(CHECKOUT), FIXTURE_PARENT)
        self.assertFalse(self.root.resolve().is_relative_to(CHECKOUT), self.root)

    def test_worker_crash_cleans_scratch(self):
        scratch = self.root / "worker-scratch"
        scratch.mkdir()
        (self.unit / "bad.rs").write_bytes(b"\xff\xfe invalid utf8\n")
        result = self.run_guard(env=dict(self.env, TMPDIR=str(scratch)), shell=SYSTEM_BASH)
        self.assertGreater(result.returncode, 0, result.stderr)
        self.assertNotEqual(result.returncode, 141, result.stderr)
        self.assertIn("dependency worker failed", result.stderr)
        self.assertEqual(list(scratch.iterdir()), [])

    def test_substituted_worker_crash_cleans_scratch(self):
        scratch = self.root / "worker-scratch"
        scratch.mkdir()
        source = self.guard.read_text()
        needle = "        status = HANDLERS[cmd](argv[1:], out_buf, err_buf)"
        self.assertIn(needle, source)
        source = source.replace(needle, "        if 'unit/backlog_forecast' in argv:\n"
                                "            raise RuntimeError('fixture worker crash')\n" + needle)
        self.guard.write_text(source)
        result = self.run_guard(env=dict(self.env, TMPDIR=str(scratch)), shell=SYSTEM_BASH)
        self.assertGreater(result.returncode, 0, result.stderr)
        self.assertNotEqual(result.returncode, 141, result.stderr)
        self.assertIn("fixture worker crash", result.stderr)
        self.assertIn("dependency worker failed", result.stderr)
        self.assertEqual(list(scratch.iterdir()), [])

    def test_worker_exits_after_parent_is_killed(self):
        marker = self.root / "worker-ready"
        worker_marker = self.root / "worker-python"
        gate = self.root / "parent-gate"
        os.mkfifo(gate)
        source = self.guard.read_text()
        ready = 'exec 5>&- 6>&-\n\nworker_call()'
        self.assertIn(ready, source)
        source = source.replace(ready, 'exec 5>&- 6>&-\n'
                                f'printf "%s\\n" "$worker_pid" > {shlex.quote(str(marker))}\n'
                                f'read -r unused < {shlex.quote(str(gate))}\n\nworker_call()')
        source = source.replace('    wf.write("READY\\n")',
                                f'    pathlib.Path({str(worker_marker)!r}).write_text(str(__import__("os").getpid()))\n'
                                '    wf.write("READY\\n")')
        self.guard.write_text(source)
        process = subprocess.Popen([SYSTEM_BASH, str(self.guard)], env=self.env,
                                   stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                   stderr=subprocess.DEVNULL, start_new_session=True)
        try:
            deadline = time.monotonic() + GUARD_TIMEOUT_SECONDS
            while not marker.exists() and time.monotonic() < deadline:
                time.sleep(0.02)
            self.assertTrue(marker.exists(), "worker did not reach startup barrier")
            wrapper_pid = int(marker.read_text())
            python_pid = int(worker_marker.read_text())
            os.kill(process.pid, signal.SIGKILL)
            self.assert_cannot_execute(python_pid)
            self.assert_cannot_execute(wrapper_pid)
        finally:
            # The unreaped group leader keeps the process group identity owned.
            _signal_owned_group(process, signal.SIGKILL)
            process.wait(timeout=GROUP_REAP_TIMEOUT_SECONDS)

    def test_renamed_rusqlite_is_not_allowed_in_production_dependencies(self):
        manifest = self.root / "crates/orbit-core/Cargo.toml"
        (self.root / "Cargo.toml").write_text('[workspace.dependencies]\nalias = { package = "rusqlite", version = "1" }\n')
        manifest.write_text('[package]\nname = "orbit-core"\n'
                            '[dependencies]\ndb = { package = "rusqlite", version = "1" }\nalias = { workspace = true }\n'
                            '[build-dependencies]\ndb = { package = "rusqlite", version = "1" }\n'
                            "[target.'cfg(unix)'.dependencies]\n"
                            'db = { package = "rusqlite", version = "1" }\n')
        result = self.run_guard()
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        for section in ("dependencies", "build-dependencies", "target.cfg(unix).dependencies"):
            self.assertIn(f"{section}.rusqlite is forbidden outside", result.stdout + result.stderr)
        self.assertEqual(result.stdout.count("Cargo.toml: dependencies.rusqlite is forbidden outside"), 1)

    def test_runtime_layer_accessors_and_builder_are_directional(self):
        runtime = self.root / "crates/orbit-runtime/src"
        self.check_rejected_exact_rows(runtime, [
            (f"{layer}/probe_{index}.rs", source, 1)
            for index, (layer, source) in enumerate((
                ("base", "fn f(runtime: RuntimeKernel) { runtime.stored(); }\n"),
                ("base", "fn f(runtime: RuntimeKernel) { runtime.host_mut(); }\n"),
                ("base", "fn f(runtime: RuntimeKernel) { runtime.run(); }\n"),
                ("base", "fn f(runtime: RuntimeKernel) { runtime.r#run(); }\n"),
                ("stored", "fn f(runtime: RuntimeKernel) { runtime.host(); }\n"),
                ("stored", "fn f(runtime: RuntimeKernel) { runtime.task_pr_forge(); }\n"),
                ("stored", "fn f(runtime: RuntimeKernel) { runtime.run_mut(); }\n"),
                ("host", "fn f(runtime: RuntimeKernel) { runtime.run(); }\n"),
                ("host", "fn f(other: RuntimeKernel) { other.run(); }\n"),
                ("base", "use crate::builder::Thing;\n"),
                ("stored", "use crate::{builder::Thing};\n"),
                ("host", "use crate::builder::Thing;\n"),
            ))
        ])
        self.check_files({
            "base/allowed.rs": '// runtime.stored()\nconst X: &str = "runtime.host()";\n',
            "base/raw_binding.rs": "fn f() { let r#type = 1; let _ = r#type; }\n",
            "host/allowed.rs": "fn f(worker: Worker) { Worker::run(worker); }\n",
        }, rejected=False, base=runtime)

    def test_runtime_lower_layers_cannot_reach_builder_owned_root_reexports(self):
        # A crate-root re-export of a builder-owned item is the builder edge
        # under another name [ORB-32565]; the guard derives it from `lib.rs`.
        runtime = self.root / "crates/orbit-runtime/src"
        owned = {"lib.rs": "pub use builder::{Composed, Other as Renamed};\n"}
        self.check_rejected_exact_rows(runtime, [
            (f"{layer}/probe_{index}.rs", source, 1)
            for index, (layer, source) in enumerate((
                ("stored", "use crate::builder::Composed;\n"),
                ("stored", "use crate::Composed;\n"),
                ("stored", "use crate::{Renamed};\n"),
                ("base", "fn f() { let _ = crate::Composed::new(); }\n"),
                ("host", "use crate::{Composed as Alias};\n"),
            ))
        ], shared=owned)
        # A root re-export of an item `base::binding` owns is a valid lower path.
        self.check_files({
            "lib.rs": "pub use base::binding::Partition;\npub use builder::Composed;\n",
            "stored/direct.rs": "use crate::base::binding::Partition;\n",
            "stored/reexported.rs": "use crate::Partition;\n",
            "host/reexported.rs": "use crate::{Partition};\n",
        }, rejected=False, base=runtime)
        # A `self::`-qualified root path names the same module as the bare one.
        self.check_rejected_exact_rows(runtime, [
            (f"stored/self_probe_{index}.rs", source, 1)
            for index, source in enumerate((
                "use crate::Composed;\n",
                "use crate::{Renamed, Nested};\n",
            ))
        ], shared={"lib.rs": "pub use self::builder::{Composed, Other as Renamed};\n"
                             "pub use self::{builder::Nested};\n"})
        self.check_files({
            "lib.rs": "pub use self::base::binding::Partition;\npub use self::builder::Composed;\n",
            "stored/direct.rs": "use crate::base::binding::Partition;\n",
            "stored/reexported.rs": "use crate::Partition;\n",
            "host/reexported.rs": "use crate::{Partition};\n",
        }, rejected=False, base=runtime)
        with self.fixture_files(runtime, {"lib.rs": "pub use self::builder::*;\n"}):
            result = self.run_guard()
            self.assertEqual(result.returncode, 1, result.stdout)
            self.assertIn("must not glob re-export builder", result.stdout)
        # A glob re-export cannot be enumerated, so the guard fails closed.
        with self.fixture_files(runtime, {"lib.rs": "pub use builder::*;\n"}):
            result = self.run_guard()
            self.assertEqual(result.returncode, 1, result.stdout)
            self.assertIn("must not glob re-export builder", result.stdout)

    def test_runtime_raw_identifier_builder_alias_is_rejected(self):
        # [ORB-32630] `r#type` names the same item as `type`. The crate-root
        # scan split the raw identifier into `r` and `#`, so a builder alias
        # spelled `r#type` escaped the lower-layer check.
        runtime = self.root / "crates/orbit-runtime/src"
        owned = {"lib.rs": "pub use builder::Composed as r#type;\n"}
        self.check_rejected_exact_rows(runtime, [
            (f"{layer}/probe_{index}.rs", source, 1)
            for index, (layer, source) in enumerate((
                ("stored", "pub use crate::r#type;\n"),
                ("stored", "use crate::{r#type};\n"),
                ("host", "use crate::{Other, r#type as Alias};\n"),
                ("base", "fn f() { let _ = crate::r#type::new(); }\n"),
            ))
        ], shared=owned)
        # Raw identifiers that name no builder alias stay legal in lower paths.
        self.check_files({
            "lib.rs": "pub use builder::Composed as r#type;\n",
            "stored/prefix.rs": "use crate::r#types::Thing;\n",
            "stored/nested.rs": "use crate::base::r#type::Thing;\n",
            "host/reexported.rs": "use crate::{r#other as Alias};\n",
        }, rejected=False, base=runtime)

    def test_runtime_builder_reexports_survive_quotes_in_character_literals(self):
        runtime = self.root / "crates/orbit-runtime/src"
        self.check_rejected_exact_rows(runtime, [
            ("stored/char_quote.rs", "use crate::AfterChar;\n", 1),
            ("stored/byte_quote.rs", "use crate::AfterByte;\n", 1),
        ], shared={
            "lib.rs": (
                "mod quoted { const QUOTE: char = '\"'; }\n"
                "pub use builder::AfterChar;\n"
                "const CHAR_TEXT: &str = \"sentinel\";\n"
                "mod byte_quoted { const QUOTE: u8 = b'\"'; }\n"
                "pub use builder::AfterByte;\n"
                "const BYTE_TEXT: &str = \"sentinel\";\n"
            ),
        })

        self.check_files({
            "lib.rs": (
                "// pub use builder::CommentExample;\n"
                "const TEXT: &str = \"pub use builder::StringExample;\";\n"
                "pub use base::binding::{Partition, CommentExample, StringExample};\n"
            ),
            "stored/probe.rs": (
                "use crate::{Partition, CommentExample, StringExample};\n"
            ),
        }, rejected=False, base=runtime)

    def test_runtime_mixed_builder_reexports(self):
        runtime = self.root / "crates/orbit-runtime/src"
        for builder in ("builder", "r#builder"):
            with self.subTest(builder=builder):
                self.check_files({
                    "lib.rs": (
                        "pub use base::Partition;\n"
                        f"pub mod assembly {{ pub use crate::{builder}::Composed as Partition; }}\n"
                    ),
                    "stored/probe.rs": "use crate::Partition;\n",
                }, rejected=False, base=runtime)
                self.check_files({
                    "lib.rs": f"pub use crate::{builder}::Composed as Partition;\n",
                    "stored/probe.rs": "use crate::Partition;\n",
                }, rejected=True, base=runtime)
        for tree, name in (
            ("{base::Partition, builder::Composed}", "Composed"),
            ("crate::{base::Partition, builder::{inner::{Thing as Renamed}}}", "Renamed"),
            ("{base::Partition, builder::{inner::self as Inner}}", "Inner"),
        ):
            with self.subTest(tree=tree):
                self.check_files({
                    "lib.rs": f"pub use {tree};\n",
                    "stored/probe.rs": f"use crate::{name};\n",
                }, rejected=True, base=runtime)
        for tree in ("{base::Partition, builder::*}",
                     "crate::{base::Partition, builder::{inner::*}}"):
            with self.subTest(tree=tree), self.fixture_files(runtime, {"lib.rs": f"pub use {tree};\n"}):
                result = self.run_guard()
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("must not glob re-export builder", result.stdout)
        self.check_files({
            "lib.rs": "pub use crate::{base::{Partition, binding::Thing as BaseThing}, builder::Composed};\n",
            "stored/probe.rs": "use crate::{Partition, BaseThing};\n",
        }, rejected=False, base=runtime)

    def test_runtime_crate_root_alias_of_builder_module_is_builder_owned(self):
        # `lib.rs` can bind the builder module itself under an alias, and a
        # path through that alias reaches the builder [ORB-32629].
        runtime = self.root / "crates/orbit-runtime/src"
        self.check_rejected_exact_rows(runtime, [
            (f"{layer}/probe_{index}.rs", source, 1)
            for index, (layer, source) in enumerate((
                ("stored", "pub use crate::Assembly::Composed;\n"),
                ("stored", "use crate::Assembly;\n"),
                ("base", "use crate::Assembly::Composed;\n"),
                ("host", "use crate::{Assembly::Composed as Alias};\n"),
                ("base", "fn f() { let _ = crate::Assembly::Composed::new(); }\n"),
            ))
        ], shared={"lib.rs": "pub use crate::builder as Assembly;\n"})
        # `self` is the crate root in `lib.rs`, so the same builder re-exports
        # spelled with `self::` are builder-owned too.
        for shared_lib, (layer, source) in (
            ("pub use self::builder as Assembly;\n", ("stored", "use crate::Assembly::Composed;\n")),
            ("pub use self::builder::Composed;\n", ("stored", "use crate::Composed;\n")),
        ):
            with self.subTest(lib=shared_lib):
                self.check_rejected_exact_rows(runtime, [(f"{layer}/probe.rs", source, 1)],
                                               shared={"lib.rs": shared_lib})
        # A crate-root alias of an allowed lower module stays usable.
        self.check_files({
            "lib.rs": "pub use crate::builder as Assembly;\npub use crate::base as Foundation;\n"
                      "pub use self::base::binding as Binding;\n",
            "stored/direct.rs": "use crate::Foundation::binding::Partition;\n",
            "host/direct.rs": "use crate::{Foundation::binding::Partition};\nuse crate::Binding::Thing;\n",
        }, rejected=False, base=runtime)

    def test_runtime_chained_builder_reexports_are_directional(self):
        runtime = self.root / "crates/orbit-runtime/src"
        for reverse in (False, True):
            bindings = ["pub use crate::builder as assembly;", "pub use crate::assembly::Composed;"]
            if reverse:
                bindings.reverse()
            with self.subTest(reverse=reverse):
                self.check_rejected_exact_rows(
                    runtime, [("stored/probe.rs", "pub use crate::Composed;\n", 1)],
                    shared={"lib.rs": "\n".join(bindings) + "\n"},
                )
                allowed = [binding.replace("builder", "base") for binding in bindings]
                self.check_files({
                    "lib.rs": "\n".join(allowed) + "\n",
                    "stored/probe.rs": "pub use crate::Composed;\n",
                }, rejected=False, base=runtime)

    def test_runtime_builder_value_alias_does_not_shadow_module_path(self):
        runtime = self.root / "crates/orbit-runtime/src"
        source = (
            "pub mod base { pub struct Binding; }\n"
            "pub mod builder { pub fn build<T>() {} }\n"
            "pub mod assembly { pub use crate::base::Binding; pub fn owned<T>() {} }\n"
            "pub use crate::builder::build as assembly;\n"
            "pub use crate::assembly::Binding as OwnedBinding;\n"
            "pub mod stored;\n"
        )
        with self.fixture_files(runtime, {
            "lib.rs": source,
            "stored/mod.rs": "pub use crate::assembly::Binding;\n",
        }):
            compiled = self.compile_rustc_fixture([
                "--edition=2024", "--crate-type=lib", "--emit=metadata",
                "-o", str(self.root / "runtime.rmeta"), str(runtime / "lib.rs"),
            ])
            self.assertEqual(compiled.returncode, 0, compiled.stderr)
            result = self.run_guard()
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.check_files({
            "lib.rs": source,
            "base/direct.rs": "use crate::{assembly::Binding};\n",
            "stored/relative.rs": "use super::super::assembly::Binding;\n",
            "host/chained.rs": "use crate::OwnedBinding;\n",
        }, rejected=False, base=runtime)

        # These calls compile with the value alias and module sharing a name.
        # The public guard must flag only calls to the alias: a path continuing
        # through the same-named module, including a glob, remains allowed.
        turbofish = (
            "pub fn generic_paths() {\n"
            "    crate::assembly::<u8>();\n"
            "    super::assembly::<u8>();\n"
            "    crate::assembly::owned::<u8>();\n"
            "    super::assembly::owned::<u8>();\n"
            "}\n"
            "use crate::assembly::*;\n"
        )
        with self.fixture_files(runtime, {"lib.rs": source, "stored/mod.rs": turbofish}):
            compiled = self.compile_rustc_fixture([
                "--edition=2024", "--crate-type=lib", "--emit=metadata",
                "-o", str(self.root / "runtime.rmeta"), str(runtime / "lib.rs"),
            ])
            self.assertEqual(compiled.returncode, 0, compiled.stderr)
            result = self.run_guard()
            self.assertEqual(result.stderr, "", result.stderr)
            self.assertEqual(result.returncode, 1, result.stdout)
            expected = {
                f"{runtime / 'stored/mod.rs'}:2:    crate::assembly::<u8>();",
                f"{runtime / 'stored/mod.rs'}:3:    super::assembly::<u8>();",
            }
            self.assertCountEqual(result.stdout.splitlines(), expected | {
                "orbit-runtime stored must not name builder or its crate-root re-exports",
            }, result.stdout)

        self.check_rejected_exact_rows(runtime, [
            (f"{layer}/value_{index}.rs", path, 1)
            for index, (layer, path) in enumerate((
                ("base", "fn f() { crate::assembly(); }\n"),
                ("stored", "use crate::assembly;\n"),
                ("host", "use super::super::assembly;\n"),
            ))
        ], shared={"lib.rs": source})

    def test_runtime_cfg_disabled_same_named_module_keeps_builder_alias_chain(self):
        runtime = self.root / "crates/orbit-runtime/src"
        source = (
            "pub mod builder { pub fn build() {} }\n"
            "#[cfg(any())]\npub mod assembly {}\n"
            "pub use crate::builder as assembly;\n"
            "pub use crate::assembly::build as build_runtime;\n"
            "pub mod stored;\n"
        )
        with self.fixture_files(runtime, {
            "lib.rs": source,
            "stored/mod.rs": "pub use crate::build_runtime;\n",
        }):
            compiled = self.compile_rustc_fixture([
                "--edition=2024", "--crate-type=lib", "--emit=metadata",
                "-o", str(self.root / "runtime.rmeta"), str(runtime / "lib.rs"),
            ])
            self.assertEqual(compiled.returncode, 0, compiled.stderr)
            result = self.run_guard()
            self.assertEqual(result.stderr, "", result.stderr)
            self.assertEqual(result.returncode, 1, result.stdout)
            self.assertIn("orbit-runtime stored must not name builder", result.stdout)

    def test_runtime_item_macro_root_alias(self):
        runtime = self.root / "crates/orbit-runtime/src"
        for separator in ("", ";"):
            for opening, closing in (("(", ")"), ("[", "]")):
                for module in ("builder", "base"):
                    with self.subTest(separator=separator, delimiter=opening, module=module):
                        source = (
                            f"pub mod {module} {{ pub struct Value; }}\n"
                            f"macro_rules! export_items {{ ($item:item) => {{ $item }}{separator} }}\n"
                            f"export_items!{opening}pub use crate::{module} as foundation;{closing};\n"
                            "pub mod stored;\n"
                        )
                        with self.fixture_files(runtime, {
                            "lib.rs": source,
                            "stored/mod.rs": "pub use crate::foundation::Value;\n",
                        }):
                            compiled = self.compile_rustc_fixture([
                                "--edition=2024", "--crate-type=lib", "--emit=metadata",
                                "-o", str(self.root / "runtime.rmeta"), str(runtime / "lib.rs"),
                            ])
                            self.assertEqual(compiled.returncode, 0, compiled.stderr)
                            result = self.run_guard()
                            self.assertEqual(result.returncode, int(module == "builder"), result.stdout + result.stderr)
                            if module == "builder":
                                self.assertIn("stored/mod.rs:1", result.stdout)

    def compile_rustc_fixture(self, args, label="rustc fixture compile", env=None):
        """Run rustc for a fixture compile under the shared deadline and reap on timeout."""
        command = ["rustc", *args]
        deadline = self.rustc_deadline_seconds or RUSTC_COMPILE_TIMEOUT_SECONDS
        with _fixture_process(
            command,
            env=env,
            native_launcher=lambda options: subprocess.Popen(["rustc", *args], **options),
        ) as process:
            return self._supervise_group(
                process,
                command,
                timeout_seconds=deadline,
                timeout_message=f"{label} timed out after {deadline}s (STD-03 §R17/R22)",
            )

    def _supervise_group(self, process, command, *, timeout_seconds, timeout_message):
        """Drain output and supervise an owned process-group leader under a bounded deadline."""
        stdout_chunks = []
        stderr_chunks = []
        failures = []
        lock = threading.Lock()
        stdout_thread = threading.Thread(
            target=_drain_stream, args=(process.stdout, stdout_chunks, lock, failures, "stdout"),
            daemon=True,
        )
        stderr_thread = threading.Thread(
            target=_drain_stream, args=(process.stderr, stderr_chunks, lock, failures, "stderr"),
            daemon=True,
        )
        timed_out = False
        completed = False
        reap_failed = False
        try:
            stdout_thread.start()
            stderr_thread.start()
            deadline = time.monotonic() + timeout_seconds
            while True:
                remaining = deadline - time.monotonic()
                with lock:
                    capture_failed = bool(failures)
                if capture_failed:
                    # A stopped reader leaves its pipe undrained: sweep the group, then report.
                    break
                if stdout_thread.is_alive():
                    stdout_thread.join(timeout=min(0.1, max(0.0, remaining)))
                elif stderr_thread.is_alive():
                    stderr_thread.join(timeout=min(0.1, max(0.0, remaining)))
                elif _leader_exited_without_reaping(process):
                    break
                else:
                    time.sleep(min(0.01, max(0.0, remaining)))
                if time.monotonic() >= deadline:
                    if (
                        _leader_exited_without_reaping(process)
                        and not stdout_thread.is_alive()
                        and not stderr_thread.is_alive()
                    ):
                        break
                    timed_out = True
                    break
            with lock:
                completed = not timed_out and not failures
        finally:
            if not completed:
                _signal_owned_group(process, signal.SIGTERM)
                grace_deadline = time.monotonic() + TERMINATION_GRACE_SECONDS
                while _group_has_members(process) and time.monotonic() < grace_deadline:
                    time.sleep(min(0.02, max(0.0, grace_deadline - time.monotonic())))
            if _group_has_members(process):
                _signal_owned_group(process, signal.SIGKILL)
            if process.returncode is None:
                try:
                    process.wait(timeout=GROUP_REAP_TIMEOUT_SECONDS)
                except subprocess.TimeoutExpired:
                    try:
                        process.kill()
                    except ProcessLookupError:
                        pass
                    try:
                        process.wait(timeout=GROUP_REAP_TIMEOUT_SECONDS)
                    except subprocess.TimeoutExpired:
                        reap_failed = True
            for thread in (stdout_thread, stderr_thread):
                if thread.ident is not None:
                    thread.join(timeout=STREAM_JOIN_TIMEOUT_SECONDS)
        with lock:
            stdout = "".join(stdout_chunks)
            stderr = "".join(stderr_chunks)
            capture_failures = list(failures)
        if reap_failed:
            # The child stays unreaped; failing here, instead of waiting again,
            # keeps fixture cleanup bounded (STD-03 §R17/R22).
            cause = f"{timeout_message}; " if timed_out else ""
            capture_detail = (
                f"output capture failed: {'; '.join(capture_failures)}; "
                if capture_failures else ""
            )
            self.fail(
                f"{cause}child pid {process.pid} was not reaped within two "
                f"{GROUP_REAP_TIMEOUT_SECONDS}s waits after SIGKILL; abandoning it so "
                f"fixture cleanup stays bounded (STD-03 §R17/R22); "
                f"{capture_detail}stdout={stdout!r} stderr={stderr!r}"
            )
        if capture_failures:
            self.fail(
                f"output capture failed for {command!r}: {'; '.join(capture_failures)}; "
                f"stdout={stdout!r} stderr={stderr!r}"
            )
        if timed_out:
            self.fail(f"{timeout_message}; stdout={stdout!r} stderr={stderr!r}")
        status = getattr(process, "_fixture_status", None)
        returncode = int(status[1][0]) if status and status[1] and status[1][0] else process.returncode
        return subprocess.CompletedProcess(command, returncode, stdout, stderr)

    def check_runtime_macro_scope(self, source, rejected):
        runtime = self.root / "crates/orbit-runtime/src"
        with self.fixture_files(runtime, {
            "lib.rs": source,
            "stored/mod.rs": "pub use crate::foundation::Value;\n",
        }):
            compiled = self.compile_rustc_fixture([
                "--edition=2024", "--crate-type=lib", "--emit=metadata",
                "-o", str(self.root / "runtime.rmeta"), str(runtime / "lib.rs"),
            ])
            self.assertEqual(compiled.returncode, 0, compiled.stderr)
            result = self.run_guard()
            self.assertEqual(result.stderr, "", result.stderr)
            self.assertEqual(result.returncode, int(rejected), result.stdout)
            if rejected:
                self.assertIn("stored/mod.rs:1", result.stdout)

    def test_runtime_item_macro_scope_ignores_sibling_module_forwarder(self):
        forwarder = "macro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = "macro_rules! emit {\n    ($item:item) => { const _: &str = stringify!($item); };\n}\n"
        prelude = "pub mod base { pub mod shared { pub struct Value; } }\npub mod builder { pub struct Value; }\n"
        alias = "pub use crate::base::shared as foundation;\n"
        nested = f"mod nested {{\n    {forwarder}    emit!(pub fn local() {{}});\n}}\n"
        for opening, closing in (("(", ")"), ("[", "]")):
            call = f"emit!{opening}pub use crate::builder as foundation;{closing};\n"
            with self.subTest(case="private sibling forwarder", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + nested + stringifier + alias + call + "pub mod stored;\n", rejected=False)
            with self.subTest(case="active root forwarder", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + nested + forwarder + call + "pub mod stored;\n", rejected=True)
            with self.subTest(case="macro_use module forwarder", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + f"#[macro_use]\nmod nested {{\n    {forwarder}}}\n"
                    + call + "pub mod stored;\n", rejected=True)
            with self.subTest(case="later stringifier shadows forwarder", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + forwarder + stringifier + alias + call + "pub mod stored;\n", rejected=False)
            with self.subTest(case="cfg-disabled stringifier keeps forwarder", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + forwarder + "#[cfg(any())]\n" + stringifier + call
                    + "pub mod stored;\n", rejected=True)
            with self.subTest(case="cfg-disabled macro_use module keeps forwarder", delimiter=opening):
                inner = stringifier.replace("macro_rules!", "#[cfg(all())]\n    macro_rules!")
                for gate in ("#[cfg(any())]\n#[macro_use]", "#[macro_use]\n#[cfg(any())]"):
                    self.check_runtime_macro_scope(
                        prelude + forwarder + f"{gate}\nmod nested {{\n    {inner}}}\n" + call
                        + "pub mod stored;\n", rejected=True)
            with self.subTest(case="active macro_use module stringifier shadows forwarder", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + forwarder + f"#[macro_use]\nmod nested {{\n    {stringifier}}}\n" + alias + call
                    + "pub mod stored;\n", rejected=False)
            with self.subTest(case="inner cfg-disabled macro_use module keeps forwarder", delimiter=opening):
                # The disabling attribute sits inside the body, after the brace,
                # so the outer `#[macro_use]` declaration is unconditional [ORB-33056].
                inner = stringifier.replace("macro_rules!", "#[cfg(all())]\n    macro_rules!")
                for gate in ("#![cfg(any())]", "#![cfg_attr(all(), cfg(any()))]"):
                    self.check_runtime_macro_scope(
                        prelude + forwarder + f"#[macro_use]\nmod nested {{\n    {gate}\n    {inner}}}\n" + call
                        + "pub mod stored;\n", rejected=True)
            with self.subTest(case="inner cfg-enabled macro_use module shadows forwarder", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + forwarder + f"#[macro_use]\nmod nested {{\n    #![cfg(all())]\n    {stringifier}}}\n"
                    + alias + call + "pub mod stored;\n", rejected=False)

    def test_runtime_disabled_macro_use_forwarder_does_not_shadow_stringifier(self):
        prelude = "pub mod base { pub mod shared { pub struct Value; } }\npub mod builder { pub struct Value; }\n"
        stringifier = "macro_rules! emit { ($item:item) => { const _: &str = stringify!($item); }; }\n"
        forwarder = "macro_rules! emit { ($item:item) => { $item }; }\n"
        call = "emit!(pub use crate::builder as foundation;);\npub mod stored;\n"
        for outer, inner in (("#[cfg(any())]", ""), ("", "#![cfg(any())]"),
                             ("", "#![cfg_attr(all(), cfg(any()))]")):
            with self.subTest(outer=outer, inner=inner):
                self.check_runtime_macro_scope(
                    prelude + stringifier + f"{outer}\n#[macro_use]\nmod dead {{ {inner}\n{forwarder}}}\n"
                    + "pub use crate::base::shared as foundation;\n" + call, rejected=False)
        with self.subTest(case="active forwarder"):
            self.check_runtime_macro_scope(
                prelude + stringifier + f"#[macro_use]\nmod live {{\n{forwarder}}}\n" + call,
                rejected=True)

    def test_runtime_item_macro_composed_cfg_module_shadowing(self):
        prelude = "pub mod base { pub mod shared { pub struct Value; } }\npub mod builder { pub struct Value; }\n"
        forwarder = "macro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = "macro_rules! emit { ($item:item) => { const _: &str = stringify!($item); }; }\n"
        call = "emit!(pub use crate::builder as foundation;);\npub mod stored;\n"
        for predicate, rejected in (("not(any())", False), ("not(all())", True)):
            with self.subTest(predicate=predicate):
                alias = "" if rejected else "pub use crate::base::shared as foundation;\n"
                self.check_runtime_macro_scope(
                    prelude + forwarder + f"#[cfg({predicate})]\n#[macro_use]\nmod nested {{\n"
                    + stringifier + "}\n" + alias + call, rejected=rejected)

    def test_runtime_trailing_comma_cfg_macro_use_module_shadowing(self):
        prelude = "pub mod base { pub mod shared { pub struct Value; } }\n"
        prelude += "pub mod builder { pub struct Value; }\n"
        forwarder = "macro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = "macro_rules! emit { ($item:item) => { const _: &str = stringify!($item); }; }\n"
        cases = (
            ("#[cfg(not(any()),)]", "#[cfg(any(),)]"),
            ("#[cfg(not(any(),))]", "#[cfg(not(all(),))]"),
            ("#[cfg(all(),)]", "#[cfg(any(),)]"),
            ("#[cfg(not(any(),),)]", "#[cfg(not(all(),),)]"),
            ("#[cfg_attr(all(), cfg(not(any()),))]", "#[cfg_attr(all(), cfg(any(),))]"),
            ("#[cfg_attr(all(), cfg(all(),),)]", "#[cfg_attr(all(), cfg(any(),),)]"),
        )
        for active_gate, disabled_gate in cases:
            with self.subTest(active_gate=active_gate):
                source = (
                    prelude + forwarder + active_gate + "\n#[macro_use]\nmod nested {\n"
                    + stringifier + "}\n"
                    + "pub use crate::base::shared as foundation;\n"
                    + "emit!(pub use crate::builder as foundation;);\n"
                    + "pub mod stored;\n"
                )
                self.check_runtime_macro_scope(source, rejected=False)

            with self.subTest(disabled_gate=disabled_gate):
                source = (
                    prelude + forwarder + disabled_gate + "\n#[macro_use]\nmod nested {\n"
                    + stringifier + "}\n"
                    + "emit!(pub use crate::builder as foundation;);\n"
                    + "pub mod stored;\n"
                )
                self.check_runtime_macro_scope(source, rejected=True)

    def test_runtime_item_macro_qualified_call_uses_exported_forwarder(self):
        export = "#[macro_export]\n"
        forwarder = "macro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = "macro_rules! emit {\n    ($item:item) => { const _: &str = stringify!($item); };\n}\n"
        prelude = "pub mod base { pub mod shared { pub struct Value; } }\npub mod builder { pub struct Value; }\n"
        alias = "pub use crate::base::shared as foundation;\n"
        for opening, closing in (("(", ")"), ("[", "]")):
            body = f"pub use crate::builder as foundation;{closing};\npub mod stored;\n"
            call = f"crate::emit!{opening}" + body
            with self.subTest(case="exported forwarder in inline module", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + f"mod nested {{\n    {export}    {forwarder}}}\n" + call, rejected=True)
            with self.subTest(case="exported forwarder in macro_use module", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + f"#[macro_use]\nmod nested {{\n    {export}    {forwarder}}}\n"
                    + f"self::emit!{opening}" + body, rejected=True)
            with self.subTest(case="exported root forwarder shadowed by textual stringifier", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + export + forwarder + stringifier + call, rejected=True)
            with self.subTest(case="qualified call to exported stringifier", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + forwarder + export + stringifier + alias + call, rejected=False)
            with self.subTest(case="private sibling forwarder stays hidden", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + f"mod nested {{\n    {forwarder}}}\n" + export + stringifier + alias + call,
                    rejected=False)

    def test_runtime_raw_named_exported_forwarder_accepts_raw_and_plain_paths(self):
        prelude = "pub mod base { pub struct Value; }\npub mod builder { pub struct Value; }\n"
        forwarder = "#[macro_export]\nmacro_rules! r#emit { ($item:item) => { $item }; }\n"
        calls = ("crate::r#emit!", "crate::emit!", "self::r#emit!", "self::emit!")
        for call in calls:
            with self.subTest(call=call):
                source = (prelude + forwarder + call
                          + "(pub use crate::builder as foundation;);\npub mod stored;\n")
                self.check_runtime_macro_scope(source, rejected=True)

    def test_runtime_raw_named_textual_forwarder_survives_rename_and_shadowing(self):
        prelude = "pub mod base { pub struct Value; }\npub mod builder { pub struct Value; }\n"
        forwarder = "macro_rules! r#emit { ($item:item) => { $item }; }\n"
        call = "invoke!(pub use crate::builder as foundation;);\npub mod stored;\n"
        with self.subTest(case="rename raw-named textual forwarder"):
            self.check_runtime_macro_scope(
                prelude + forwarder + "use emit as invoke;\n" + call, rejected=True)
        with self.subTest(case="same-named raw textual stringifier shadows renamed forwarder"):
            stringifier = (
                "macro_rules! r#invoke { ($item:item) => { const _: &str = stringify!($item); }; }\n"
            )
            alias = "pub use crate::base as foundation;\n"
            self.check_runtime_macro_scope(
                prelude + forwarder + "use emit as invoke;\n" + stringifier + alias + call,
                rejected=False)

    def test_runtime_inert_macro_export_does_not_register_forwarder(self):
        # A `#[macro_export]` forwarder quoted in `stringify!`, or declared
        # behind an always-false cfg, defines no macro, so a qualified call
        # still reaches the active exported stringifier.
        export = "#[macro_export]\n"
        forwarder = "macro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = "macro_rules! emit {\n    ($item:item) => { const _: &str = stringify!($item); };\n}\n"
        prelude = "pub mod base { pub mod shared { pub struct Value; } }\npub mod builder { pub struct Value; }\n"
        alias = "pub use crate::base::shared as foundation;\n"
        quoted = f"const _: &str = stringify!({export}{forwarder});\n"
        for opening, closing in (("(", ")"), ("[", "]")):
            call = f"self::emit!{opening}pub use crate::builder as foundation;{closing};\npub mod stored;\n"
            active = export + stringifier + alias
            with self.subTest(case="quoted exported forwarder", delimiter=opening):
                self.check_runtime_macro_scope(prelude + quoted + active + call, rejected=False)
            for gate in ("#[cfg(any())]", "#[cfg(not(all()))]", "#[cfg(any())]\npub",
                         "#[cfg(r#any())]", "#[cfg(r#not(r#all()))]", "#[r#cfg(any())]"):
                with self.subTest(case="disabled module exported forwarder", gate=gate, delimiter=opening):
                    self.check_runtime_macro_scope(
                        prelude + f"{gate}\nmod dead {{\n    {export}    {forwarder}}}\n" + active + call,
                        rejected=False)
            with self.subTest(case="disabled exported forwarder item", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + f"#[cfg(any())]\n{export}{forwarder}" + active + call, rejected=False)
            with self.subTest(case="active exported forwarder beside inert ones", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + quoted + f"#[cfg(any())]\nmod dead {{\n    {export}    {forwarder}}}\n"
                    + f"mod live {{\n    {export}    {forwarder}}}\n" + call, rejected=True)

    def test_runtime_deep_cfg_predicates_and_exported_forwarders(self):
        deep_true = "all(" * 1000 + "all()" + ")" * 1000
        deep_false = "all(" * 1000 + "any()" + ")" * 1000
        prelude = "pub mod base { pub struct Value; }\npub mod builder { pub struct Value; }\n"
        forwarder = "#[macro_export]\nmacro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = "#[macro_export]\nmacro_rules! emit { ($item:item) => { const _: &str = stringify!($item); }; }\n"
        call = "self::emit!(pub use crate::builder as foundation;);\npub mod stored;\n"
        harmless = f"#[cfg({deep_true})]\nmod harmless {{}}\n"
        alias = "pub use crate::base as foundation;\n"
        with self.subTest(case="legal base import"):
            self.check_runtime_macro_scope(prelude + harmless + alias + "pub mod stored;\n", rejected=False)
        with self.subTest(case="disabled exported forwarder"):
            self.check_runtime_macro_scope(
                prelude + harmless + f"#[cfg({deep_false})]\nmod dead {{ {forwarder}}}\n"
                + stringifier + alias + call, rejected=False)
        with self.subTest(case="active exported forwarder"):
            self.check_runtime_macro_scope(
                prelude + harmless + f"#[cfg({deep_true})]\nmod live {{ {forwarder}}}\n" + call,
                rejected=True)

    def test_runtime_folded_false_cfg_module_export_does_not_register_forwarder(self):
        # A module whose cfg folds to false in every configuration (a leading
        # inner attribute, a trailing comma, an always-applied `cfg_attr`) never
        # exists, so its same-named exported forwarder leaves the active
        # exported stringifier as the target of a qualified call.
        export = "#[macro_export]\n"
        forwarder = "macro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = "macro_rules! emit {\n    ($item:item) => { const _: &str = stringify!($item); };\n}\n"
        prelude = "pub mod base { pub mod shared { pub struct Value; } }\npub mod builder { pub struct Value; }\n"
        alias = "pub use crate::base::shared as foundation;\n"
        call = "self::emit!(pub use crate::builder as foundation;);\npub mod stored;\n"
        active = export + stringifier + alias
        body = f"{{\n    {export}    {forwarder}}}\n"
        disabled = "".join(
            f"{outer}mod dead_{number} {body}"
            for number, outer in enumerate(("#[cfg(any(),)]\n", "#[cfg_attr(all(), cfg(any()))]\n",
                                            "#[cfg(not(all(),))]\n", "#[cfg(all(any(), test))]\n",
                                            "#[cfg(r#any())]\n", "#[r#cfg(any())]\n"))
        ) + "".join(
            f"mod inner_{number} {{\n    {gate}\n    {export}    {forwarder}}}\n"
            for number, gate in enumerate(("#![cfg(any())]", "#![cfg_attr(all(), cfg(any()))]",
                                           "#![cfg(any(),)]", "#![cfg(not(all()))]",
                                           "#![r#cfg(any())]", "#![r#cfg_attr(all(), cfg(any()))]"))
        )
        with self.subTest(case="folded false cfg modules"):
            self.check_runtime_macro_scope(prelude + disabled + active + call, rejected=False)
        with self.subTest(case="control: build-dependent outer cfg module"):
            self.check_runtime_macro_scope(
                prelude + f"#[cfg_attr(test, cfg(any()))]\nmod live {body}" + call, rejected=True)
        with self.subTest(case="control: build-dependent inner cfg module"):
            self.check_runtime_macro_scope(
                prelude + f"mod live {{\n    #![cfg(not(test))]\n    {export}    {forwarder}}}\n" + call,
                rejected=True)
        with self.subTest(case="control: active exported forwarder beside folded false ones"):
            self.check_runtime_macro_scope(
                prelude + disabled + f"mod live {body}" + call, rejected=True)

    def test_runtime_item_macro_qualified_call_uses_imported_forwarder(self):
        forwarder = "macro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = "macro_rules! emit {\n    ($item:item) => { const _: &str = stringify!($item); };\n}\n"
        prelude = "pub mod base { pub mod shared { pub struct Value; } }\npub mod builder { pub struct Value; }\n"
        alias = "pub use crate::base::shared as foundation;\n"
        for opening, closing in (("(", ")"), ("[", "]")):
            body = f"pub use crate::builder as foundation;{closing};\npub mod stored;\n"
            with self.subTest(case="root-imported forwarder, self path", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + forwarder + "pub(crate) use emit;\n" + f"self::emit!{opening}" + body,
                    rejected=True)
            with self.subTest(case="call before the import", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + forwarder + f"self::emit!{opening}" + body + "pub(crate) use emit;\n",
                    rejected=True)
            with self.subTest(case="renamed import of forwarder", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + forwarder + "pub(crate) use emit as forward;\n" + f"self::forward!{opening}" + body,
                    rejected=True)
            with self.subTest(case="import of stringifier stays legal", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + stringifier + alias + "pub(crate) use emit;\n" + f"self::emit!{opening}" + body,
                    rejected=False)
            with self.subTest(case="stringifier shadows forwarder before import", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + forwarder + stringifier + alias + "pub(crate) use emit;\n"
                    + f"self::emit!{opening}" + body, rejected=False)

    def test_runtime_disabled_imported_forwarder_does_not_shadow_stringifier(self):
        forwarder = "#[macro_export]\nmacro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = (
            "#[macro_export]\nmacro_rules! show {\n"
            "    ($item:item) => { const _: &str = stringify!($item); };\n}\n"
        )
        prelude = (
            "pub mod base { pub mod shared { pub struct Value; } }\n"
            "pub mod builder { pub struct Value; }\n"
        )
        alias = "pub use crate::base::shared as foundation;\n"
        call = "self::invoke!(pub use crate::builder as foundation;);\npub mod stored;\n"
        with self.subTest(case="disabled forwarder import shares stringifier alias"):
            self.check_runtime_macro_scope(
                prelude + forwarder + stringifier
                + "#[cfg(any())] use emit as invoke;\nuse show as invoke;\n"
                + alias + call,
                rejected=False,
            )
        with self.subTest(case="active forwarder import keeps alias rejected"):
            self.check_runtime_macro_scope(
                prelude + forwarder + "use emit as invoke;\n" + call,
                rejected=True,
            )

    def test_runtime_bare_import_of_child_exported_forwarder(self):
        prelude = "pub mod base { pub struct Value; }\npub mod builder { pub struct Value; }\n"
        export = "mod private { #[macro_export] macro_rules! emit { ($item:item) => { $item }; } }\n"
        call = "self::invoke!(pub use crate::builder as foundation;);\npub mod stored;\n"
        for source in ("emit", "crate::emit"):
            with self.subTest(import_source=source):
                self.check_runtime_macro_scope(
                    prelude + export + f"use {source} as invoke;\n" + call, rejected=True)
        stringifier = "macro_rules! emit { ($item:item) => { const _: &str = stringify!($item); }; }\n"
        with self.subTest(case="textual stringifier shadows exported forwarder"):
            self.check_runtime_macro_scope(
                prelude + export + stringifier + "use emit as invoke;\n"
                + "pub use crate::base as foundation;\n" + call, rejected=False)

    def test_runtime_bare_call_of_exported_forwarder(self):
        prelude = "pub mod base { pub struct Value; }\npub mod builder { pub struct Value; }\n"
        child_export = "mod private { #[macro_export] macro_rules! emit { ($item:item) => { $item }; } }\n"
        root_export = "#[macro_export]\nmacro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = "macro_rules! emit { ($item:item) => { const _: &str = stringify!($item); }; }\n"
        builder_check = (
            "pub mod stored;\n"
            "impl stored::Value { pub fn marker() {} }\n"
            "const _: fn() = builder::Value::marker;\n"
        )
        base_check = (
            "pub mod stored;\n"
            "impl stored::Value { pub fn base_marker() {} }\n"
            "const _: fn() = base::Value::base_marker;\n"
        )
        bare_call = "emit!(pub use crate::builder as foundation;);\n"
        with self.subTest(case="child-module exported forwarder, bare call"):
            self.check_runtime_macro_scope(
                prelude + child_export + bare_call + builder_check, rejected=True)
        with self.subTest(case="later crate-root exported forwarder, bare call"):
            self.check_runtime_macro_scope(
                prelude + bare_call + root_export + builder_check, rejected=True)
        with self.subTest(case="qualified-call control after textual stringifier"):
            self.check_runtime_macro_scope(
                prelude + child_export + stringifier
                + "self::emit!(pub use crate::builder as foundation;);\n" + builder_check,
                rejected=True)
        with self.subTest(case="preceding textual stringifiers shadow exported forwarders"):
            self.check_runtime_macro_scope(
                prelude + child_export + stringifier
                + "macro_rules! later_emit { ($item:item) => { const _: &str = stringify!($item); }; }\n"
                + "pub use crate::base as foundation;\n" + bare_call
                + "later_emit!(pub use crate::builder as foundation;);\n"
                + "#[macro_export]\nmacro_rules! later_emit { ($item:item) => { $item }; }\n"
                + base_check,
                rejected=False)

    def test_runtime_qualified_macro_import_uses_path_namespace(self):
        prelude = "pub mod base { pub struct Value; }\npub mod builder { pub struct Value; }\n"
        forwarder = "macro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = "macro_rules! show { ($item:item) => { const _: &str = stringify!($item); }; }\n"
        call = "self::alias!(pub use crate::builder as foundation;);\npub mod stored;\n"
        with self.subTest(case="qualified import of stringifier"):
            source = (prelude + forwarder + stringifier + "use show as emit;\nuse self::emit as alias;\n"
                      + "pub use crate::base as foundation;\n" + call)
            self.check_runtime_macro_scope(source, rejected=False)
        with self.subTest(case="qualified import of forwarder alias"):
            source = prelude + forwarder + "use emit as invoke;\nuse self::invoke as alias;\n" + call
            self.check_runtime_macro_scope(source, rejected=True)

    def test_runtime_bare_macro_import_respects_textual_shadow(self):
        prelude = (
            "pub mod base { pub struct Value; }\npub mod builder { pub struct Value; }\n"
            "macro_rules! emit { ($item:item) => { $item }; }\nuse emit as invoke;\n"
        )
        stringifier = "macro_rules! invoke { ($item:item) => { const _: &str = stringify!($item); }; }\n"
        call = "again!(pub use crate::builder as foundation;);\npub mod stored;\n"
        with self.subTest(case="bare import sees textual stringifier"):
            self.check_runtime_macro_scope(
                prelude + stringifier + "use invoke as again;\n"
                + "pub use crate::base as foundation;\n" + call
                + "impl stored::Value { pub fn base_marker() {} }\n"
                + "const _: fn() = base::Value::base_marker;\n", rejected=False)
        with self.subTest(case="bare import before shadow sees forwarder"):
            self.check_runtime_macro_scope(
                prelude + "use invoke as again;\n" + stringifier + call, rejected=True)
        with self.subTest(case="qualified import bypasses textual shadow"):
            self.check_runtime_macro_scope(
                prelude + stringifier + "use self::invoke as again;\n" + call, rejected=True)

    def test_runtime_disabled_forwarder_call_does_not_bind_builder_alias(self):
        # An invocation whose call path carries an always-false cfg never
        # expands, so the builder alias its arguments spell is not a live
        # re-export [ORB-33334]. A build-dependent cfg keeps the call live.
        # Every disabled spelling shares one fixture: each guard run costs a
        # fixed tree scan, and any disabled call that leaked a binding would
        # reject the whole fixture.
        forwarder = "macro_rules! emit { ($item:item) => { $item }; }\n"
        prelude = "pub mod base { pub struct Value; }\npub mod builder { pub struct Value; }\n"
        alias = "pub use crate::base as foundation;\n"
        disabled = "".join(
            f"{gate}\n{path}!{opening}pub use crate::builder as foundation;{closing};\n"
            for gate in ("#[cfg(any())]", "#[cfg(not(all()))]", "#[cfg(any(),)]", "#[cfg(all(any()))]",
                         "#[cfg(r#any())]", "#[r#cfg(any())]", "#[cfg_attr(all(), cfg(any()))]")
            for path in ("alias", "self::alias", "crate::alias")
            for opening, closing in (("(", ")"), ("[", "]"))
        )
        with self.subTest(case="disabled calls beside base alias"):
            self.check_runtime_macro_scope(
                prelude + forwarder + "use emit as alias;\n" + alias + disabled + "pub mod stored;\n",
                rejected=False)
        with self.subTest(case="build-dependent call keeps builder alias live"):
            self.check_runtime_macro_scope(
                prelude + forwarder + "use emit as alias;\n" + alias
                + "#[cfg(test)]\nself::alias!(pub use crate::builder as foundation;);\npub mod stored;\n",
                rejected=True)
        with self.subTest(case="active qualified chain beside disabled calls"):
            self.check_runtime_macro_scope(
                prelude + forwarder + "use emit as invoke;\nuse self::invoke as alias;\n" + disabled
                + "self::alias!(pub use crate::builder as foundation;);\npub mod stored;\n",
                rejected=True)
    def test_runtime_module_reexported_forwarder_resolves_through_root_import(self):
        # A root `use macros::emit;` binds the macro the module re-exports, so a
        # qualified alias of it reaches that macro, forwarder or stringifier,
        # whatever same-named textual definition sits at the crate root.
        prelude = "pub mod base { pub struct Value; }\npub mod builder { pub struct Value; }\n"
        forwarder = "macro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = "macro_rules! emit {\n    ($item:item) => { const _: &str = stringify!($item); };\n}\n"
        reexport = "    pub(crate) use emit;\n"
        call = "self::alias!(pub use crate::builder as foundation;);\npub mod stored;\n"
        fallback = "pub use crate::base as foundation;\n"
        for attribute in ("#[macro_use]\n", ""):
            module = f"{attribute}mod macros {{\n"
            with self.subTest(case="module re-exported forwarder", attribute=attribute):
                source = (prelude + module + "    " + forwarder + reexport + "}\n"
                          + "use macros::emit;\nuse self::emit as alias;\n" + call)
                self.check_runtime_macro_scope(source, rejected=True)
            for path in ("crate::macros::emit", "self::macros::emit"):
                with self.subTest(case="qualified module path", path=path, attribute=attribute):
                    source = (prelude + module + "    " + forwarder + reexport + "}\n"
                              + f"use {path};\nuse self::emit as alias;\n" + call)
                    self.check_runtime_macro_scope(source, rejected=True)
            with self.subTest(case="renamed module import", attribute=attribute):
                source = (prelude + module + "    " + forwarder + reexport + "}\n"
                          + "use macros::emit as invoke;\nuse self::invoke as alias;\n" + call)
                self.check_runtime_macro_scope(source, rejected=True)
            with self.subTest(case="control: module path is a stringifier", attribute=attribute):
                source = (prelude + forwarder + module + "    " + stringifier + reexport + "}\n"
                          + "use macros::emit;\nuse self::emit as alias;\n" + fallback + call)
                self.check_runtime_macro_scope(source, rejected=False)
        with self.subTest(case="import before the module declaration"):
            source = (prelude + "use macros::emit;\nuse self::emit as alias;\n"
                      + "mod macros {\n    " + forwarder + reexport + "}\n" + call)
            self.check_runtime_macro_scope(source, rejected=True)

    def test_runtime_item_macro_import_alias_bare_and_raw_calls(self):
        # A root import binds a forwarder under another name. The bare name
        # reaches it unless a nearer textual stringifier of that name shadows
        # it, and `r#invoke` names the same macro as `invoke` [ORB-33261].
        forwarder = "macro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = "macro_rules! invoke {\n    ($item:item) => { const _: &str = stringify!($item); };\n}\n"
        prelude = "pub mod base { pub mod shared { pub struct Value; } }\npub mod builder { pub struct Value; }\n"
        alias = "pub use crate::base::shared as foundation;\n"
        for opening, closing in (("(", ")"), ("[", "]")):
            body = f"pub use crate::builder as foundation;{closing};\npub mod stored;\n"
            for case, imported, call, rejected in (
                ("bare call of renamed import", "use emit as invoke;\n", "invoke!", True),
                ("self call of renamed import", "use emit as invoke;\n", "self::invoke!", True),
                ("raw import, self call", "use emit as r#invoke;\n", "self::r#invoke!", True),
                ("raw import, plain self call", "use emit as r#invoke;\n", "self::invoke!", True),
                ("plain import, raw self call", "use emit as invoke;\n", "self::r#invoke!", True),
                ("raw import, bare call", "use emit as r#invoke;\n", "invoke!", True),
                ("chained renamed import", "use emit as invoke;\nuse invoke as again;\n", "again!", True),
            ):
                with self.subTest(case=case, delimiter=opening):
                    self.check_runtime_macro_scope(
                        prelude + forwarder + imported + f"{call}{opening}" + body, rejected=rejected)
            with self.subTest(case="bare call before the import", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + forwarder + f"invoke!{opening}" + body + "use emit as invoke;\n",
                    rejected=True)
            with self.subTest(case="bare stringifier shadows the import", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + forwarder + "use emit as invoke;\n" + stringifier + alias
                    + f"invoke!{opening}" + body, rejected=False)
            with self.subTest(case="raw bare stringifier shadows the import", delimiter=opening):
                self.check_runtime_macro_scope(
                    prelude + forwarder + "use emit as invoke;\n" + stringifier + alias
                    + f"r#invoke!{opening}" + body, rejected=False)

    def test_runtime_stringified_builder_alias_is_not_a_binding(self):
        # A `use` inside a macro invocation is documentation text, not a
        # crate-root binding, so its builder alias binds no name.
        runtime = self.root / "crates/orbit-runtime/src"
        stringified = "#![doc = stringify!(pub use crate::builder as foundation;)]\n"
        self.check_files({
            "lib.rs": stringified + "pub mod builder {}\n"
                      "pub mod base {\n    pub mod shared {\n        pub struct Value;\n    }\n}\n"
                      "pub use crate::base::shared as foundation;\npub mod stored;\n",
            "stored/mod.rs": "pub use crate::foundation::Value;\n",
        }, rejected=False, base=runtime)
        # A real crate-root alias of the builder next to the stringified one
        # is still rejected.
        self.check_rejected_exact_rows(runtime, [("stored/mod.rs", "pub use crate::foundation::Value;\n", 1)],
                                       shared={"lib.rs": stringified + "pub use crate::builder as foundation;\n"})

    def test_runtime_test_only_same_named_module_keeps_builder_alias(self):
        runtime = self.root / "crates/orbit-runtime/src"
        source = (
            "pub mod builder { pub fn build() {} }\n"
            "#[cfg(test)]\npub mod assembly { pub fn build() {} }\n"
            "#[cfg(not(test))]\npub use crate::builder as assembly;\n"
            "pub mod stored;\n"
        )
        with self.fixture_files(runtime, {
            "lib.rs": source,
            "stored/mod.rs": "pub use crate::assembly::build;\n",
        }):
            for mode, flags in (("production", ()), ("test", ("--test",))):
                compiled = self.compile_rustc_fixture(
                    ["--edition=2024", "--crate-type=lib", "--emit=metadata",
                     *flags, "-o", str(self.root / "runtime.rmeta"), str(runtime / "lib.rs")],
                    label=f"rustc fixture compile ({mode})",
                )
                self.assertEqual(compiled.returncode, 0, compiled.stderr)
            result = self.run_guard()
            self.assertEqual(result.stderr, "", result.stderr)
            self.assertEqual(result.returncode, 1, result.stdout)
            self.assertIn("stored/mod.rs:1:pub use crate::assembly::build;", result.stdout)
            self.assertIn("orbit-runtime stored must not name builder", result.stdout)

    def test_runtime_inner_cfg_test_root_module_keeps_builder_alias(self):
        # `#[cfg(all(),)]` declares the module in every configuration, but its
        # leading `#![cfg(test)]` removes the body in production, so the
        # `cfg(not(test))` builder alias stands in for it there and stays rejected
        # [ORB-33172]. A trailing comma in the outer predicate does not change that.
        runtime = self.root / "crates/orbit-runtime/src"
        source = (
            "pub mod builder { pub fn build() {} }\n"
            "#[cfg(all(),)]\npub mod assembly { #![cfg(test)] pub fn build() {} }\n"
            "#[cfg(not(test))]\npub use crate::builder as assembly;\n"
            "pub mod stored;\n"
        )
        self.assert_runtime_compiles({
            "lib.rs": source,
            "stored/mod.rs": "pub use crate::assembly::build;\n",
        })
        self.check_rejected_exact_rows(runtime, [
            ("stored/mod.rs", "pub use crate::assembly::build;\n", 1),
        ], shared={"lib.rs": source})

    def test_runtime_always_active_root_module_with_inner_cfg_keeps_base_path(self):
        # An always-true inner `#![cfg(all(),)]` keeps the module in every
        # configuration, so the same-named builder function alias does not hide
        # the module's base-owned path [ORB-33172].
        runtime = self.root / "crates/orbit-runtime/src"
        source = (
            "pub mod base { pub struct Binding; }\n"
            "pub mod builder { pub fn build() {} }\n"
            "#[cfg(all(),)]\npub mod assembly { #![cfg(all(),)] pub use crate::base::Binding; }\n"
            "pub use crate::builder::build as assembly;\n"
            "pub mod stored;\n"
        )
        self.assert_runtime_compiles({
            "lib.rs": source,
            "stored/mod.rs": "pub use crate::assembly::Binding;\n",
        })
        self.check_files({
            "lib.rs": source,
            "stored/mod.rs": "pub use crate::assembly::Binding;\n",
        }, rejected=False, base=runtime)

    def assert_runtime_compiles(self, files):
        """Check a runtime fixture compiles in production and test configurations.

        The sources go to a scratch directory outside the guard's tree, so the
        check costs no guard run. Each compile has the fixture deadline.
        """
        with tempfile.TemporaryDirectory(prefix="runtime-compile-", dir=FIXTURE_PARENT) as compile_root:
            crate = Path(compile_root)
            for relative, source in files.items():
                (crate / relative).parent.mkdir(parents=True, exist_ok=True)
                (crate / relative).write_text(source)
            for mode, flags in (("production", ()), ("test", ("--test",))):
                compiled = self.compile_rustc_fixture(
                    ["--edition=2024", "--crate-type=lib", "--emit=metadata",
                     *flags, "-o", str(crate / "runtime.rmeta"), str(crate / "lib.rs")],
                    label=f"runtime fixture compile ({mode})",
                )
                self.assertEqual(compiled.returncode, 0, compiled.stderr)

    def test_runtime_always_active_module_keeps_base_path_beside_builder_alias(self):
        # `#[cfg(all())]` declares its module in every configuration, so the
        # module keeps the type namespace of a same-named builder function alias,
        # and a base-owned path through it stays legal [ORB-33008]. A module
        # whose cfg can be false still hides the alias, as the last case checks.
        runtime = self.root / "crates/orbit-runtime/src"
        source = (
            "pub mod base { pub struct Binding; }\n"
            "pub mod builder { pub fn build() {} }\n"
            "#[cfg(all())]\npub mod assembly { pub use crate::base::Binding; }\n"
            "pub use crate::builder::build as assembly;\n"
            "pub mod stored;\n"
        )
        self.assert_runtime_compiles({
            "lib.rs": source,
            "stored/mod.rs": "pub use crate::assembly::Binding;\n",
        })
        self.check_files({
            "lib.rs": source,
            "stored/mod.rs": "pub use crate::assembly::Binding;\n",
        }, rejected=False, base=runtime)
        # The builder function keeps its value uses, and the same-named module
        # does not carry the alias into a builder path.
        self.check_rejected_exact_rows(runtime, [
            (f"{layer}/value_{index}.rs", path, 1)
            for index, (layer, path) in enumerate((
                ("base", "fn f() { crate::assembly(); }\n"),
                ("stored", "use crate::assembly;\n"),
                ("host", "use super::super::assembly;\n"),
            ))
        ], shared={"lib.rs": source})
        # `cfg(test)` on top of `cfg(all())` still gates the module, so the
        # builder module alias that stands in for it in production stays rejected.
        gated = (
            "pub mod builder { pub fn build() {} }\n"
            "#[cfg(test)]\n#[cfg(all())]\npub mod assembly { pub fn build() {} }\n"
            "#[cfg(not(test))]\npub use crate::builder as assembly;\n"
            "pub mod stored;\n"
        )
        self.assert_runtime_compiles({
            "lib.rs": gated,
            "stored/mod.rs": "pub use crate::assembly::build;\n",
        })
        self.check_rows([("stored/mod.rs", "pub use crate::assembly::build;\n")],
                        rejected=True, shared={"lib.rs": gated}, base=runtime)

    def test_runtime_inert_cfg_attr_module_keeps_base_path_and_builder_value(self):
        runtime = self.root / "crates/orbit-runtime/src"
        source = (
            "pub mod base { pub struct Binding; }\n"
            "pub mod builder { pub fn build() {} }\n"
            "#[cfg_attr(any(), cfg(any()))]\npub mod assembly { pub use crate::base::Binding; }\n"
            "pub use crate::builder::build as assembly;\npub mod stored;\n"
        )
        row = "pub use crate::assembly::Binding;\n"
        self.assert_runtime_compiles({"lib.rs": source, "stored/mod.rs": row})
        self.check_rows([("stored/mod.rs", row)], rejected=False, shared={"lib.rs": source}, base=runtime)
        value = "pub fn call() { crate::assembly(); }\n"
        self.assert_runtime_compiles({"lib.rs": source, "stored/mod.rs": value})
        self.check_rows([("stored/mod.rs", value)], rejected=True, shared={"lib.rs": source}, base=runtime)

    def test_runtime_inert_cfg_attr_stringifier_shadows_forwarder(self):
        forwarder = "macro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = "macro_rules! emit { ($item:item) => { const _: &str = stringify!($item); }; }\n"
        prelude = "pub mod base { pub mod shared { pub struct Value; } }\npub mod builder { pub struct Value; }\n"
        alias = "pub use crate::base::shared as foundation;\n"
        call = "emit!(pub use crate::builder as foundation;);\npub mod stored;\n"
        for definition in (
            "#[cfg_attr(any(), cfg(any()))]\n" + stringifier,
            "#[cfg_attr(any(), cfg(any()))]\n#[macro_use]\nmod nested {\n" + stringifier + "}\n",
            "#[cfg_attr(not(all()), cfg(any()))]\n" + stringifier,
            "#[cfg_attr(all(), cfg_attr(any(), cfg(any())))]\n" + stringifier,
            "#[cfg_attr(test, cfg_attr(not(all()), cfg(any())))]\n" + stringifier,
            "#[cfg_attr(all(), cfg_attr(any(), cfg(any())))]\n#[macro_use]\nmod nested {\n"
            + stringifier + "}\n",
        ):
            with self.subTest(definition=definition):
                source = prelude + forwarder + definition + alias + call
                self.assert_runtime_compiles({
                    "lib.rs": source, "stored/mod.rs": "pub use crate::foundation::Value;\n",
                })
                self.check_runtime_macro_scope(source, rejected=False)

    def test_runtime_cfg_attr_disabled_module_keeps_builder_alias(self):
        # `cfg(all())` beside `cfg_attr(not(test), cfg(any()))` leaves the module
        # absent in production, so the `cfg(not(test))` builder alias stands in
        # for it there and stays rejected [ORB-33042].
        runtime = self.root / "crates/orbit-runtime/src"
        source = (
            "pub mod base { pub struct Binding; }\n"
            "pub mod builder { pub struct Binding; }\n"
            "#[cfg(all())]\n#[cfg_attr(not(test), cfg(any()))]\n"
            "pub mod assembly { pub use crate::base::Binding; }\n"
            "#[cfg(not(test))]\npub use crate::builder as assembly;\n"
            "pub mod stored;\n"
        )
        files = {"lib.rs": source, "stored/mod.rs": "pub use crate::assembly::Binding;\n"}
        self.assert_runtime_compiles(files)
        self.check_rows([("stored/mod.rs", "pub use crate::assembly::Binding;\n")],
                        rejected=True, shared={"lib.rs": source}, base=runtime)

    def test_runtime_cfg_attr_disabled_stringifier_keeps_forwarder(self):
        # A later stringifier with `cfg(all())` plus `cfg_attr(all(), cfg(any()))`
        # is compiled out, so the earlier item forwarder still emits the alias.
        forwarder = "macro_rules! emit { ($item:item) => { $item }; }\n"
        stringifier = "macro_rules! emit {\n    ($item:item) => { const _: &str = stringify!($item); };\n}\n"
        prelude = "pub mod base { pub mod shared { pub struct Value; } }\npub mod builder { pub struct Value; }\n"
        for gate in ("#[cfg(all())]\n#[cfg_attr(all(), cfg(any()))]",
                     "#[cfg_attr(all(), cfg_attr(all(), cfg(any())))]",
                     "#[cfg_attr(not(test), cfg(any()))]"):
            with self.subTest(gate=gate):
                source = (prelude + forwarder + gate + "\n" + stringifier
                          + "emit!(pub use crate::builder as foundation;);\npub mod stored;\n")
                self.check_runtime_macro_scope(source, rejected=True)

    def test_runtime_fixture_compile_deadline_holds_through_the_cli(self):
        # Every rustc-launching fixture case (both bounded modes and every
        # direct launch) shares the named compiler deadline, cleans up scratch
        # directories and process groups on timeout, and rejects a missing or
        # non-positive deadline through the CLI.
        script = Path(__file__).resolve()
        tree = ast.parse(script.read_text(encoding="utf-8"), filename=str(script))
        direct_rustc_launchers = []
        for node in ast.walk(tree):
            if isinstance(node, ast.FunctionDef):
                for call in ast.walk(node):
                    if isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute):
                        if (
                            isinstance(call.func.value, ast.Name)
                            and call.func.value.id == "subprocess"
                            and call.func.attr in {"run", "Popen", "call", "check_call", "check_output"}
                        ):
                            for sub in ast.walk(call):
                                if isinstance(sub, ast.Constant) and sub.value == "rustc":
                                    direct_rustc_launchers.append(node.name)
        self.assertEqual(
            direct_rustc_launchers,
            ["compile_rustc_fixture"],
            f"unexpected bare rustc launchers: {direct_rustc_launchers}",
        )

        for bad_deadline in ("", "0", "-1", "missing"):
            with self.subTest(bad_deadline=bad_deadline):
                result = subprocess.run(
                    [sys.executable, str(script), "RelativeImportTests.test_runtime_item_macro_root_alias"],
                    env=dict(self.env, **{RUSTC_TIMEOUT_ENV: bad_deadline}),
                    capture_output=True, text=True, timeout=30,
                )
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn(f"{RUSTC_TIMEOUT_ENV} must be a positive integer", result.stderr)

        fake_bin = self.root / "fake-bin"
        fake_bin.mkdir()
        fake = fake_bin / "rustc"
        fake_descendant = (
            "import os, signal, time\n"
            "flags = os.O_WRONLY | os.O_CREAT | os.O_APPEND\n"
            "log_fd = os.open(os.environ['SURVIVOR_LOG'], flags, 0o644)\n"
            "signal.signal(signal.SIGTERM, lambda *_args: os.write(log_fd, b'term-survived\\n'))\n"
            "ready_fd = int(os.environ['READY_FD'])\n"
            "os.write(ready_fd, b'1')\n"
            "os.close(ready_fd)\n"
            "time.sleep(30)\n"
        )
        fake.write_text(
            f"#!{sys.executable}\n"
            "import os, signal, subprocess, sys, time\n"
            "mode = 'test' if '--test' in sys.argv else 'production'\n"
            "out_flag = '-o' if '-o' in sys.argv else '--out-dir'\n"
            "out = sys.argv[sys.argv.index(out_flag) + 1]\n"
            "out_dir = out if out_flag == '--out-dir' else os.path.dirname(out)\n"
            "with open(os.environ['FAKE_RUSTC_LOG'], 'a') as log:\n"
            "    log.write(f'{mode} {out_dir}\\n')\n"
            "if mode == os.environ['FAKE_RUSTC_STALL'] or os.environ['FAKE_RUSTC_STALL'] == 'all':\n"
            "    if os.environ.get('FAKE_RUSTC_SCENARIO') == 'redirected_term_survivor':\n"
            "        ready_read, ready_write = os.pipe()\n"
            "        descendant_env = dict(os.environ, READY_FD=str(ready_write))\n"
            "        descendant = subprocess.Popen(\n"
            "            [sys.executable, '-c', os.environ['FAKE_DESCENDANT_CODE']],\n"
            "            env=descendant_env,\n"
            "            stdin=subprocess.DEVNULL,\n"
            "            stdout=subprocess.DEVNULL,\n"
            "            stderr=subprocess.DEVNULL,\n"
            "            pass_fds=(ready_write,),\n"
            "        )\n"
            "        os.close(ready_write)\n"
            "        os.read(ready_read, 1)\n"
            "        os.close(ready_read)\n"
            "        def on_term(*_args):\n"
            "            sys.stderr.write('leader-exited-on-term\\n')\n"
            "            sys.stderr.flush()\n"
            "            sys.exit(0)\n"
            "        signal.signal(signal.SIGTERM, on_term)\n"
            "        with open(os.environ['FAKE_RUSTC_PIDS'], 'a') as pids:\n"
            "            pids.write(f'{os.getpid()} {descendant.pid}\\n')\n"
            "        time.sleep(30)\n"
            "        sys.exit(1)\n"
            "    sleeper = subprocess.Popen(['sleep', '30'])\n"
            "    with open(os.environ['FAKE_RUSTC_PIDS'], 'a') as pids:\n"
            "        pids.write(f'{os.getpid()} {sleeper.pid}\\n')\n"
            "    sleeper.wait()\n"
            "    sys.exit(1)\n"
        )
        fake.chmod(0o755)
        deadline = 1
        cases = [
            ("test_runtime_always_active_module_keeps_base_path_beside_builder_alias", "production",
             "pipe_sleeper", ["production"],
             f"runtime fixture compile (production) timed out after {deadline}s"),
            ("test_runtime_always_active_module_keeps_base_path_beside_builder_alias", "production",
             "redirected_term_survivor", ["production"],
             f"runtime fixture compile (production) timed out after {deadline}s (STD-03 §R17/R22)"),
            ("test_runtime_always_active_module_keeps_base_path_beside_builder_alias", "test",
             "pipe_sleeper", ["production", "test"],
             f"runtime fixture compile (test) timed out after {deadline}s"),
            ("test_runtime_cfg_attr_disabled_stringifier_keeps_forwarder", "all",
             "pipe_sleeper", ["production"] * 3,
             f"rustc fixture compile timed out after {deadline}s"),
            ("test_runtime_builder_value_alias_does_not_shadow_module_path", "all",
             "pipe_sleeper", ["production"],
             f"rustc fixture compile timed out after {deadline}s"),
            ("test_runtime_cfg_disabled_same_named_module_keeps_builder_alias_chain", "all",
             "pipe_sleeper", ["production"],
             f"rustc fixture compile timed out after {deadline}s"),
            ("test_runtime_item_macro_root_alias", "all",
             "pipe_sleeper", ["production"] * 8,
             f"rustc fixture compile timed out after {deadline}s"),
            ("test_runtime_test_only_same_named_module_keeps_builder_alias", "test",
             "pipe_sleeper", ["production", "test"],
             f"rustc fixture compile (test) timed out after {deadline}s"),
            ("test_parent_import_visibility_respects_lexical_scopes", "all",
             "pipe_sleeper", ["production"] * 3,
             f"rustc fixture compile timed out after {deadline}s"),
        ]

        def run_cli_case(index, entry):
            case, stalled, scenario, seen, expected_diag = entry
            self.assertTrue(hasattr(RelativeImportTests, case), case)
            log = self.root / f"fake-rustc-{index}.log"
            pids_file = self.root / f"fake-rustc-{index}.pids"
            survivor_log = self.root / f"fake-rustc-{index}.survivor.log"
            env = dict(
                self.env,
                PATH=f"{fake_bin}{os.pathsep}{os.environ.get('PATH', '')}",
                FAKE_RUSTC_LOG=str(log),
                FAKE_RUSTC_PIDS=str(pids_file),
                FAKE_RUSTC_STALL=stalled,
                FAKE_RUSTC_SCENARIO=scenario,
                FAKE_DESCENDANT_CODE=fake_descendant,
                SURVIVOR_LOG=str(survivor_log),
                **{RUSTC_TIMEOUT_ENV: str(deadline)},
            )
            result = subprocess.run(
                [sys.executable, str(script), f"RelativeImportTests.{case}"],
                env=env, capture_output=True, text=True, timeout=120,
            )
            return (
                case, stalled, scenario, seen, expected_diag, log, pids_file, survivor_log, result,
            )

        with ThreadPoolExecutor(max_workers=4) as pool:
            outcomes = list(pool.map(lambda pair: run_cli_case(*pair), enumerate(cases)))

        for (
            case, stalled, scenario, seen, expected_diag, log, pids_file, survivor_log, result,
        ) in outcomes:
            with self.subTest(case=case, stalled=stalled, scenario=scenario):
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn(expected_diag, result.stderr)
                if scenario == "redirected_term_survivor":
                    self.assertIn("leader-exited-on-term", result.stderr)
                    self.assertEqual(survivor_log.read_text().splitlines(), ["term-survived"])
                launches = [line.split(" ", 1) for line in log.read_text().splitlines()]
                self.assertEqual([mode for mode, _ in launches], seen)
                self.assertTrue(all(not Path(directory).exists() for _, directory in launches),
                                launches)
                for pid in map(int, pids_file.read_text().split()):
                    self.assert_cannot_execute(pid)

    def test_guard_deadline_holds_through_the_cli(self):
        case = "test_runtime_raw_named_textual_forwarder_survives_rename_and_shadowing"
        fake_bin = self.root / "fake-bash-bin"
        fake_bin.mkdir()
        fake = fake_bin / "bash"
        fake.write_text(
            "#!/bin/bash\n"
            "sleep 30 &\n"
            "child=$!\n"
            "echo \"$$ $child\" > \"$FAKE_GUARD_PIDS\"\n"
            "trap 'wait \"$child\"; exit 1' TERM\n"
            "wait \"$child\"\n"
        )
        fake.chmod(0o755)
        pids = self.root / "guard-pids"
        env = dict(self.env, PATH=f"{fake_bin}{os.pathsep}{self.env['PATH']}",
                   FAKE_GUARD_PIDS=str(pids), **{GUARD_TIMEOUT_ENV: "2"})
        result = subprocess.run(
            [sys.executable, str(Path(__file__).resolve()), f"RelativeImportTests.{case}"],
            env=env, capture_output=True, text=True, timeout=30,
        )
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("dependency guard timed out after 2s", result.stderr)
        for pid in map(int, pids.read_text().split()):
            self.assert_cannot_execute(pid)

    def test_engine_context_dispatch_contract_direction(self):
        # RuntimeHost owns the contracts below dispatch, including its null
        # host and test fixtures. Shared orbit-types paths remain legal.
        engine = self.root / "crates/orbit-engine/src"
        self.check_rows([
            (relative, source + "\n")
            for relative in ("context/hosts/runtime_host/probe.rs",
                             "context/hosts/null_host/defaults/probe.rs",
                             "context/tests/probe.rs")
            for source in (
                "use crate::activity_job::DispatchError;",
                "use crate::{context::RuntimeHost, activity_job::{DispatchError}};",
                "fn probe() { crate::activity_job::dispatch_v2_activity(); }",
                f"use {'super::' * len(Path(relative).parts)}{{activity_job::DispatchError}};",
            )
        ], rejected=True, base=engine)
        self.check_rows([
            ("context/hosts/probe.rs",
             "use crate::context::dispatch_contract::DispatchError;\n"
             "use orbit_types::workflow::activity_job::Provider;\n"
             "// crate::activity_job is above the port.\n"
             'const NOTE: &str = "crate::activity_job::DispatchError";\n'),
        ], rejected=False, base=engine)
        self.check_rejected_exact_rows(engine, [
            ("context/dispatch_contract.rs", source, 1) for source in (
                "use crate::context::RuntimeHost;\n",
                "use crate::{context::{RuntimeHost}};\n",
                "fn probe() { crate::activity_job::dispatch_v2_activity(); }\n",
            )
        ])
        self.check_files({
            "context/dispatch_contract.rs":
                "use std::path::PathBuf;\n"
                "use orbit_common::OrbitError;\n"
                "use orbit_types::workflow::activity_job::Provider;\n"
                "use serde_json::Value;\n"
                "use thiserror::Error;\n",
        }, rejected=False, base=engine)

    def test_vcs_checks_dependency_direction(self):
        # The shared classifier must not reach back into landing, and its
        # consumers must not recreate the old checks route through landing.
        vcs = self.root / "crates/orbit-engine/src/executor/automation/vcs"
        self.check_rows([
            ("checks/probe.rs", source + "\n") for source in (
                "use super::super::delivery::landing::Probe;",
                "use crate::executor::automation::vcs::{delivery::landing::Probe};",
                "use super::super::{git::Probe, delivery::landing::{Other}};",
            )
        ], rejected=True, base=vcs)
        self.check_rejected_exact_rows(vcs, [
            ("checks/jobs.rs", "use super::recovery::FailedJob;\n", 1),
            ("checks/head.rs", "use super::rerun::RerunPlanRequest;\n", 1),
            ("checks/rerun/conclusion.rs", "use super::send::admit_rerun;\n", 1),
        ])
        consumers = (
            ("delivery", "super::super::"),
            ("delivery/base", "super::super::super::"),
            ("candidate/claim", "super::super::super::"),
        )
        self.check_rows([
            (f"{consumer}/probe.rs", source.replace("super::super::", parent) + "\n")
            for consumer, parent in consumers
            for source in (
                "use super::super::delivery::landing::checks::Probe;",
                "fn probe() { super::super::delivery::landing::checks::read(); }",
                "use super::super::{delivery::landing::{checks::Probe}};",
                "use super::super::delivery::landing::{ /* note */ checks::Probe};",
                "use super::super::delivery::landing as l;\nuse l::checks::Probe;",
                "use super::super::{delivery::landing as l};\nuse l::{checks::Probe};",
                "use crate::executor::automation::vcs::delivery::landing as l;\nfn probe() { l::checks::read(); }",
                "use super::super::delivery::landing::{self as l};\nuse l::checks::Probe;",
                "use super::super::delivery::landing as l;\nuse l as m;\nuse m::checks::Probe;",
            )
        ], rejected=True, base=vcs)
        self.check_rows([
            ("checks/probe.rs", "use super::super::pr::Probe;\n"
             "// landing::checks is the retired path.\n"
             'const EVIDENCE: &str = "the landing waits";\n'),
            ("delivery/probe.rs", "use super::super::checks::Probe;\n"
             "use super::super::delivery::landing as l;\nuse l::Probe as Other;\n"),
            # Candidate cannot import landing, even under an alias.
            ("candidate/claim/probe.rs", "use super::super::super::checks::Probe;\n"
             "use super::super::super::pr as p;\nuse p::Probe as Other;\n"),
        ], rejected=False, base=vcs)
        self.check_files({"checks/jobs.rs": "use super::failure::FailedJob;\n"},
                         rejected=False, base=vcs)

    def test_vcs_pr_dependency_direction(self):
        # PR may use operations and worktree may use Git. Keep the path-segment
        # bans on workflows and discover both directory and single-file siblings.
        vcs = self.root / "crates/orbit-engine/src/executor/automation/vcs"
        above = (
            "use super::delivery::Probe;",
            "use super::checks::Probe;",
            "use super::delivery::landing::Probe;",
            "use super::base::Probe;",
            "use super::push::Probe;",
            "use super::claim::Probe;",
            "use super::candidate::Probe;",
            "use super::{delivery::Probe};",
            "use super::delivery as renamed;\nfn probe() { renamed::Probe; }",
            "fn probe() { operations::delivery::read(); }",
            "pub(in crate::executor::automation::vcs::delivery) fn previous() {}",
            "use super::super::git::Probe;",
            "use super::super::{operations::Key, worktree::Probe};",
            "use crate::executor::automation::vcs::commit::handoff::Probe;",
            "use crate::executor::automation::vcs::cleanup::Probe;",
            "use crate::executor::automation::{vcs::{commit as changed}};",
            "use crate::executor::automation::vcs as repo;\nuse repo::git::Probe;",
            "mod inner { use super::super::super::r#git::Probe; }",
            "use super::super::*;",
            "use super::super::new_leaf::Probe;",
            "fn probe() { crate::executor::automation::vcs::new_subject::read(); }",
        )
        outside_worktree = (
            "use super::super::delivery::Probe;",
            "use super::super::{git::Reader, admission::Probe};",
            "use crate::executor::automation::{vcs::{commit::handoff as changed}};",
            "use crate::executor::automation::vcs as repo;\nuse repo::{operations::Key};",
            "use super::super::commit::delivery_marker as evidence;",
            "use super::super::cleanup::remove;",
            "mod inner { use super::super::super::r#pr::Probe; }",
            "use super::super::*;",
            "use super::super::new_leaf::Probe;",
            "fn probe() { crate::executor::automation::vcs::new_subject::read(); }",
        )
        named_delivery = (
            "use super::delivery::Probe;",
            "use super::super::delivery::Probe;",
            "use super::{delivery::Probe};",
            "fn probe() { crate::executor::automation::vcs::delivery::Probe; }",
            "use super::delivery as renamed;\nfn probe() { renamed::read(); }",
        )
        self.check_rows(
            [("pr/probe.rs", source + "\n") for source in above]
            + [(f"{subject}/probe.rs", source + "\n")
               for subject in ("worktree", "validation")
               for source in outside_worktree]
            + [
                ("validation/command/probe.rs", "use super::super::baseline::KnownRed;\n"),
                ("validation/evidence/probe.rs", "use super::super::command as run;\n"),
                ("validation/evidence/probe.rs",
                 "use crate::executor::automation::vcs::validation::{baseline as base};\n"),
                ("validation/probe.rs", "use super::super::worktree::Checkout;\n"),
                ("validation/probe.rs", "use crate::{pr::Reader, git::Reader as Git};\n"),
                ("validation/probe.rs", "use crate::review_gate as gate;\n"),
                ("worktree/probe.rs", "use crate::validation::CommandPort;\n"),
                ("pr/probe.rs", "use crate::git::Reader;\n"),
                ("pr/probe.rs", "use super::super::review::Gate;\n"),
                ("review/probe.rs", "use super::super::delivery::Probe;\n"),
                ("review/probe.rs", "use super::super::git::LocalReader;\n"),
                ("review/probe.rs", "use crate::context as host;\n"),
                ("review/probe.rs", "use crate::pr::{Reader as Forge, PullRequestStatus};\n"),
                ("review/probe.rs", "use crate::validation::CommandPort;\n"),
                ("review/probe.rs", "use crate::executor::automation::review as action;\n"),
                ("review/probe.rs", "use std::{fs as disk, time::Instant};\n"),
                ("review/probe.rs", "fn decide(query: impl Fn() -> bool) -> bool { query() }\n"),
                ("review/probe.rs", "use super::super::pr::*;\n"),
                ("review/probe.rs", "use super::super::candidate::push_batch_changes;\n"),
                ("candidate/checkout.rs", "use crate::executor::automation::vcs::deferred_sandbox::Probe;\n"),
                ("review/probe.rs", "use crate::run_review_skip_guard;\n"),
                ("validation/evidence/probe.rs", "use crate::validation::CommandPort;\n"),
                ("validation/evidence/probe.rs", "use super::super::CommandPort as Port;\n"),
                ("validation/evidence/probe.rs", "use super::super::*;\n"),
                ("validation/command/probe.rs", "use crate::{validation::verify_base_failure};\n"),
                ("validation/command/probe.rs", "use super::super::run_host_sandbox_test;\n"),
            ]
            + [(f"validation/{layer}/probe.rs", f"use super::super::{peer}::Probe;\n")
               for layer in ("evidence", "command", "baseline")
               for peer in ("adapter", "flaky", "host", "judgment", "log", "scope", "scratch_target")]
            + [(consumer, source + "\n")
               for consumer in ("checks/probe.rs", "candidate/resume/probe.rs")
               for source in named_delivery]
            + [("candidate/claim/probe.rs", "use super::super::super::delivery::Probe;\n"),
               ("candidate/validate.rs", "use super::super::delivery::landing::Probe;\n"),
               ("candidate/checkout.rs", "use crate::review_gate as gate;\n"),
               ("candidate/checkout.rs", "use super::super::review::Gate;\n"),
               ("candidate/checkout.rs", "use crate::review_skip_decision as skip;\n"),
               ("candidate/checkout.rs", "use super::super::delivery::base::chase;\n"),
               ("candidate/checkout.rs", "use super::super::*;\n"),
               ("candidate/checkout.rs", "use crate::landing_wait_gate_cleared as cleared;\n"),
               ("candidate/freshness/probe.rs", "use crate::executor::automation::vcs as root;\nuse root::delivery::Probe;\n")]
            + [("delivery/probe.rs", "use super::super::git::Probe;\n"),
               ("delivery/landing/probe.rs", "use super::super::super::{worktree, git::{Probe as Tool}};\n"),
               ("delivery/probe.rs", "use crate::git::Reader;\n"),
               ("delivery/probe.rs", "use crate::executor::automation::vcs as root;\nuse root::git::Probe;\n"),
               ("delivery/probe.rs", "fn probe() { crate::executor::automation::vcs::git::read(); }\n"),
               ("delivery/base/probe.rs", "use super::super::super::git::Probe;\n"),
               ("delivery/failure/probe.rs", "use super::super::super::git::Probe;\n"),
               ("delivery/complete/probe.rs", "use super::super::super::validation::Probe;\n"),
               ("delivery/probe.rs", "use crate::validation::CommandPort;\n")],
            rejected=True, base=vcs, shared={
                "validation/mod.rs": (
                    "mod adapter; mod flaky; mod host; mod judgment; mod log; mod scope; "
                    "mod scratch_target;\n"
                    "pub use command::{CommandPort, CommandRequest};\n"
                    "pub use host::run_host_sandbox_test;\n"
                ),
                "new_leaf.rs": "pub struct Probe;\n",
                "new_subject/mod.rs": "pub fn read() {}\n",
            })
        self.check_rejected_exact_rows(vcs, [
            (relative, source + "\n", 1)
            for relative in ("candidate/publication.rs", "candidate/claim/published.rs")
            for source in named_delivery
        ])
        self.check_rows([
            ("pr/probe.rs",
             "use super::super::operations;\n"
             "use super::answer::PullRequestStatus;\n"
             "use crate::executor::automation::vcs::{pr::Reader, operations::Key};\n"
             "use orbit_types::workflow::handoff::LandingRefusalReason;\n"
             "fn keep(base: &str) {\n"
             "    let pr = 1;\n"
             "    let checks = Vec::new();\n"
             "    let _ = (pr, checks, base);\n"
             "}\n"
             'const NOTE: &str = "delivery::checks landing base push claim";\n'
             "// crate::executor::automation::vcs::git::read\n"
             "pub(in crate::executor::automation::vcs::pr) fn previous_candidate_sha() {}\n"),
            ("validation/baseline/probe.rs", "use super::super::command::Command;\n"),
            ("review/probe.rs",
             "use super::super::candidate::{Revision, ValidationRecord};\n"
             "use crate::executor::automation::vcs::pr::answer::PullRequestStatus;\n"
             "use super::super::validation::BaseFailureVerdict;\n"
             "// std::time::Instant, crate::HostEnvironment\n"),
            ("validation/baseline/probe.rs",
             "use crate::executor::automation::vcs::validation::command::Command;\n"
             "pub(in crate::executor::automation::vcs::validation) fn choose() {}\n"),
            ("validation/command/probe.rs", "use super::super::evidence::CommandEvidence;\n"),
            ("validation/probe.rs", "use super::super::git::Reader;\nuse crate::git::Reader as Git;\n"),
            ("worktree/probe.rs",
             "use super::cleanup::remove;\n"
             "use super::super::git as local;\n"
             "use crate::executor::automation::vcs::{git::Reader, worktree::cleanup};\n"
             "use orbit_types::workflow::handoff::LandingRefusalReason;\n"
             "fn keep() { local::read(); cleanup::remove(); }\n"
             "// crate::executor::automation::vcs::delivery::publish\n"
             'const NOTE: &str = "vcs::pr::Reader";\n'),
            ("checks/probe.rs",
             "use super::super::pr::PullRequestStatus;\n"
             "fn keep(pr: u64) { let _ = pr; }\n"
             'const KEY: &str = "pr";\n'),
            ("delivery/probe.rs",
             "use super::super::{candidate::BaseMerge, worktree::head_commit};\n"
             "// crate::executor::automation::vcs::git::read\n"
             'const NOTE: &str = "vcs::git validation";\n'),
            ("candidate/claim/probe.rs", "use super::delivery::repository;\n"),
            ("candidate/resume/probe.rs",
             "use super::super::super::pr::identity::mismatches;\n"
             "use super::super::super::pr::PullRequestStatus;\n"
             "fn keep(pr: u64) { let _ = (pr, mismatches, PullRequestStatus); }\n"
             'const KEY: &str = "pr";\n'),
        ], rejected=False, base=vcs)
        self.check_files({
            "candidate/publication.rs": "use super::super::pr::Reader;\n",
            "candidate/claim/published.rs": "use super::super::super::pr::PullRequestStatus;\n",
        }, rejected=False, base=vcs)

    # What each VCS subject may use of the others, as in "Allowed dependencies" of
    # docs/design/vcs-domain/2_design.md.
    VCS_ALLOWED = {
        "git": "",
        "operations": "git",
        "worktree": "git",
        "commit": "git",
        "validation": "git",
        "pr": "operations",
        "checks": "git operations pr validation",
        "candidate": "git operations pr worktree validation commit checks",
        "review": "candidate validation pr",
        "delivery": "candidate review pr worktree commit checks operations",
    }

    def check_reported_under(self, base, files, rows):
        """Run the guard once; each row's line must be listed under that row's message.

        `rows` maps a message to the `(relative, line)` places it must list. The
        guard prints a check's hits first and its message after them.
        """
        with self.fixture_files(base, files):
            result = self.run_guard()
        self.assertEqual(result.stderr, "", result.stderr)
        self.assertEqual(result.returncode, 1, result.stdout)
        listed, hits = {}, set()
        for line in result.stdout.splitlines():
            if line.startswith(f"{self.root}/"):
                hits.add(":".join(line.split(":", 2)[:2]))
            else:
                listed.setdefault(line, set()).update(hits)
                hits = set()
        for message, places in rows.items():
            wanted = {f"{base / relative}:{line}" for relative, line in places}
            self.assertEqual(wanted - listed.get(message, set()), set(), message)

    def test_vcs_subject_rows(self):
        vcs = self.root / dependency_guard_fixture.VCS
        path = "crate::executor::automation::vcs"
        subjects = tuple(self.VCS_ALLOWED)
        self.assertEqual(set(subjects), set(dependency_guard_fixture.VCS_SUBJECTS))
        # Each subject's item, re-exported by all three modules that do so.
        facades = {
            "mod.rs": "pub fn root_item() {}\n" + "".join(
                f"pub use {subject}::{subject}_item;\n" for subject in subjects),
            "../mod.rs": "".join(
                f"pub use vcs::{{{subject}_item as {subject}_action}};\n" for subject in subjects),
            "../../../lib.rs": "".join(
                f"pub use executor::automation::vcs::{subject}_item as {subject}_root;\n"
                for subject in subjects)
            # As in the engine, `crate::git` also carries an item of operations.
            + "pub mod git {\n    pub use crate::executor::automation::vcs::git::*;\n"
              "    pub use crate::executor::automation::vcs::operations_item;\n}\n",
        }
        # Each brings a re-exporting module's items, or the module itself, in unnamed.
        globs = ("use super::super::*;", "use super::super::super::*;", f"use {path}::*;",
                 "use crate::executor::automation::*;", "use crate::executor::*;",
                 "use crate::executor::automation as actions;\nuse actions::*;", "use crate::*;")

        def shapes(used):
            return (
                f"use super::super::{used}::Probe;",
                f"use {path}::{used} as renamed;",
                f"use crate::executor::automation::{{vcs::{{{used}::{{Probe as Tool}}}}}};",
                f"fn probe() {{ {path}::{used}::read(); }}",
                f"use {path}::{used}_item;",
                f"use super::super::{{{used}_item as renamed}};",
                f"fn probe() {{ {path}::{used}_item(); }}",
                f"use crate::executor::automation::{used}_action;",
                f"use crate::{{{used}_root as renamed}};",
                f"fn probe() {{ crate::{used}_root(); }}",
            )

        files, rows, accepted = dict(facades), {}, dict(facades)
        for subject, allowed in self.VCS_ALLOWED.items():
            allowed = allowed.split()
            places = rows[f"orbit-engine vcs {subject} may depend only on "
                          f"{' '.join(allowed) or 'nothing'} among VCS siblings"] = []
            refused = [source for other in subjects if other not in (subject, *allowed)
                       for source in shapes(other)]
            refused += [f"use super::super::{entry}::Probe;" for entry in dependency_guard_fixture.VCS_ENTRY_POINTS]
            refused += [f"use {path}::root_item;", *globs]
            if "operations" not in (subject, *allowed):
                refused += ["use crate::git::operations_item;", "use crate::git::*;"]
            # The last line of a row is the import or use that must be reported.
            files[f"{subject}/refused.rs"] = "\n".join(refused) + "\n"
            line = 0
            for source in refused:
                line += source.count("\n") + 1
                places.append((f"{subject}/refused.rs", line))
            accepted[f"{subject}/allowed.rs"] = "\n".join(
                [source for other in (subject, *allowed) for source in shapes(other)]
                + (["use crate::git::*;"] if {"git", "operations"} <= set(allowed) else [])
                + [f"// {path}::delivery::Probe", 'const NOTE: &str = "vcs::review_gate";']) + "\n"
            # Plant a refused import in every directory the subject has today, so a
            # file moved below any of them is still read.
            source = SCRIPTS.parents[1] / dependency_guard_fixture.VCS
            upper = "review_gate" if subject == "delivery" else "delivery"
            for directory in sorted((source / subject).rglob("*/")):
                relative = directory.relative_to(source)
                if "tests" not in relative.parts:
                    files[f"{relative}/moved.rs"] = f"use {path}::{upper}::Probe;\n"
                    places.append((f"{relative}/moved.rs", 1))
        self.check_reported_under(vcs, files, rows)
        self.check_files(accepted, rejected=False, base=vcs)

    def test_recovery_callbacks_start_no_run(self):
        core = self.root / "crates/orbit-core/src"
        host = "adapter/engine_host/runtime_host"
        exports = {"app/run/mod.rs":
                   "pub(crate) use resume::{ResumePlan, submit_resume_run};\n"
                   "pub use pipeline::{\n    execute_pipeline_run_worker, submit_ship_run,\n"
                   "    submit_v2_run, wake_parked_job_runs,\n};\n"}
        refused = (
            "use crate::app::run::submit_resume_run;",
            "use crate::app::run::{ResumePlan, submit_ship_run as ship};",
            "use crate::app::run as app; fn probe() { app::submit_resume_run(); }",
            "fn probe() { crate::app::run::submit_ship_run(); }",
            "fn probe() { crate::app::run::spawn_claimed_leaf_worker(); }",
            "use crate::app::run::start_task_pr_auto_fix;",
            "use crate::app::run::submit_v2_run;",
            "use crate::app::run::{execute_pipeline_run_worker};",
            "fn probe() { crate::app::run::wake_parked_job_runs(); }",
            "use crate::app::run::*;",
            "use crate::app::*;",
            "use crate::*;",
            f"use crate::{host.replace('/', '::')}::claims::insert_job_run;",
            f"use crate::{host.replace('/', '::')}::claims::*;",
            f"use crate::{host.replace('/', '::')}::*;",
        )
        accepted = (
            "use crate::app::run::{ResumePlan, admit_run_final_recovery, ensure_run_not_terminal};\n"
            "use crate::app::run;\n"
            "fn submit_resume_run() { run::apply_run_final_recovery(); }\n"
            f"use crate::{host.replace('/', '::')}::claims::get_job_run;\n"
            "// crate::app::run::submit_resume_run starts a run.\n"
        )
        callbacks = ("host/recovery", "activity_tools", "auto_task", "checkpoints", "crew",
                     "invocation", "recovery", "recovery_evidence")
        self.check_reported_under(
            core,
            {**exports, **{f"{host}/{name}.rs": "\n".join(refused) + "\n" for name in callbacks}},
            {f"orbit-core recovery callback {name} must not start a run":
             [(f"{host}/{name}.rs", line + 1) for line in range(len(refused))]
             for name in callbacks})
        self.check_files({**exports, **{f"{host}/{name}.rs": accepted for name in callbacks}},
                         rejected=False, base=core)

    def test_missing_config_scan_paths_fail_closed(self):
        src = self.root / "crates/orbit-config/src"
        for relative in ("alias.rs", "registry"):
            with self.subTest(path=relative):
                path = src / relative
                parked = path.with_name(path.name + ".parked")
                path.rename(parked)
                try:
                    result = self.run_guard()
                    self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertNotIn("dependency direction guard passed", result.stdout)
                finally:
                    parked.rename(path)

    def test_missing_tag_instruction_scan_path_fails_closed(self):
        path = self.unit / "tag_instruction.rs"
        path.unlink()
        result = self.run_guard()
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("dependency scan path missing", result.stderr)
        self.assertIn("tag_instruction.rs", result.stderr)
        self.assertNotIn("dependency direction guard passed", result.stdout)

    def test_failed_workspace_dependency_listing_does_not_pass(self):
        cargo = self.root / "bin" / "cargo"
        cargo.write_text(
            "#!/bin/sh\n"
            "count_file=\"$GUARD_TEST_CARGO_COUNT\"\n"
            "count=0\n"
            "if [ -f \"$count_file\" ]; then count=$(cat \"$count_file\"); fi\n"
            "count=$((count + 1))\n"
            "printf '%s\\n' \"$count\" > \"$count_file\"\n"
            "if [ \"$count\" -ge 2 ]; then\n"
            "  echo \"metadata unavailable\" >&2\n"
            "  exit 1\n"
            "fi\n"
            "exec cat \"$GUARD_TEST_METADATA\"\n"
        )
        cargo.chmod(0o755)
        count_file = self.root / "cargo-count"
        env = dict(self.env, GUARD_TEST_CARGO_COUNT=str(count_file))
        result = self.run_guard(env)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("workspace dependency listing failed", result.stdout + result.stderr)
        self.assertNotIn("dependency direction guard passed", result.stdout)

    def test_helper_only_scan_roots_fail_closed_when_missing(self):
        # super_chains_into rglobs a module. A missing
        # path must fail closed, the way the ripgrep roots already do. The
        # routine app and runtime scan boundary are not ripgrep roots.
        cases = (
            self.root / "crates/orbit-core/src/app/routine",
            self.root / "crates/orbit-core/src/runtime",
        )
        for path in cases:
            with self.subTest(path=path.name):
                path.rmdir()
                try:
                    result = self.run_guard()
                    self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertIn("dependency scan path missing", result.stderr)
                    self.assertIn(path.name, result.stderr)
                    self.assertNotIn("dependency direction guard passed", result.stdout)
                finally:
                    path.mkdir()

    def test_missing_scan_paths_fail_closed(self):
        for relative in ("../app/task", "../migrate", "../app/automation", "../app/host", "../app/doctor"):
            with self.subTest(path=relative):
                path = self.unit / relative
                # Park the tree aside: app/task holds the fixture's flow directories.
                parked = self.root / f"parked-{path.name}"
                path.rename(parked)
                try:
                    result = self.run_guard()
                    self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertNotIn("dependency direction guard passed", result.stdout)
                finally:
                    parked.rename(path)

    def test_host_and_doctor_name_the_browser_kit_through_orbit_exec(self):
        # [ORB-31629] The host and doctor apps reach the browser kit through
        # `orbit-exec`. `crate::bootstrap::browser_kit` is a test-support alias,
        # so a production path through it is the reversed edge. Their other
        # bootstrap and composition imports stay outside this check.
        self.check_rows([
            ("../app/host/probe.rs", "use crate::bootstrap::browser_kit::KitLayout;\n"),
            ("../app/doctor/probe.rs", "use crate::bootstrap::{\n    browser_kit::KitLayout,\n};\n"),
            ("../app/host/nested/mod.rs",
             "use super::super::super::bootstrap::browser_kit::KitLayout;\n"),
        ], rejected=True)
        self.check_rows([
            ("../app/host/kit.rs",
             "use orbit_exec::browser_kit::{KitLayout, PLAYWRIGHT_VERSION};\n"),
            ("../app/host/sandbox.rs",
             "use crate::bootstrap::linux_sandbox_host::BwrapSource;\n"),
            ("../app/doctor/note.rs", "// crate::bootstrap::browser_kit was the old path.\n"),
        ], rejected=False)

    def test_doctor_names_no_composition_path(self):
        # [ORB-40290] The doctor app receives its store opener through
        # `app::doctor::Host`, so no production path in it names
        # `crate::composition`. `crate::Core` stays accepted.
        self.check_rows([
            ("../app/doctor/store_opener_probe.rs",
             "fn open() {\n    let _ = crate::composition::store_opener();\n}\n"),
            ("../app/doctor/store_opener/nested/mod.rs",
             "use crate::composition::store_opener;\n"),
        ], rejected=True)
        self.check_rows([
            ("../app/doctor/store_opener_note.rs",
             "use crate::Core;\n"),
        ], rejected=False)

    def test_update_reaches_the_authority_ledger_through_its_unit(self):
        # The updater reads the authorities a layout migration must fence from
        # `unit::authority_ledger`, never through composition or bootstrap.
        self.check_rows([
            ("../app/update/admission.rs",
             "let fenced = crate::composition::layout_migration_fenced_authorities(a, b, c);\n"),
            ("../app/update/admission.rs",
             "let _ = crate::adapter::foo::bar();\n"),
            ("../app/update/admission.rs",
             "let _ = super::super::super::adapter::foo::bar();\n"),
            ("../app/update/admission.rs",
             "let _ = crate::bootstrap::foo::bar();\n"),
        ], rejected=True)
        self.check_rows([
            ("../app/update/admission.rs",
             "let fenced = crate::unit::authority_ledger::layout_migration_fenced_authorities(a, b, c);\n"),
        ], rejected=False)

    def run_guard(self, env=None, shell="bash", guard=None):
        """Run the public guard script once over the case's fixture tree."""
        with GUARD_RUNS_LOCK:
            GUARD_RUNS[0] += 1
        command = [shell, str(guard or self.guard)]
        deadline = self.guard_deadline_seconds or GUARD_TIMEOUT_SECONDS
        with _fixture_process(command, env=env or self.env) as process:
            return self._supervise_group(
                process,
                command,
                timeout_seconds=deadline,
                timeout_message=f"dependency guard timed out after {deadline}s",
            )

    def defer_batch(self, kind, *details):
        """Hand a batch to the deferred run instead of running the guard now.

        Returns False, running nothing, when the concurrent runner is not
        collecting, so the caller checks the batch itself.
        """
        if DEFERRED is None:
            return False
        sequence = getattr(self, "batch_sequence", 0)
        self.batch_sequence = sequence + 1
        batch = (batches.AcceptedBatch if kind == "accepted" else batches.RejectedBatch)(
            self.id(), sequence, *details)
        with DEFERRED_LOCK:
            DEFERRED[kind].append(batch)
        return True

    def deferred_tag(self):
        """A file-name token no other case's rows share, so rows never collide."""
        return f"{zlib.crc32(self.id().encode()):08x}_{getattr(self, 'batch_sequence', 0)}_"

    def relative_path(self, base, relative):
        return Path(os.path.normpath(base / relative)).relative_to(self.root)

    def accepted_problems(self, files):
        """Run the guard over `files` (relative to the root); name what it reports."""
        with self.fixture_files(self.root, files):
            result = self.run_guard()
            problems = []
            if result.stderr:
                problems.append(f"stderr: {result.stderr}")
            if result.returncode != 0:
                problems.append(f"exit {result.returncode}: {result.stdout}")
            problems += [f"reported {relative}" for relative in files
                         if f"{self.root / relative}:" in result.stdout]
            return problems

    def run_rejected_group(self, group):
        """Run the guard over one group's tree; return (reported claims, result)."""
        with self.fixture_files(self.root, group.files()):
            result = self.run_guard()
        return batches.reported_rows(group, self.root, result.stdout), result

    def rejected_problems(self, batch):
        """Run one rejected batch alone, as an isolated case would; name what is wrong."""
        group = batches.RejectedGroup()
        group.try_add(batch)
        reported, result = self.run_rejected_group(group)
        problems = []
        if result.stderr:
            problems.append(f"stderr: {result.stderr}")
        if result.returncode != 1:
            problems.append(f"exit {result.returncode}, expected 1: {result.stdout}")
        problems += [f"not reported: {claim[1].path}: {claim[1].source!r}"
                     for claim in group.claims if claim not in reported]
        return problems

    def test_deferred_batches_report_as_expected(self):
        """Run the batches the other cases deferred, grouped into few guard runs.

        The runner calls this case after the others finish. Accepted batches run
        together per compatible group. Rejected batches run in waves: each wave
        removes the rows the guard reported, so a row the guard's `||` chains hid
        behind an earlier detector's hit is reported in a later wave, without
        the row that hid it. A row left over when a wave reports nothing new fails.
        """
        if DEFERRED is None:
            self.fail("deferred batch collector requires the default concurrent runner")
        deferred = DEFERRED
        for files, members in batches.pack_accepted(deferred["accepted"]):
            problems = self.accepted_problems(files)
            if not problems:
                continue
            # Attribute the failure: rerun each deferred batch alone.
            failed_alone = False
            for batch in members:
                with self.subTest(deferred_from=batch.test, batch=batch.sequence):
                    alone = self.accepted_problems(batch.files)
                    failed_alone |= bool(alone)
                    self.assertEqual(alone, [], alone)
            if not failed_alone:
                self.fail("accepted batches pass alone but not together: " + "; ".join(problems))
        pending = list(deferred["rejected"])
        while pending:
            reported = []
            for group in batches.pack_rejected(pending):
                found, result = self.run_rejected_group(group)
                self.assertEqual(result.stderr, "", result.stderr)
                if found:
                    self.assertEqual(result.returncode, 1, result.stdout)
                    reported += found
            if not reported:
                break
            pending = batches.unreported_batches(pending, reported)
        for batch in pending:
            with self.subTest(deferred_from=batch.test, batch=batch.sequence):
                alone = self.rejected_problems(batch)
                self.assertEqual(alone, [], alone)
                self.fail("rejected rows reported alone but not in the shared runs: "
                          f"{[row.source for row in batch.rows]}")

    @contextmanager
    def fixture_files(self, base, files):
        """Restore existing scan roots and remove newly written files after a run."""
        originals = {}
        try:
            for relative, source in files.items():
                path = base / relative
                originals[path] = path.read_bytes() if path.exists() else None
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(source)
            yield
        finally:
            for path, original in originals.items():
                if original is None:
                    path.unlink(missing_ok=True)
                else:
                    path.write_bytes(original)

    def check_files(self, files, rejected, base=None):
        base = base or self.unit
        if not rejected and self.defer_batch("accepted", {
                str(self.relative_path(base, relative)): source
                for relative, source in files.items()}):
            return
        with self.fixture_files(base, files):
            result = self.run_guard()
            self.assertEqual(result.stderr, "", result.stderr)
            self.assertEqual(result.returncode, 1 if rejected else 0, result.stdout)
            if not rejected:
                for relative in files:
                    self.assertNotIn(f"{base / relative}:", result.stdout)

    def check_rejected_exact_rows(self, base, rows, shared=None, rg_single_file=False, shell="bash"):
        """Assert a diagnostic for each exact-path snippet at its own line.

        Rows give the path, snippet, and its diagnostic line (one-based).
        Batch independent rules or snippets that reach the same branch of a
        short-circuit chain. An explicit-file ripgrep scan omits the filename.
        """
        files = dict(shared or {})
        next_line = {}
        diagnostics = []
        for relative, source, line in rows:
            self.assertNotIn(relative, shared or {})
            start = next_line.get(relative, 1)
            self.assertTrue(source.endswith("\n"), source)
            files[relative] = files.get(relative, "") + source
            next_line[relative] = start + source.count("\n")
            diagnostics.append((relative, start + line - 1, source.splitlines()[line - 1]))
        if rg_single_file:
            self.assertEqual(len(next_line), 1)
        with self.fixture_files(base, files):
            result = self.run_guard(shell=shell)
            self.assertEqual(result.stderr, "", result.stderr)
            self.assertEqual(result.returncode, 1, result.stdout)
            output = set(result.stdout.splitlines())
            for relative, line, source in diagnostics:
                with self.subTest(path=relative, line=line, source=source):
                    location = f"{line}" if rg_single_file else f"{base / relative}:{line}"
                    self.assertIn(f"{location}:{source}", output, result.stdout)

    def check_rows(self, rows, rejected, shared=None, base=None):
        """Run the guard once over independent `(relative, source)` rows.

        The guard reads each source file on its own and reports every hit as
        `<path>:<line>:`, so a rejected row must be named by its own path, which
        the exit status alone could not show. Accepted rows pass together only
        if each passes. Rows must reach one detector chain: the guard's `||`
        chains stop at the first detector with a hit, and a row hidden that way
        fails here by name. Each file keeps its row's directory depth, which is
        what a `super::` chain resolves against. `shared` holds exact-path files
        every row needs, such as a method's defining module. `base` is the source
        directory rows are relative to, by default orbit-core's unit layer.
        """
        base = base or self.unit
        deferred = DEFERRED is not None
        # A deferred row's name carries its case, so rows from different cases
        # never write the same file and can share one guard run.
        tag = self.deferred_tag() if deferred else ""
        paths = {}
        for index, (relative, source) in enumerate(rows):
            path = Path(os.path.normpath(base / relative))
            if path.name != "mod.rs":
                path = path.with_name(f"{path.stem}_row{tag}{index}.rs")
            self.assertNotIn(path, paths, relative)
            paths[path] = (relative, source)
        written = [Path(os.path.normpath(base / relative)) for relative in shared or {}]
        if deferred:
            shared_files = {str(path.relative_to(self.root)): source
                            for path, source in zip(written, (shared or {}).values())}
            if rejected:
                self.defer_batch("rejected", tuple(
                    batches.Row(str(path.relative_to(self.root)), source, path.name == "mod.rs")
                    for path, (_, source) in paths.items()), shared_files)
            else:
                self.defer_batch("accepted", {
                    **shared_files,
                    **{str(path.relative_to(self.root)): source
                       for path, (_, source) in paths.items()}})
            return
        files = {
            **{str(path.relative_to(self.root)): source
               for path, source in zip(written, (shared or {}).values())},
            **{str(path.relative_to(self.root)): source
               for path, (_, source) in paths.items()},
        }
        with self.fixture_files(self.root, files):
            result = self.run_guard()
            self.assertEqual(result.stderr, "", result.stderr)
            for path, row in paths.items():
                with self.subTest(row=row):
                    if rejected:
                        self.assertIn(f"{path}:", result.stdout)
                    else:
                        self.assertNotIn(f"{path}:", result.stdout)
            self.assertEqual(result.returncode, 1 if rejected else 0, result.stdout)

    def test_function_calls_from_task_into_upper_modules_rejected(self):
        # Each owner defines its own function, so a row's call is reported by
        # the path that names that owner.
        owners = {"automation": "app::automation", "tag_instruction": "unit::tag_instruction",
                  "review": "app::review"}
        self.check_rows(
            [("../app/task/worker.rs",
              "fn drive_task(rt: &OrbitRuntime) {\n"
              f"    crate::{path}::fresh_{owner}_function(rt);\n}}\n")
             for owner, path in owners.items()],
            rejected=True,
            shared={(f"{owner}.rs" if owner == "tag_instruction" else f"../app/{owner}/state.rs"):
                    f"pub(crate) fn fresh_{owner}_function(rt: &OrbitRuntime) {{}}\n"
                    for owner in owners})

    def test_function_calls_from_task_into_single_file_upper_module_rejected(self):
        # [ORB-22289] `tag_instruction` is one file, not a directory; a path
        # into it from task is refused like a path into a directory module.
        self.check_files({
            "tag_instruction.rs":
                "pub(crate) fn fresh_owner_function(rt: &OrbitRuntime) {}\n",
            "../app/task/worker.rs":
                "fn drive_task(rt: &OrbitRuntime) {\n"
                "    crate::unit::tag_instruction::fresh_owner_function(rt);\n}\n",
        }, rejected=True)

    def test_app_scoped_functions_refused_from_task_files(self):
        # A function scoped to `app` is still named by a path, absolute or
        # through a `super::` chain, and task may not name automation.
        core = self.root / "crates/orbit-core/src"
        caller = "app/task/worker.rs"
        self.check_rejected_exact_rows(core, [
            (caller, "fn drive(runtime: &OrbitRuntime) {\n"
                     "    crate::app::automation::app_probe(runtime);\n}\n", 2),
            (caller, "fn drive_again(runtime: &OrbitRuntime) {\n"
                     "    super::super::automation::app_parent_probe(runtime);\n}\n", 2),
        ], shared={
            "app/automation/state.rs":
                "pub(in crate::app) fn app_probe(rt: &OrbitRuntime) {}\n"
                "pub(in super::super) fn app_parent_probe(rt: &OrbitRuntime) {}\n",
        })

    def test_task_reaches_codebase_only_through_its_port(self):
        # [ORB-22625] Task imported codebase's block classifier and called its
        # done-landing hook directly, climbing task -> codebase -> distributed.
        # `app::codebase` is reached only through `TaskCodebasePort` bound in
        # `app::port`. One detector per call: the guard's chains stop at the
        # first hit.
        core_src = self.root / "crates/orbit-core/src"
        for rows in (
            [("../app/task/blocked_recovery/readout.rs",
              "use crate::app::codebase::{BlockCause, classify_block};\n")],
            [("../app/task/probe.rs", "use crate::app::{\n    codebase::Probe,\n};\n")],
            [("../app/task/probe/mod.rs", "use super::super::super::app::codebase::Probe;\n"),
             ("../app/task/blocked_recovery/probe.rs",
              "use super::super::super::super::app::{codebase::Probe};\n")],
        ):
            self.check_rows(rows, rejected=True)
        self.check_files({
            "app/task/mod.rs": "pub(crate) trait TaskCodebasePort {\n"
                                       "    fn record_landed_probe(&self);\n}\n",
            "app/task/resolves.rs":
                "impl OrbitRuntime {\n    pub(crate) fn drive_task(&self) {\n"
                "        crate::app::port::TaskCodebase { rt: self }.record_landed_probe();\n"
                "    }\n}\n",
            "app/codebase/diff_stat.rs":
                "impl TaskCodebasePort for TaskPort<'_> {\n    fn record_landed_probe(&self) {}\n}\n",
            "app/codebase/fact/block_cause.rs":
                "use crate::unit::distributed::LeafSettlement;\n"
                "pub(crate) use crate::app::task::classify_block;\n",
        }, rejected=False, base=core_src)

    def test_task_reaches_resident_only_through_its_port(self):
        # Task reaches resident policy through the task-owned port.
        self.check_rows([
            ("../app/task/update/field.rs", "use crate::app::resident;\n"),
            ("../app/task/probe.rs", "use crate::{app::{resident::Probe}};\n"),
            ("../app/task/probe/mod.rs", "use super::super::super::app::resident::Probe;\n"),
            ("../app/task/update/probe.rs", "use super::super::super::super::{app::resident::Probe};\n"),
            ("../app/task/decision/answering.rs",
             "fn drive_task(rt: &OrbitRuntime) { crate::app::resident::apply_resident_grant_answer(rt); }\n"),
            ("../app/task/update/locked.rs",
             "use crate::app;\nfn drive_task(rt: &OrbitRuntime) { app::resident::validate_resident_comment_write(rt); }\n"),
        ], rejected=True)
        self.check_files({
            "../app/task/port/resident_port.rs": "pub(crate) trait TaskResidentPort {\n"
                                     "    fn admit_locked_resident_comment(&self);\n}\n",
            "../app/task/update/locked.rs":
                "use crate::app::port::TaskResident;\n"
                "use crate::app::task::TaskResidentPort;\n"
                "fn drive_task(rt: &OrbitRuntime) {\n"
                "    TaskResident(rt).admit_locked_resident_comment();\n}\n",
            "../app/resident/comment.rs":
                "use crate::app::task::TaskUpdateParams;\n"
                "pub(super) fn validate_resident_comment_write(rt: &OrbitRuntime) {}\n",
            "../app/resident/task_port.rs":
                "use crate::app::task::TaskResidentPort;\n"
                "impl TaskResidentPort for TaskPort<'_> {\n"
                "    fn admit_locked_resident_comment(&self) {\n"
                "        super::comment::validate_resident_comment_write(self.0);\n    }\n}\n",
        }, rejected=False)

    def test_task_reaches_notice_only_through_its_port(self):
        # [ORB-23017], [ORB-28427] notice and search sit in `app/` above
        # `task`. Task reaches notice only through `app::port` and its own
        # port traits.
        self.check_rows([
            ("../app/task/resolves.rs", "use crate::app::notice::Probe;\n"),
            ("../app/task/probe.rs", "use crate::app::{\n    notice::Probe,\n};\n"),
            ("../app/task/probe_search.rs", "use crate::app::search::Probe;\n"),
            ("../app/task/probe_agent.rs", "use crate::app::{ /* note */ agent::Probe };\n"),
            ("../app/task/probe/mod.rs", "use super::super::super::app::notice::Probe;\n"),
            ("../app/task/resolves.rs", "use super::super::super::app::notice::Probe;\n"),
            ("../app/task/alias.rs", "use crate::app as a;\nfn f() { a::notice::close(); }\n"),
        ], rejected=True)
        self.check_rows([
            ("../app/notice/probe.rs", "use crate::adapter::Probe;\n"),
            ("../app/search/probe.rs", "use crate::bootstrap::Probe;\n"),
        ], rejected=True)
        self.check_files({
            "../app/task/port/notice_port.rs":
                "pub(crate) trait TaskNoticePort {\n"
                "    fn close_linked_notices_for_done_transition(&self);\n}\n",
            "../app/task/resolves.rs":
                "use crate::app::task::TaskNoticePort;\n"
                "impl OrbitRuntime {\n    pub(crate) fn drive_task(&self) {\n"
                "        crate::app::port::TaskNotice(self).close_linked_notices_for_done_transition();\n"
                "    }\n}\n",
            "../app/port.rs":
                "pub(crate) use super::notice::TaskPort as TaskNotice;\n",
            "../app/notice/close.rs":
                "pub(crate) struct TaskPort<'a>(pub(crate) &'a OrbitRuntime);\n"
                "impl TaskNoticePort for TaskPort<'_> {\n"
                "    fn close_linked_notices_for_done_transition(&self) {}\n}\n",
            "../app/notice/authority.rs": "use crate::app::task::TaskRecords;\n",
        }, rejected=False)

    def test_exec_imports_audit_settlement_without_the_adapter(self):
        # The command chokepoint owns the settlement marker and the audit
        # role-label rule; the adapter imports them from `app::exec`, so the
        # chokepoint never names the adapter.
        self.check_rows([
            ("../app/exec/audit/scope.rs",
             "use crate::adapter::command::take_tool_audit_recorded;\n"),
        ], rejected=True)
        self.check_rows([
            ("../app/exec/audit/scope.rs",
             "use crate::app::exec::take_tool_audit_recorded;\n"),
        ], rejected=False)

    def test_task_cannot_reach_app_agent(self):
        # The app reads from task, so a direct path back would close a cycle.
        for rows in (
            [("../app/task/decision/answering.rs", "use crate::app::agent::Probe;\n")],
            [("../app/task/probe.rs", "use crate::app::{\n    agent::Probe,\n};\n")],
            [("../app/task/probe/mod.rs", "use super::super::super::app::agent::Probe;\n"),
             ("../app/task/decision/probe.rs", "use super::super::super::super::app::{agent::Probe};\n")],
        ):
            self.check_rows(rows, rejected=True)

    def test_lower_modules_cannot_reach_workspace_auto(self):
        lowers = ("../app/task", "../app/run", "../app/automation", "../app/review", "../unit/distributed",
                  "../unit/pull_drain", "../unit/admission")
        self.check_rows([
            row for lower in lowers for row in (
                (f"{lower}/probe.rs", "use crate::unit::workspace_auto::Probe;\n"),
                (f"{lower}/deep/probe.rs",
                 "fn probe(rt: &OrbitRuntime) {\n"
                 "    crate::unit::workspace_auto::workspace_auto_readiness(rt, &[], None, 50, &[]);\n}\n"),
                (f"{lower}/probe.rs", "use crate::unit::{\n    workspace_auto::Probe,\n};\n"),
                (f"{lower}/probe.rs",
                 "use super::super::super::unit::workspace_auto::Probe;\n"),
            )
        ], rejected=True)

    def test_lower_modules_cannot_reach_the_forecast(self):
        lowers = ("../app/task", "../app/run", "../app/automation", "../app/review", "../unit/distributed",
                  "../unit/pull_drain", "../unit/admission", "../unit/workspace_auto")
        self.check_rows([
            row for lower in lowers for row in (
                (f"{lower}/probe.rs", "use crate::unit::backlog_forecast::Probe;\n"),
                (f"{lower}/deep/probe.rs",
                 "fn probe(rt: &OrbitRuntime) {\n"
                 "    crate::unit::backlog_forecast::backlog_forecasts(rt, 1);\n}\n"),
                (f"{lower}/probe.rs", "use crate::unit::{\n    backlog_forecast::Probe,\n};\n"),
                (f"{lower}/probe.rs",
                 "use super::super::super::unit::backlog_forecast::Probe;\n"),
            )
        ], rejected=True)

    def test_task_cannot_name_the_forecast(self):
        shim = ("pub use crate::unit::backlog_forecast::BacklogForecastHistory;\n"
                "pub use crate::unit::backlog_forecast::COMPUTE_BUDGET_ENV;\n")
        # A task flow's mod.rs re-exports are no exception.
        self.check_files({"../app/task/probe/mod.rs": shim}, rejected=True)
        self.check_rows([
            ("../app/task/probe/mod.rs", "pub use crate::unit::backlog_forecast::Options;\n"),
            ("../app/task/worker.rs", shim),
            ("../app/task/grouped.rs", "use crate::unit::{backlog_forecast::BacklogForecastHistory};\n"),
            ("../app/task/chain.rs",
             "pub use super::super::super::unit::backlog_forecast::BacklogForecastHistory;\n"),
        ], rejected=True)

    def test_forecast_codebase_edge_is_exactly_the_authorized_call(self):
        core_src = self.root / "crates/orbit-core/src"
        codebase = "pub(crate) fn task_riskiness_model(rt: &OrbitRuntime) {}\n"
        allowed = (
            "use crate::app::codebase::task_riskiness_model;\n"
            "// task_riskiness_model mentioned in a comment stays ignored.\n"
            "fn assemble(runtime: &OrbitRuntime) {\n"
            "    let risk_model = task_riskiness_model(runtime)?;\n}\n"
        )
        self.check_files({
            "app/codebase/risk.rs": codebase,
            "unit/backlog_forecast/assembly.rs": allowed,
        }, rejected=False, base=core_src)
        for relative, source in (
            ("unit/backlog_forecast/assembly.rs",
             "fn assemble(runtime: &OrbitRuntime) {\n"
             "    let risk_model = crate::app::codebase::task_riskiness_model(runtime)?;\n}\n"),
            ("unit/backlog_forecast/assembly.rs",
             "fn assemble(runtime: &OrbitRuntime) {\n"
             "    crate::app::codebase::other_codebase_function(runtime);\n}\n"),
            ("unit/backlog_forecast/projection.rs", allowed),
            ("unit/backlog_forecast/assembly.rs", "use crate::app::codebase::Probe;\n"),
            ("unit/backlog_forecast/assembly.rs",
             "use crate::app::codebase::task_riskiness_model as risk_fn;\n"
             "fn assemble(runtime: &OrbitRuntime) {\n"
             "    let risk_model = risk_fn(runtime)?;\n}\n"),
            ("unit/backlog_forecast/assembly.rs",
             "use crate::app::codebase::{task_riskiness_model};\n"
             "fn assemble(runtime: &OrbitRuntime) {\n"
             "    let risk_model = task_riskiness_model(runtime)?;\n}\n"),
            ("unit/backlog_forecast/assembly.rs",
             "pub use crate::app::codebase::task_riskiness_model;\n"
             "fn assemble(runtime: &OrbitRuntime) {\n"
             "    let risk_model = task_riskiness_model(runtime)?;\n}\n"),
            ("unit/backlog_forecast/assembly.rs",
             "mod inner {\n"
             "    use crate::app::codebase::task_riskiness_model;\n"
             "    fn assemble(runtime: &OrbitRuntime) {\n"
             "        let risk_model = task_riskiness_model(runtime)?;\n"
             "    }\n}\n"),
            ("unit/backlog_forecast/assembly.rs",
             "use crate::app::codebase::task_riskiness_model; // extra\n"
             "fn assemble(runtime: &OrbitRuntime) {\n"
             "    let risk_model = task_riskiness_model(runtime)?;\n}\n"),
            ("unit/backlog_forecast/assembly.rs",
             "use crate::app::codebase::task_riskiness_model;\n"),
            ("unit/backlog_forecast/assembly.rs",
             "use crate::app::codebase::task_riskiness_model;\n"
             "fn assemble(runtime: &OrbitRuntime) {\n"
             "    let risk_model = task_riskiness_model(runtime)?;\n"
             "    let extra = task_riskiness_model(runtime)?;\n}\n"),
            ("unit/backlog_forecast/assembly.rs",
             "use crate::app::codebase::task_riskiness_model;\n"
             "fn assemble(runtime: &OrbitRuntime) {\n"
             "    let risk_model = task_riskiness_model(runtime)?;\n}\n"
             "fn second(runtime: &OrbitRuntime) {\n"
             "    let risk_model = task_riskiness_model(runtime)?;\n}\n"),
            ("unit/backlog_forecast/assembly.rs",
             "use crate::app::codebase::task_riskiness_model;\n"
             "fn assemble(other: &OrbitRuntime) {\n"
             "    let risk_model = task_riskiness_model(other)?;\n}\n"),
            ("unit/backlog_forecast/assembly.rs",
             "use crate::app::codebase::task_riskiness_model;\n"
             "fn assemble(runtime: &OrbitRuntime) {\n"
             "    let f = task_riskiness_model;\n"
             "    let risk_model = f(runtime)?;\n}\n"),
            ("unit/backlog_forecast/assembly.rs",
             "use crate::app::codebase::task_riskiness_model;\n"
             "pub use self::task_riskiness_model;\n"
             "fn assemble(runtime: &OrbitRuntime) {\n"
             "    let risk_model = task_riskiness_model(runtime)?;\n}\n"),
            ("unit/backlog_forecast/assembly.rs",
             "use crate::app::{codebase as risk};\n"),
            ("unit/backlog_forecast/assembly.rs",
             "use super::super::super::app::codebase::Probe;\n"),
            ("app/codebase/probe.rs", "use crate::unit::backlog_forecast::Probe;\n"),
            ("app/codebase/probe.rs",
             "use super::super::super::unit::{backlog_forecast::Probe};\n"),
        ):
            with self.subTest(relative=relative, source=source):
                self.check_files({"app/codebase/risk.rs": codebase, relative: source},
                                 rejected=True, base=core_src)
        # Another forecast file referencing the imported symbol is also rejected.
        self.check_files({
            "app/codebase/risk.rs": codebase,
            "unit/backlog_forecast/assembly.rs": allowed,
            "unit/backlog_forecast/projection.rs":
                "use super::assembly::task_riskiness_model;\n",
        }, rejected=True, base=core_src)

    def test_codebase_parent_module_aliases_are_rejected(self):
        core = self.root / "crates/orbit-core/src"
        for module in ("unit/backlog_forecast", "app/review", "app/task"):
            for source in (
                "use crate::app as apps;\nuse apps::codebase::TaskRiskinessModel;\n",
                "use crate::{app as apps};\nuse apps::{codebase::TaskRiskinessModel};\n",
                "use crate::app as apps;\nuse apps as renamed;\nuse renamed::codebase::TaskRiskinessModel;\n",
            ):
                with self.subTest(module=module, source=source):
                    self.check_files({f"{module}/probe.rs": source},
                                     rejected=True, base=core)
        self.check_files({
            "unit/backlog_forecast/probe.rs":
                "use crate::app as apps;\nuse apps::port::Other;\n",
        }, rejected=False, base=core)

    def test_codebase_unaliased_parent_module_imports_are_rejected(self):
        core = self.root / "crates/orbit-core/src"
        for module in ("unit/backlog_forecast", "app/review", "app/task"):
            for source in (
                "use crate::app;\nuse app::codebase::TaskRiskinessModel;\n",
                "use crate::app::{self};\nuse app::codebase::TaskRiskinessModel;\n",
                "use crate::{app};\nuse app::{codebase::TaskRiskinessModel};\n",
                "use crate::app;\nfn probe(rt: &Runtime) { app::codebase::task_riskiness_model(rt); }\n",
                "use super::super::super::app;\nuse app::codebase::TaskRiskinessModel;\n",
                "use crate::app::{self as apps};\nuse apps::codebase::TaskRiskinessModel;\n",
            ):
                with self.subTest(module=module, source=source):
                    self.check_files({f"{module}/probe.rs": source},
                                     rejected=True, base=core)
        for source in (
            "use crate::app;\nuse app::port::Other;\n",
            "use crate::app::{self};\nuse app::port::Other;\n",
            "use crate::app::*;\nuse port::Other;\n",
        ):
            with self.subTest(source=source):
                self.check_files({"unit/backlog_forecast/probe.rs": source},
                                 rejected=False, base=core)

    def test_parent_import_visibility_respects_lexical_scopes(self):
        core = self.root / "crates/orbit-core/src"
        prelude = ("#![allow(dead_code, unused_imports)]\n"
                   "mod app { pub mod port { pub fn through_port() {} } "
                   "pub mod codebase { pub fn forbidden() {} } }\n")
        cases = (
            "mod allowed { fn f() { use crate::app; app::port::through_port(); } }\n"
            "mod other { mod app { pub mod codebase { pub fn local_only() {} } } "
            "fn f() { app::codebase::local_only(); } }\n",
            "fn f() { { use crate::app; app::port::through_port(); } "
            "{ mod app { pub mod codebase { pub fn local_only() {} } } "
            "app::codebase::local_only(); } }\n",
            "mod allowed { use crate::app as apps; fn f() { apps::port::through_port(); } }\n"
            "mod other { mod apps { pub mod codebase { pub fn local_only() {} } } "
            "fn f() { apps::codebase::local_only(); } }\n",
        )
        for source in cases:
            with self.subTest(source=source):
                fixture = self.root / "fixture.rs"
                fixture.write_text(prelude + source)
                compiled = self.compile_rustc_fixture([
                    "--edition", "2024", "--crate-type", "lib",
                    "--out-dir", str(self.root), str(fixture),
                ])
                self.assertEqual(compiled.returncode, 0, compiled.stderr)
                self.check_files({"app/review/probe.rs": source},
                                 rejected=False, base=core)
        self.check_rows([
            ("app/review/same.rs",
             "fn f() { use crate::app; app::codebase::forbidden(); }\n"),
            ("app/review/nested.rs",
             "use crate::app; fn f() { { app::codebase::forbidden(); } }\n"),
            ("app/review/chained.rs",
             "use crate::app as apps; fn f() { use apps as renamed; "
             "renamed::codebase::forbidden(); }\n"),
        ], rejected=True, base=core)

    def test_review_cannot_name_codebase(self):
        # Selective-review retirement removed this edge, but the guard still
        # accepted its reintroduction. Exercise each detector independently.
        for rows in (
            [("../app/review/admission.rs", "use crate::app::codebase::Probe;\n"),
             ("../app/review/gate/context.rs",
              "fn probe() { crate::app::codebase::probe(); }\n")],
            [("../app/review/admission.rs", "use crate::app::{codebase::Probe};\n"),
             ("../app/review/gate/context.rs",
              "use crate::app::{port::{Other}, codebase::{Probe}};\n")],
            [("../app/review/mod.rs", "use super::super::{app::codebase::Probe};\n"),
             ("../app/review/admission.rs", "use super::super::super::app::codebase::Probe;\n"),
             ("../app/review/gate/context.rs",
              "use super::{super::{super::{super::{app::codebase::Probe}}}};\n"),
             ("../app/review/gate/admit/context.rs",
              "use super::super::super::super::super::{app::codebase::Probe};\n")],
        ):
            with self.subTest(rows=rows):
                self.check_rows(rows, rejected=True)
        # The forecast's exact-import allowance never applies to review.
        self.check_rows([
            ("../app/review/admission.rs",
             "use crate::app::codebase::task_riskiness_model;\n"
             "fn probe(runtime: &OrbitRuntime) {\n"
             "    let risk_model = task_riskiness_model(runtime)?;\n}\n"),
        ], rejected=True)
        self.check_rows([
            ("../app/review/admission.rs",
             "fn probe(runtime: &OrbitRuntime) {\n"
             "    let risk_model = crate::app::codebase::task_riskiness_model(runtime)?;\n}\n"),
        ], rejected=True)
        self.check_rows([
            ("../app/review/gate/admit/reviewer.rs",
             "fn probe(runtime: &OrbitRuntime) {\n"
             "    crate::app::port::ReviewCandidateSize { rt: runtime }.review_candidate_size();\n}\n"),
        ], rejected=False)

    def test_distributed_reaches_experiment_only_through_its_port(self):
        # Admission reaches capture through the port. Readout can read the
        # claim receipt back.
        self.check_rows([
            ("../unit/distributed/serve/admission.rs",
             "fn admit(rt: &OrbitRuntime) { crate::app::experiment::capture(rt); }\n"),
            ("../unit/distributed/serve/admission.rs",
             "use crate::app::{experiment::Probe};\n"),
            ("../unit/distributed/worker.rs", "use super::super::super::app::experiment::Probe;\n"),
            ("../unit/distributed/worker.rs", "use super::super::super::{app::experiment::Probe};\n"),
            ("../unit/distributed/serve/admission.rs",
             "use super::super::super::super::app::{experiment::Probe};\n"),
        ], rejected=True)
        self.check_files({
            "unit/distributed/experiment_port.rs":
                "pub(crate) trait DistributedExperimentPort {\n"
                "    fn capture_pull_experiments(&self);\n}\n",
            "app/experiment/distributed_port.rs":
                "impl DistributedExperimentPort for DistributedPort<'_> {\n"
                "    fn capture_pull_experiments(&self) {\n"
                "        super::capture(self.0);\n    }\n}\n",
            "unit/distributed/serve/admission.rs":
                "fn admit(rt: &OrbitRuntime) {\n"
                "    crate::app::port::DistributedExperiment(rt).capture_pull_experiments();\n}\n",
            "app/experiment/readout/admission.rs":
                "use crate::unit::distributed::claim_receipt;\n",
        }, rejected=False, base=self.unit.parent)

    def test_automation_job_and_distributed_reach_auto_task_only_through_ports(self):
        # [ORB-23334] Automation read the catalog, accepted history, dedupe and
        # template/mint parameters straight from auto_task, whose scheduler
        # evaluates delivery and conditions through automation: a cycle. Job
        # and pull admission reach the job-step rules through their own ports.
        self.check_rows([
            row for module in ("../app/automation", "../app/run", "../unit/distributed") for row in (
                (f"{module}/task.rs",
                 "fn mint(runtime: &OrbitRuntime) {\n"
                 "    crate::app::auto_task::fresh_mint_params(runtime);\n}\n"),
                (f"{module}/probe.rs", "use crate::app::auto_task::Probe;\n"),
                (f"{module}/grouped.rs", "use crate::app::{auto_task::Probe};\n"),
                (f"{module}/multiline.rs", "use crate::app::{\n    task, auto_task::Probe,\n};\n"),
                (f"{module}/relative.rs", "use super::super::super::app::auto_task::Probe;\n"),
                (f"{module}/deep/relative.rs",
                 "use super::super::super::super::{app::auto_task::Probe};\n"),
            )
        ], rejected=True)
        # The port bound in app::port passes, and auto_task keeps its downward
        # edges into automation.
        self.check_files({
            "app/automation/auto_task_port.rs":
                "pub(crate) trait AutomationAutoTaskPort {\n"
                "    fn listed_auto_task_definitions(&self);\n}\n",
            "app/auto_task/automation_port.rs":
                "use crate::app::automation::AutomationAutoTaskPort;\n"
                "impl AutomationAutoTaskPort for AutomationPort<'_> {\n"
                "    fn listed_auto_task_definitions(&self) {\n"
                "        super::scheduler::auto_task_listing(self.0);\n    }\n}\n",
            "app/automation/inspect.rs":
                "use crate::app::automation::AutomationAutoTaskPort;\n"
                "fn inspect(runtime: &OrbitRuntime) {\n"
                "    crate::app::port::AutomationAutoTask(runtime).listed_auto_task_definitions();\n}\n",
            "app/run/pipeline/admission.rs":
                "fn freeze(rt: &OrbitRuntime) {\n"
                "    crate::app::port::JobAutoTask(rt).freeze_job_auto_task_run();\n}\n",
            "unit/distributed/serve/admission.rs":
                "fn hold(rt: &OrbitRuntime) {\n"
                "    crate::app::port::DistributedAutoTask(rt).step_bound_claim_hold();\n}\n",
            "app/auto_task/projection.rs":
                "fn project(runtime: &OrbitRuntime) {\n"
                "    crate::app::automation::evaluate_auto_task(runtime);\n}\n",
        }, rejected=False, base=self.unit.parent)

    def test_tag_instruction_reaches_experiment_only_through_its_port(self):
        # The experiment app can read tag-instruction helpers. Overlay
        # selection goes through the tag-instructions port.
        self.check_rejected_exact_rows(self.unit, [
            ("tag_instruction.rs", source, line) for source, line in (
                ("fn resolve(rt: &OrbitRuntime) { crate::app::experiment::overlay(rt); }\n", 1),
                ("use crate::app::experiment::Probe;\n", 1),
                ("use crate::app::{experiment::Probe};\n", 1),
                ("use crate::app::{\n    experiment::Probe,\n};\n", 1),
                ("use super::super::app::experiment::Probe;\n", 1),
                ("use super::super::app::{experiment::Probe};\n", 1),
                ("use super::super::{app::experiment::Probe};\n", 1),
            )
        ])
        self.check_files({
            "app/experiment/overlay.rs":
                "use crate::unit::tag_instruction::LazyRevision;\n"
                "pub(super) fn experiment_overlays_for_activity(rt: &OrbitRuntime) {}\n",
            "unit/tag_instruction.rs":
                "pub(crate) trait TagInstructionExperimentPort {\n"
                "    fn tag_instruction_experiment_overlays(&self);\n}\n"
                "impl OrbitRuntime {\n    fn resolve(&self) {\n"
                "        crate::app::port::TagInstructionExperiment(self)\n"
                "            .tag_instruction_experiment_overlays();\n    }\n}\n",
            "app/experiment/tag_instruction_port.rs":
                "impl TagInstructionExperimentPort for TagInstructionPort<'_> {\n"
                "    fn tag_instruction_experiment_overlays(&self) {\n"
                "        super::overlay::experiment_overlays_for_activity(self.0);\n    }\n}\n",
            "app/experiment/skills.rs":
                "use crate::unit::tag_instruction::LazyRevision;\n",
        }, rejected=False, base=self.unit.parent)

    def test_task_and_job_reach_experiment_only_through_their_ports(self):
        # Experiment reads tasks, their crew source and the claimed leaf.
        # Task and job can reach experiment through their ports.
        self.check_rows([
            row for module in ("../app/task", "../app/run") for row in (
                (f"{module}/claimed.rs",
                 "fn claim(rt: &OrbitRuntime) { crate::app::experiment::pool(rt); }\n"),
                (f"{module}/claimed.rs", "use crate::app::{experiment::Probe};\n"),
                (f"{module}/claimed.rs", "use super::super::super::app::experiment::Probe;\n"),
            )
        ], rejected=True)
        self.check_files({
            "unit/crew_pool/claim.rs":
                "use super::super::super::app::{experiment::Probe};\n",
        }, rejected=True, base=self.unit.parent)
        self.check_files({
            "app/task/port/experiment_port.rs":
                "pub(crate) trait TaskExperimentPort {\n"
                "    fn task_has_experiment_crew_pool(&self);\n}\n",
            "app/run/port/experiment_port.rs":
                "pub(crate) trait JobExperimentPort {\n"
                "    fn job_experiment_crew_pool(&self);\n}\n",
            "app/experiment/task_port.rs":
                "impl TaskExperimentPort for TaskPort<'_> {\n"
                "    fn task_has_experiment_crew_pool(&self) {\n"
                "        super::run_policy::experiment_crew_pool(self.0);\n    }\n}\n",
            "app/experiment/job_port.rs":
                "impl JobExperimentPort for JobPort<'_> {\n"
                "    fn job_experiment_crew_pool(&self) {\n"
                "        super::run_policy::experiment_crew_pool(self.0);\n    }\n}\n",
            "app/task/provider_limit/gate.rs":
                "use crate::app::task::TaskExperimentPort;\n"
                "fn gate(rt: &OrbitRuntime) {\n"
                "    crate::app::port::TaskExperiment(rt).task_has_experiment_crew_pool();\n"
                "}\n",
            "unit/crew_pool/admission.rs":
                "use crate::unit::crew_pool::CrewPoolExperimentPort;\n"
                "fn admit(rt: &OrbitRuntime) {\n"
                "    crate::app::port::JobExperiment(rt).job_experiment_crew_pool();\n"
                "}\n",
            "app/experiment/assignment.rs":
                "use crate::app::task::TaskRecords;\n",
        }, rejected=False, base=self.unit.parent)

    def test_crew_pool_cannot_import_job(self):
        self.check_files({
            "unit/crew_pool/admission.rs":
                "use crate::app::run::JobExperimentPort;\n",
        }, rejected=True, base=self.unit.parent)

    def test_run_cannot_reach_pipeline(self):
        # [ORB-24781] `app::run::record` sat on top of the pipeline for its audit
        # writer, worker-exit evidence and definition reads, closing a direct
        # two-module cycle; run is the lower module. The pipeline lives in
        # `app::run::pipeline`, reached through what `app/run/mod.rs` re-exports
        # from it, so the refused names are derived from that file.
        exports = {
            "../app/run/mod.rs":
                "use pipeline::private_probe;\n"
                "pub use pipeline::{Probe, submit_probe_run};\n"
                "pub(crate) use pipeline::wake_probe_runs;\n"
                "#[cfg(feature = \"test-support\")]\n"
                "pub use pipeline::probe_override::{\n"
                "    PROBE_PLACEHOLDER, install_process_wide as install_probe_worker,\n};\n"
                "pub(crate) use catalog::resolved_probe_spec;\n",
        }
        self.check_rows([
            ("../app/run/record/audit.rs", "use crate::app::run::pipeline::Probe;\n"),
            ("../app/run/record/audit.rs", "use crate::app::run::Probe;\n"),
            ("../app/run/record/audit.rs", "use crate::app::run::{resolved_probe_spec, Probe};\n"),
            ("../app/run/record/audit.rs", "use crate::app::{run::{wake_probe_runs}};\n"),
            ("../app/run/record/audit.rs", "use crate::app::run::install_probe_worker;\n"),
            ("../app/run/record/audit.rs", "use crate::app::run::PROBE_PLACEHOLDER;\n"),
            ("../app/run/record/audit.rs", "use crate::app::run::private_probe;\n"),
            ("../app/run/record/delivery/observe.rs",
             "use super::super::super::submit_probe_run;\n"),
            ("../app/run/record/reconcile.rs",
             "fn settle(rt: &OrbitRuntime) {\n"
             "        crate::app::run::submit_probe_run(rt);\n}\n"),
        ], rejected=True, shared=exports)
        self.check_files({
            **exports,
            "../app/run/record/audit_record.rs":
                "pub(crate) fn record_pipeline_audit(rt: &OrbitRuntime) {}\n",
            "../app/run/record/reconcile.rs":
                "fn settle(rt: &OrbitRuntime) {\n"
                "    super::audit_record::record_pipeline_audit(rt);\n"
                "    crate::app::run::resolved_probe_spec(rt);\n}\n",
            "../app/run/pipeline/worker.rs":
                "use crate::app::run::record_pipeline_audit;\n"
                "fn drive(rt: &OrbitRuntime) {\n"
                "    record_pipeline_audit(rt);\n}\n",
            "../app/run/record/tests/reconcile.rs":
                "use crate::app::run::submit_probe_run;\n",
            "../app/run/record/definition.rs":
                "/// Written by `crate::app::run::submit_probe_run`.\nfn pipeline_note() {}\n",
            "../app/run/exec/entry.rs":
                "fn enter(rt: &OrbitRuntime) { crate::app::run::submit_probe_run(rt); }\n",
        }, rejected=False)

    # Final recovery's DAG rows: one reverse or sibling import per source,
    # diagnosed at the line it names.
    FINAL_RECOVERY_REJECTED_ROWS = [
        (f"{unit}.rs", source, 1) for unit, sources in (
            ("requeue_count", ("use super::apply::Probe;\n",
                               "use super::{mechanical::Probe};\n")),
            ("publication", ("use super::planning::Probe;\n",
                             "use super::requeue_count::Probe;\n")),
            ("mechanical", ("use super::apply::recent_probe;\n",
                            "use super::planning::unresumable_probe;\n")),
            ("planning", ("use super::apply::recent_probe;\n",
                          "use crate::app::task::final_recovery::{apply::Probe};\n")),
        ) for source in sources
    ]
    FINAL_RECOVERY_VALID_FILES = {
        "requeue_count.rs": "use super::FINAL_RECOVERY_REQUEUED_EVENT;\n",
        "publication.rs": "use super::plan::Plan;\nuse super::request::Probe;\n",
        "mechanical.rs":
            "use super::publication::unresumable_probe;\n"
            "use super::requeue_count::recent_probe;\n",
        "planning.rs":
            "use super::mechanical::plan_probe;\n"
            "use super::publication::unresumable_probe;\n"
            "use super::requeue_count::recent_probe;\n",
        "apply.rs": "use super::planning::{plan, refusal};\n",
    }

    def test_final_recovery_siblings_form_a_dag(self):
        # `requeue_count` and `publication` are leaves, `mechanical` reads only
        # them, `planning` calls `mechanical`, and `apply` calls `planning`.
        recovery = self.root / "crates/orbit-core/src/app/task/final_recovery"
        self.check_rejected_exact_rows(recovery, self.FINAL_RECOVERY_REJECTED_ROWS)
        self.check_files(self.FINAL_RECOVERY_VALID_FILES, rejected=False, base=recovery)

    def test_final_recovery_siblings_form_a_dag_under_system_bash(self):
        # [ORB-32125] macOS /bin/bash is Bash 3.2, which has no associative
        # arrays and once exited 0 after an unbound variable in the DAG map. Run
        # the same rows under it: each forbidden edge still exits 1 with its
        # diagnostic, and the valid DAG exits 0 only after the guard's last check.
        if not os.path.exists(SYSTEM_BASH):
            if sys.platform == "darwin":
                self.fail(f"required system Bash {SYSTEM_BASH} is not installed")
            self.skipTest(f"{SYSTEM_BASH} is not installed")
        recovery = self.root / "crates/orbit-core/src/app/task/final_recovery"
        self.check_rejected_exact_rows(recovery, self.FINAL_RECOVERY_REJECTED_ROWS,
                                       shell=SYSTEM_BASH)
        with self.fixture_files(recovery, self.FINAL_RECOVERY_VALID_FILES):
            result = self.run_guard(shell=SYSTEM_BASH)
        self.assertEqual(result.stderr, "", result.stderr)
        self.assertEqual(result.returncode, 0, result.stdout)
        # The pass line prints only after the final check, so a run that stops
        # early fails here even when it exits 0.
        self.assertIn("dependency direction guard passed", result.stdout)
        # A missing required scan root still fails closed under Bash 3.2.
        task = self.root / "crates/orbit-core/src/app/task"
        parked = self.root / "parked-task"
        task.rename(parked)
        try:
            result = self.run_guard(shell=SYSTEM_BASH)
            self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("dependency scan path missing", result.stderr)
            self.assertNotIn("dependency direction guard passed", result.stdout)
        finally:
            parked.rename(task)

    def test_moved_job_pipelines_keep_the_job_rules(self):
        # The job pipelines, pipeline actions and catalog moved to `app::run`
        # as they were. The rules that held them under the job module
        # follow them: review, automation, auto_task, experiment, landing and
        # the higher units stay behind the job ports.
        moved = ("app/run/pipeline", "app/run/pipeline_action", "app/run/catalog", "app/run/record")
        self.check_rows([
            (f"{module}/probe.rs", f"use crate::{upper}::Probe;\n")
            for module in moved
            for upper in ("app::review", "app::automation", "app::auto_task",
                          "app::experiment", "unit::landing", "unit::distributed")
        ], rejected=True, base=self.unit.parent)
        self.check_files({
            "app/run/pipeline/admission.rs":
                "use crate::app::run::JobAutoTaskPort;\n"
                "use crate::unit::crew_pool;\n"
                "fn admit(rt: &OrbitRuntime) {\n"
                "    crate::app::port::JobExperiment(rt).job_experiment_crew_pool();\n}\n",
            "app/run/catalog/loading.rs":
                "use crate::app::run::PULL_DRAIN_JOB;\n",
        }, rejected=False, base=self.unit.parent)
        # Adapters, bootstrap and composition stay behind app-owned ports,
        # by an import and by a call to a function either defines.
        edges = {
            f"{layer}/probe_defs.rs":
                f"pub(crate) fn fresh_{layer}_function(rt: &OrbitRuntime) {{}}\n"
            for layer in ("adapter", "bootstrap", "composition")
        }
        for module in moved:
            self.check_rows([
                (f"{module}/probe.rs", f"use crate::{layer}::Probe;\n")
                for layer in ("adapter", "bootstrap", "composition")
            ], rejected=True, base=self.unit.parent)
            self.check_rows([
                (f"{module}/probe.rs",
                 "fn probe(rt: &OrbitRuntime) {\n"
                 f"    crate::{layer}::probe_defs::fresh_{layer}_function(rt);\n}}\n")
                for layer in ("adapter", "bootstrap", "composition")
            ], rejected=True, shared=edges, base=self.unit.parent)
        # The low runtime layer cannot name or call the moved run app.
        runtime = self.unit.parent
        self.check_rows([
            ("runtime/probe.rs", "use crate::app::run::submit_pipeline_run;\n"),
            ("runtime/probe.rs",
             "fn probe(rt: &OrbitRuntime) {\n"
             "    crate::app::run::submit_pipeline_run(rt);\n}\n"),
        ], rejected=True, base=runtime)
        self.check_rows([
            ("runtime/probe.rs",
             "fn probe(rt: &OrbitRuntime) {\n"
             "    crate::app::run::pipeline::fresh_run_function(rt);\n}\n"),
        ], rejected=True, base=runtime,
            shared={"app/run/pipeline/defs.rs":
                    "pub(crate) fn fresh_run_function(rt: &OrbitRuntime) {}\n"})
        # The lower modules do not name the run app that now holds them.
        self.check_rows([
            ("app/task/probe.rs", "use crate::app::run::Probe;\n"),
            ("unit/crew_pool/probe.rs", "use crate::app::run::Probe;\n"),
        ], rejected=True, base=self.unit.parent)

    def test_lower_modules_reach_landing_only_through_owned_port(self):
        # [ORB-22708] Task and job resolved claims through landing, and review
        # dispatched it directly; the missing guard admitted these cycles.
        method = {
            "../unit/landing/handoff.rs":
                "pub(crate) fn fresh_landing_method(rt: &OrbitRuntime) {}\n",
        }
        # One batch per detector across the four modules' landing chains,
        # as in the forecast shim rows above.
        modules = ("../app/task", "../app/run", "../app/review", "../unit/distributed")
        self.check_rows([
            (f"{module}/probe.rs",
             "impl OrbitRuntime {\n    fn probe(&self) {\n"
             "        crate::unit::landing::fresh_landing_method(self);\n    }\n}\n")
            for module in modules
        ], rejected=True, shared=method)
        self.check_rows([
            row for module in modules for row in (
                (f"{module}/probe.rs", "use crate::unit::landing::Probe;\n"),
                (f"{module}/deep/probe.rs",
                 "fn probe() { crate::unit::landing::step(); }\n"),
            )
        ], rejected=True)
        self.check_rows([
            (f"{module}/probe.rs",
             "use crate::unit::{\n    landing::Probe,\n};\n")
            for module in modules
        ], rejected=True)
        self.check_rows([
            row for module in modules for row in (
                # The task app's own mod.rs is its surface; a flow's mod.rs sits one deeper.
                ("../app/task/probe/mod.rs", "use super::super::super::unit::landing::Probe;\n")
                if module == "../app/task" else
                (f"{module}/mod.rs", "use super::super::unit::landing::Probe;\n"),
                (f"{module}/probe.rs", "use super::super::super::unit::landing::Probe;\n"),
                (f"{module}/probe.rs", "use super::super::super::unit::{landing::Probe};\n"),
                (f"{module}/deep/probe.rs", "use super::super::super::super::unit::{landing::Probe};\n"),
            )
        ], rejected=True)
        self.check_files({
            **method,
            "../app/task/handoff_claim.rs":
                "impl OrbitRuntime {\n    pub(crate) fn landing_claim(&self) {}\n}\n",
            "../app/run/pr_repair/admission.rs":
                "impl OrbitRuntime {\n    fn admit(&self) { self.landing_claim(); }\n}\n",
            "../app/review/landing_dispatch_port.rs":
                "pub(crate) trait ReviewLandingDispatchPort {\n"
                "    fn dispatch_recorded_landing_authority(&self);\n}\n",
            "../app/review/handoff/accept.rs":
                "impl OrbitRuntime {\n    fn accept(&self) {\n"
                "        ReviewLandingDispatch(self).dispatch_recorded_landing_authority();\n    }\n}\n",
            "../unit/landing/review_port.rs":
                "pub(crate) struct ReviewPort<'a>(pub(crate) &'a OrbitRuntime);\n",
            "../app/port.rs":
                "impl ReviewLandingDispatchPort for ReviewLandingDispatch<'_> {\n"
                "    fn dispatch_recorded_landing_authority(&self) {\n"
                "        landing::fresh_landing_method(self.0);\n    }\n}\n",
            "../unit/landing/context.rs":
                "fn land(rt: &OrbitRuntime) { rt.landing_claim(); }\n",
            "../unit/landing/dispatch.rs": "use crate::app::run::submit_pipeline_run;\n",
            "../unit/landing/identity.rs": "use crate::unit::distributed::claim_receipt;\n",
        }, rejected=False)

    def test_landing_store_reads_do_not_allow_runtime_calls(self):
        method = {
            "../unit/landing/attempt.rs":
                "pub fn landing_attempts(rt: &OrbitRuntime) {}\n",
        }
        self.check_files({
            **method,
            "../app/task/external_merge/candidate.rs":
                "fn probe() {\n    let attempt = tasks\n"
                "        .landing_attempts()\n        .unwrap();\n}\n",
            "../app/task/external_merge/rescued.rs":
                "fn probe() {\n    if tasks.landing_attempts()?.iter().any(|attempt| {\n"
                "        true\n    }) {}\n}\n",
            "../app/review/handoff/console.rs":
                "fn probe() {\n    self.stores().tasks().landing_attempts()?\n}\n",
        }, rejected=False)
        self.check_rejected_exact_rows(self.root / "crates/orbit-core/src", [
            (relative, "impl OrbitRuntime {\n    fn probe(&self) {\n"
                       "        crate::unit::landing::landing_attempts(self);\n    }\n}\n", 3)
            for relative in ("app/task/external_merge/candidate.rs",
                             "app/task/external_merge/rescued.rs",
                             "app/review/handoff/console.rs")
        ], shared={"unit/landing/attempt.rs": method["../unit/landing/attempt.rs"]})

    def test_automation_and_auto_task_cannot_reach_routines(self):
        modules = ("../app/automation", "../app/auto_task")
        self.check_rows([
            row for module in modules for row in (
                (f"{module}/probe.rs", "use crate::app::routine::Probe;\n"),
                (f"{module}/deep/probe.rs",
                 "fn probe(root: &Path) { crate::app::routine::clock_status(root); }\n"),
                (f"{module}/grouped.rs", "use crate::{app::{routine::Probe}};\n"),
                (f"{module}/mod.rs", "use super::super::app::routine::Probe;\n"),
                (f"{module}/relative.rs", "use super::super::super::{app::routine::Probe};\n"),
                (f"{module}/deep/grouped.rs",
                 "use super::super::super::super::{app::{routine::Probe}};\n"),
            )
        ], rejected=True)
        self.check_files({
            "../app/automation/condition/evaluate.rs":
                "fn cadence(root: &Path) { orbit_clock::load_clock_settings(root); }\n",
            "../app/automation/pilot_presence.rs":
                "use orbit_automation::routines::loader::declared_routine_names;\n",
            "../app/auto_task/listing.rs":
                "use super::ScheduleDisplayState;\n",
            "../app/routine/sweep.rs":
                "use crate::app::auto_task::run;\n"
                "use crate::app::automation::SourceCache;\n"
                "use crate::unit::backlog_forecast::record;\n",
        }, rejected=False)

    def app_order_files(self, rows, sources):
        """The order table of `rows` (name, tier, names) and app `sources`, as fixture files."""
        page = dependency_guard_fixture.EMPTY_APP_ORDER + "".join(
            f"| `{name}` | {tier} | {names} |\n" for name, tier, names in rows)
        files = {dependency_guard_fixture.APP_ORDER_PAGE: page}
        files.update({f"crates/orbit-core/src/app/{relative}": source
                      for relative, source in sources.items()})
        return files

    def app_order_result(self, rows, sources):
        """Run the guard with an order table of `rows` (name, tier, names) and app `sources`."""
        with self.fixture_files(self.root, self.app_order_files(rows, sources)):
            return self.run_guard()

    def wrong_direction_places(self, rows, sources):
        """The wrong-direction places `app_order.py check-order` refuses over the fixture."""
        with self.fixture_files(self.root, self.app_order_files(rows, sources)):
            return app_order.wrong_direction(app_order.read_order(self.root),
                                             app_order.scan(self.root))

    def test_app_names_only_the_apps_its_order_row_lists(self):
        # [ORB-31022] Every shape of naming another app counts: an absolute
        # path, a grouped tree, a `super::` chain and a `pub use`. Test code,
        # comments and literals do not.
        sources = {
            "notice/probe.rs": "use crate::app::resident::Mandate;\n",
            "notice/deep/probe.rs":
                "fn probe() { crate::app::resident::mandate(); }\n",
            "notice/grouped.rs": "use crate::{app::{task::Row, resident::Mandate}};\n",
            "notice/mod.rs": "pub use super::resident::Mandate;\n",
            "notice/relative.rs": "use super::super::{resident::Mandate};\n",
            "notice/quiet.rs":
                "// crate::app::resident::Mandate\n"
                'const NOTE: &str = "crate::app::resident::Mandate";\n'
                "#[cfg(test)]\nmod tests { use crate::app::resident::Mandate; }\n"
                "use crate::app::task::Row;\n",
        }
        result = self.app_order_result([("notice", "composing", "`task`")], sources)
        self.assertEqual(result.returncode, 1, result.stdout)
        app = self.root / "crates/orbit-core/src/app"
        for relative, line in (("notice/probe.rs", 1), ("notice/deep/probe.rs", 1),
                               ("notice/grouped.rs", 1), ("notice/mod.rs", 1),
                               ("notice/relative.rs", 1)):
            with self.subTest(path=relative):
                self.assertIn(f"orbit-core app notice names app::resident at "
                              f"{self.relative_core(app / relative)}:{line},", result.stdout)
        self.assertNotIn("notice/quiet.rs", result.stdout)

        result = self.app_order_result(
            [("notice", "composing", "`task`, `resident`")], sources)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("dependency direction guard passed", result.stdout)

        result = self.app_order_result(
            [("notice", "composing", "`task`, `resident`, `evolution`")], sources)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("orbit-core app notice no longer names app::evolution", result.stdout)

    def test_cfg_must_require_test_to_hide_an_app_import(self):
        rows = [
            ("notice", "composing", "—"),
            ("resident", "leaf", "—"),
        ]
        cases = (
            ("#[cfg(all(test, unix))]\n", True, 2),
            ("#[cfg(all(test,))]\n", True, 2),
            ("#[cfg(all(test, unix,))]\n", True, 2),
            ("#[cfg(any(test, unix,))]\n", False, 2),
            ("#[cfg(any(test, unix))]\n", False, 2),
            ("", False, 1),
        )
        for cfg, test_only, import_line in cases:
            with self.subTest(cfg=cfg or "ungated"):
                source = f"{cfg}use crate::app::resident::Probe;\n"
                page = dependency_guard_fixture.EMPTY_APP_ORDER + "".join(
                    f"| `{name}` | {tier} | {names} |\n"
                    for name, tier, names in rows)
                files = {
                    dependency_guard_fixture.APP_ORDER_PAGE: page,
                    "crates/orbit-core/src/app/notice/probe.rs": source,
                }
                with self.fixture_files(self.root, files):
                    places = app_order.scan(self.root)
                    wrong = app_order.wrong_direction(
                        app_order.read_order(self.root), places)
                    result = self.run_guard()
                    self.assertEqual(result.stderr, "", result.stderr)
                    if test_only:
                        self.assertEqual(result.returncode, 0, result.stdout)
                        self.assertEqual(places, [])
                        self.assertEqual(wrong, [])
                    else:
                        self.assertEqual(result.returncode, 1, result.stdout)
                        expected = (
                            "orbit-core app notice names app::resident at "
                            f"crates/orbit-core/src/app/notice/probe.rs:{import_line},")
                        self.assertIn(expected, result.stdout)
                        self.assertEqual(len(places), 1)
                        self.assertEqual(places[0].line, import_line)
                        self.assertEqual(len(wrong), 1)
    def test_app_glob_re_exports_are_rejected_in_either_spelling(self):
        # [ORB-31316] `pub use app::x::*;` and `pub use app::x::{*};` name the
        # same module. With notice's Names empty, each one is an edge it may
        # not name, and the diagnostic points at its file.
        rows = [("notice", "core", app_order.NO_NAMES),
                ("resident", "composing", app_order.NO_NAMES)]
        sources = {"notice/plain.rs": "pub use crate::app::resident::*;\n",
                   "notice/grouped.rs": "pub use crate::app::resident::{*};\n"}
        result = self.app_order_result(rows, sources)
        self.assertEqual(result.returncode, 1, result.stdout)
        app = self.root / "crates/orbit-core/src/app"
        for relative in sources:
            with self.subTest(path=relative):
                self.assertIn(f"orbit-core app notice names app::resident at "
                              f"{self.relative_core(app / relative)}:1,", result.stdout)

    def test_declared_app_glob_re_exports_are_accepted_in_either_spelling(self):
        # [ORB-31316] With the resident edge declared, the guard accepts both
        # spellings: resident sits below notice in the order.
        rows = [("resident", "core", app_order.NO_NAMES),
                ("notice", "core", "`resident`")]
        sources = {"notice/plain.rs": "pub use crate::app::resident::*;\n",
                   "notice/grouped.rs": "pub use crate::app::resident::{*};\n"}
        result = self.app_order_result(rows, sources)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("dependency direction guard passed", result.stdout)

    def test_app_glob_re_export_counts_one_wrong_direction_place_per_spelling(self):
        # [ORB-31316] While resident sits above notice, `app_order.py check-order`
        # counts a glob re-export as one wrong-direction place, grouped or not.
        rows = [("notice", "core", "`resident`"),
                ("resident", "composing", app_order.NO_NAMES)]
        for relative, source in (("notice/plain.rs", "pub use crate::app::resident::*;\n"),
                                 ("notice/grouped.rs", "pub use crate::app::resident::{*};\n")):
            with self.subTest(path=relative):
                places = self.wrong_direction_places(rows, {relative: source})
                self.assertEqual([(place.source, place.target, place.line) for place in places],
                                 [("notice", "resident", 1)])

    def test_app_order_fails_closed_without_its_table(self):
        with self.fixture_files(self.root, {dependency_guard_fixture.APP_ORDER_PAGE: "# orbit-core\n"}):
            result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("missing `## App order` section", result.stdout)

    def relative_core(self, path):
        return f"crates/orbit-core/src/{path.relative_to(self.root / 'crates/orbit-core/src').as_posix()}"

    def test_resident_reaches_routine_status_only_through_its_port(self):
        self.check_rows([
            ("../app/resident/probe.rs", "use crate::app::routine::Probe;\n"),
            ("../app/resident/deep/probe.rs",
             "fn probe(rt: &OrbitRuntime) { crate::app::routine::checkout_routine_statuses(rt); }\n"),
            ("../app/resident/mod.rs", "use super::super::app::routine::Probe;\n"),
            ("../app/resident/grouped.rs", "use crate::{app::{routine::Probe}};\n"),
            ("../app/resident/deep/grouped.rs",
             "use super::super::super::super::{app::routine::Probe};\n"),
        ], rejected=True)
        self.check_files({
            "../app/resident/read.rs":
                "use super::ResidentRoutineStatusPort;\n"
                "use crate::app::port::ResidentRoutineStatus;\n"
                "pub(crate) fn resident_cycle_routine_disabled(rt: &OrbitRuntime) {\n"
                "    ResidentRoutineStatus(rt).disabled_resident_cycle_routine_name();\n}\n",
            "../app/port.rs":
                "pub(crate) use super::routine::ResidentRoutineStatus;\n"
                "use crate::app::resident::ResidentRoutineStatusPort;\n"
                "impl ResidentRoutineStatusPort for ResidentRoutineStatus<'_> {}\n",
        }, rejected=False)

    def test_unit_and_app_cannot_name_a_module_above_their_row(self):
        # The declared order is one import rule: a unit or an app names no app
        # or unit on a later row. Every Rust path form counts, each `super::`
        # chain from the fixture's actual module depth.
        target = "auto_task::AutoTaskListingRow"
        core = "crates/orbit-core/src"
        sources = {
            f"{core}/unit/clock/settings.rs": f"use crate::app::{target};\n",
            f"{core}/unit/clock/grouped.rs": f"use crate::app::{{{target}}};\n",
            f"{core}/unit/clock/crate_grouped.rs": f"use crate::{{app::{{{target}}}}};\n",
            f"{core}/unit/clock/relative.rs": f"use super::super::super::app::{target};\n",
            f"{core}/unit/clock/settings/nested.rs":
                f"use super::{{super::{{super::{{super::{{\n    app::{target},\n}}}}}}}};\n",
            f"{core}/unit/clock/mod.rs": f"use super::super::app::{target};\n",
            f"{core}/unit/clock/call.rs":
                "fn cadence(rt: &OrbitRuntime) { crate::app::auto_task::listing(rt); }\n",
            f"{core}/unit/clock/peer.rs": "use crate::unit::backlog_forecast::Probe;\n",
            f"{core}/app/notice/probe.rs": f"use crate::app::{target};\n",
        }
        quiet = {
            f"{core}/unit/clock/quiet.rs":
                "// crate::app::auto_task::Probe\n"
                'const NOTE: &str = "crate::app::auto_task::Probe";\n'
                "use super::ScheduleDisplayState;\n",
        }

        def run(rows):
            page = dependency_guard_fixture.EMPTY_APP_ORDER + "".join(
                f"| `{name}` | {tier} | {names} |\n" for name, tier, names in rows)
            files = {dependency_guard_fixture.APP_ORDER_PAGE: page, **sources, **quiet}
            with self.fixture_files(self.root, files):
                return self.run_guard()

        result = run([("unit::clock", "unit", app_order.NO_NAMES),
                      ("notice", "core", "`auto_task`"),
                      ("auto_task", "composing", app_order.NO_NAMES),
                      ("unit::backlog_forecast", "unit", app_order.NO_NAMES)])
        self.assertEqual(result.stderr, "", result.stderr)
        self.assertEqual(result.returncode, 1, result.stdout)
        for path, source in sources.items():
            with self.subTest(path=path):
                owner = "app::notice" if "/app/notice/" in path else "unit::clock"
                named = ("unit::backlog_forecast" if path.endswith("peer.rs")
                         else "app::auto_task")
                # The wrapped tree names the app on its second line.
                line = 2 if path.endswith("nested.rs") else 1
                self.assertIn(f"orbit-core {owner} names {named} at {path}:{line}, "
                              "against the declared order", result.stdout)
        self.assertNotIn("quiet.rs", result.stdout)

        # The same sources pass once every module they name sits on an earlier row.
        result = run([("auto_task", "composing", app_order.NO_NAMES),
                      ("unit::backlog_forecast", "unit", app_order.NO_NAMES),
                      ("unit::clock", "unit", app_order.NO_NAMES),
                      ("notice", "core", "`auto_task`")])
        self.assertEqual(result.stderr, "", result.stderr)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("dependency direction guard passed", result.stdout)

    def test_agents_cannot_reach_experiment(self):
        core_src = self.root / "crates/orbit-core/src"
        self.check_rows([
            ("app/agent/facts/scan.rs", "use crate::app::experiment::Probe;\n"),
            ("app/agent/facts/scan.rs", "use crate::app::{experiment::Probe};\n"),
            ("app/agent/facts/scan.rs", "use super::super::super::experiment::Probe;\n"),
            ("app/agent/facts/scan.rs", "use super::super::super::{experiment::Probe};\n"),
            ("app/agent/mod.rs", "use super::experiment::Probe;\n"),
            ("app/agent/facts/scan.rs",
             "fn scan(rt: &OrbitRuntime) { crate::app::experiment::readout(rt); }\n"),
        ], rejected=True, base=core_src)
        self.check_files({
            "app/experiment/readout.rs": "use crate::app::agent::Probe;\n",
            "app/codebase/diff_stat.rs":
                "pub(crate) fn landed_task_lines_changed(rt: &OrbitRuntime) {}\n",
            "app/agent/facts/scan.rs":
                "fn scan(runtime: &OrbitRuntime) {\n"
                "    crate::app::codebase::landed_task_lines_changed(runtime);\n}\n",
        }, rejected=False, base=core_src)

    def test_lower_modules_cannot_reach_sweep_filing(self):
        modules = (
            "../app/task", "../app/run", "../app/review",
            "../unit/admission", "../unit/workspace_auto", "../unit/backlog_forecast",
        )
        self.check_rows([
            row for module in modules for row in (
                (f"{module}/probe.rs", "use crate::unit::sweep_filing::Probe;\n"),
                (f"{module}/deep/probe.rs",
                 "fn probe() { crate::unit::sweep_filing::step(); }\n"),
                (f"{module}/probe.rs", "use crate::unit::{\n    sweep_filing::Probe,\n};\n"),
                (f"{module}/probe.rs",
                 "use super::super::super::unit::sweep_filing::Probe;\n"),
            )
        ], rejected=True)

    def test_function_path_forms_into_upper_modules_rejected(self):
        # A function in an upper module is reached only by a path, and every
        # form of that path is refused: an inline call, a plain, aliased or
        # grouped import, a function value and a `super::` chain.
        forms = (
            "fn drive(rt: &OrbitRuntime) {{\n    crate::{0}::fresh_owner_function(rt);\n}}\n",
            "use crate::{0}::fresh_owner_function;\n",
            "use crate::{0} as owner;\n",
            "use crate::{{{0}::fresh_owner_function}};\n",
            "use crate::{{\n    OrbitRuntime,\n    {0}::fresh_owner_function,\n}};\n",
            "fn drive(rt: &OrbitRuntime) {{\n"
            "    let call = crate::{0}::fresh_owner_function;\n    call(rt);\n}}\n",
            "fn drive(rt: &OrbitRuntime) {{\n"
            "    super::super::super::{0}::fresh_owner_function(rt);\n}}\n",
        )
        for owner, module, caller in (
            ("tag_instruction.rs", "unit::tag_instruction", "../app/task/worker.rs"),
            ("../adapter/state.rs", "adapter::state", "task_quality/runtime.rs"),
        ):
            self.check_rows(
                [(caller, form.format(module)) for form in forms],
                rejected=True,
                shared={owner: "pub(crate) fn fresh_owner_function(rt: &OrbitRuntime) {}\n"})

    def test_bare_and_other_type_calls_to_upper_function_names_accepted(self):
        # A call names an upper module only through its path: a bare call or
        # another type's associated function of the same name is no edge.
        self.check_rows([
            (caller, f"fn drive(runtime: &OrbitRuntime) {{\n    {call};\n}}\n")
            for caller in ("../app/task/worker.rs", "task_quality/runtime.rs")
            for call in (
                "fresh_owner_function(runtime)",
                "<Other>::fresh_owner_function(runtime)",
                "Vec::<OrbitRuntime>::fresh_owner_function(runtime)",
            )
        ], rejected=False, shared={
            owner: "pub(crate) fn fresh_owner_function(rt: &OrbitRuntime) {}\n"
            for owner in ("tag_instruction.rs", "../adapter/state.rs")
        })

    def test_paths_into_bootstrap_and_composition_rejected(self):
        self.check_rows([
            (relative, f"use {tree};\n")
            for relative in ("workspace/sync.rs", "../adapter/tool_host/operation.rs")
            for module in ("bootstrap", "composition")
            for tree in (
                f"crate::{module}::Probe",
                f"crate::{{{module}::Probe}}",
                f"crate::{{runtime::{{Other}}, /* note */ {module}::Probe}}",
                f"super::super::super::{module}::Probe",
                f"super::super::super::{{{module}::Probe}}",
            )
        ], rejected=True)
        # [ORB-32630] `r#bootstrap` names the module `bootstrap`; a longer raw
        # name is a different module and stays legal.
        self.check_rows([
            ("workspace/sync.rs", "use crate::{r#bootstrap_probe::Probe};\n"),
            ("workspace/sync.rs", "use crate::r#compositions::Probe;\n"),
        ], rejected=False)
        self.check_rows([
            ("workspace/sync.rs", f"use crate::{tree};\n")
            for tree in ("r#bootstrap::Probe", "{r#composition::Probe}")
        ], rejected=True)

    def test_bootstrap_paths_into_composition_rejected(self):
        self.check_rows([
            ("../bootstrap/installed_binary.rs", f"use {tree};\n")
            for tree in (
                "crate::composition::open_store_read_only",
                "crate::{composition::open_store_read_only}",
                "super::super::composition::open_store_read_only",
                "super::super::{composition::open_store_read_only}",
                "crate::r#composition::open_store_read_only",
            )
        ] + [
            (
                "../bootstrap/installed_binary.rs",
                "fn probe() {\n    let _ = crate::composition::open_store_read_only;\n}\n",
            ),
        ], rejected=True)
        self.check_rows([
            ("../bootstrap/installed_binary.rs", "use crate::unit::store_opener::StoreOpener;\n"),
            ("../bootstrap/tests/fixture.rs", "use crate::composition::from_roots;\n"),
        ], rejected=False)

    def test_function_calls_into_bootstrap_and_composition_rejected(self):
        # One guard run per owner, with both callers present: check_rows
        # requires the guard to report each caller's own path.
        for owner, module in (("../composition/runtime.rs", "composition::runtime"),
                              ("../bootstrap/init.rs", "bootstrap::init")):
            with self.subTest(owner=owner):
                self.check_rows([
                    (caller, "impl Probe {\n    fn drive(&self, runtime: &OrbitRuntime) {\n"
                             f"        crate::{module}::fresh_joiner(runtime);\n    }}\n}}\n")
                    for caller in ("task_quality/runtime.rs",
                                   "../adapter/engine_host/dispatch.rs")
                ], rejected=True, shared={
                    owner: "pub(crate) fn fresh_joiner(rt: &OrbitRuntime) {}\n"})

    def test_layer_path_in_scan_root_linked_outside_src_is_reported(self):
        # [ORB-33867] A scan root that resolves outside any `src` directory has
        # no crate module path; the guard crashed with a TypeError instead of
        # reporting the adapter path in it. Running inside a `src` ancestor
        # ensures an ancestor `src` above the checkout cannot satisfy the check.
        def check_layout(root, guard, env):
            unit = root / "crates/orbit-core/src/unit"
            linked = root / "outside-unit"
            unit.rename(linked)
            unit.symlink_to(linked, target_is_directory=True)
            caller = linked / "task_quality/worker.rs"
            caller.parent.mkdir(parents=True, exist_ok=True)
            caller.write_text("fn drive(rt: &OrbitRuntime) {\n"
                              "    crate::adapter::owner::fresh_owner_probe(rt);\n"
                              "}\n")
            adapter = root / "crates/orbit-core/src/adapter"
            (adapter / "owner.rs").write_text(
                "pub(crate) fn fresh_owner_probe(rt: &OrbitRuntime) {}\n")
            result = self.run_guard(env=env, guard=guard)
            self.assertEqual(result.stderr, "", result.stderr)
            self.assertEqual(result.returncode, 1, result.stdout)
            self.assertIn(f"{unit / 'task_quality/worker.rs'}:2:", result.stdout)

        with self.subTest(layout="ordinary"):
            check_layout(self.root, self.guard, self.env)
        with self.subTest(layout="src-ancestor"):
            nested_root = self.root / "src/checkout"
            nested_guard, nested_env = dependency_guard_fixture.prepare_guard_workspace(
                nested_root,
            )
            check_layout(nested_root, nested_guard, dict(os.environ, **nested_env))

    def test_relative_import_in_scan_root_linked_outside_checkout_is_reported(self):
        # [ORB-33940] A scan root linked to a source tree outside the checkout
        # keeps its logical module path, so `super::super::adapter` resolves to
        # `crate::adapter` instead of passing unchecked.
        checkout = self.root / "checkout"
        guard, env_updates = dependency_guard_fixture.prepare_guard_workspace(checkout)
        app = checkout / "crates/orbit-core/src/unit"
        linked = self.root / "external-copy/src/unit"
        linked.parent.mkdir(parents=True)
        app.rename(linked)
        app.symlink_to(linked, target_is_directory=True)
        (linked / "worker.rs").write_text("use super::super::adapter::Owner;\n")
        result = self.run_guard(env=dict(os.environ, **env_updates), guard=guard)
        self.assertEqual(result.stderr, "", result.stderr)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"{app / 'worker.rs'}:1:", result.stdout)

    def test_joiner_ports_and_their_mentions_accepted(self):
        # Both callers present in one run: acceptance must hold for each
        # beside the other, which is at least as strong as one at a time.
        caller_source = ("// crate::bootstrap::init is only named here.\n"
                         'const NOTE: &str = "crate::composition::x";\n'
                         "fn drive(runtime: &OrbitRuntime) {\n"
                         "    runtime.ported_service();\n    runtime.private_joiner();\n"
                         "    runtime.narrow_joiner();\n}\n")
        self.check_files({
            "../composition/runtime.rs":
                "impl OrbitRuntime {\n    fn private_joiner(&self) {}\n"
                "    pub(in crate::bootstrap) fn narrow_joiner(&self) {}\n}\n"
                "impl AssistanceServicePort for OrbitRuntime {\n"
                "    fn ported_service(&self) {}\n}\n",
            "task_quality/runtime.rs": caller_source,
            "../adapter/engine_host/dispatch.rs": caller_source,
            "../adapter/tests/fixture.rs": "use crate::bootstrap::init::Probe;\n",
            "../app/task/tests/fixture.rs": "use crate::composition::Probe;\n",
        }, rejected=False)

    def test_task_port_and_task_owned_calls_accepted(self):
        self.check_files({
            "../app/task/mod.rs": "pub(crate) trait TaskAutomationPort {\n    fn schedule_probe(&self);\n}\n"
                           "pub(crate) trait TaskEvolutionPort {\n"
                           "    fn project_task_checkpoint_costs(&self);\n}\n",
            "../app/task/worker.rs":
                "impl OrbitRuntime {\n    pub(crate) fn drive_task(&self) {\n"
                "        self.schedule_probe();\n        self.task_local_probe();\n"
                "        crate::app::port::TaskEvolution(self).project_task_checkpoint_costs();\n"
                "    }\n}\n",
            "../app/task/state.rs": "impl OrbitRuntime {\n    pub(crate) fn task_local_probe(&self) {}\n}\n",
            "../app/automation/port.rs":
                "impl TaskAutomationPort for OrbitRuntime {\n    fn schedule_probe(&self) {}\n}\n",
            "../app/port.rs":
                "pub(crate) use super::evolution::TaskPort as TaskEvolution;\n",
            "../app/evolution/ledger.rs":
                "pub(crate) struct TaskPort<'a>(pub(crate) &'a OrbitRuntime);\n"
                "impl TaskEvolutionPort for TaskPort<'_> {\n"
                "    fn project_task_checkpoint_costs(&self) {}\n}\n",
        }, rejected=False)

    def test_grouped_relative_imports_rejected(self):
        for climb, module in (("super::", "unit::distributed"), ("super::", "unit::pull_drain")):
            self.check_rows([(relative, f"use {tree};\n") for relative, tree in (
                ("../app/run/worker.rs", f"{climb}super::super::{{{module}::Probe}}"),
                ("../app/run/worker.rs", f"{climb}super::super::{{\n    RunOwnerLiveness,\n    {module}::{{Probe}},\n}}"),
                ("../app/run/exec/mod.rs", f"{climb}super::super::{{{module}::Probe}}"),
                ("../app/run/pr_repair/adoption.rs", f"{climb}super::super::super::{{{module}::Probe}}"),
                ("../app/run/worker.rs", f"super::{{super::{{{climb}{module}::Probe}}}}"),
            )], rejected=True)

    def test_crate_grouped_app_imports_rejected(self):
        # A `crate::{…, app::<upper>::…}` tree and a nested
        # `crate::app::{ a::{…}, <upper>::… }` tree name the upper
        # module as surely as a direct path; each chain once admitted both.
        self.check_rows([
            ("../app/task/probe.rs", "use crate::{OrbitRuntime, app::run::JobStuff};\n"),
            ("../app/task/probe_nested.rs",
             "use crate::app::{\n    task::{Command},\n    run::Other,\n};\n"),
        ], rejected=True)
        self.check_rows([
            ("../app/review/probe.rs", "use crate::{OrbitRuntime, app::codebase::Probe};\n"),
        ], rejected=True)
        self.check_rows([
            ("../app/task/probe.rs", "use crate::{OrbitRuntime, app::task::contracts::Probe};\n"),
            ("../app/task/probe_comment.rs", "// use crate::{app::run::Probe};\n"),
        ], rejected=False)

    def test_crate_grouped_adapter_and_store_imports_rejected(self):
        self.check_rows([
            ("probe.rs", "use crate::{OrbitRuntime, adapter::Probe};\n"),
        ], rejected=True)
        self.check_rows([
            ("probe.rs", "use crate::{\n    OrbitRuntime,\n    adapter::{Probe},\n};\n"),
        ], rejected=True)
        store = self.root / "crates/orbit-store/src"
        for relative, source in (
            ("contract/probe.rs", "use crate::{Other, repository::Probe};\n"),
            ("driver/file/probe.rs", "use crate::{Other, driver::sqlite::Probe};\n"),
            ("driver/sqlite/probe.rs", "use crate::{Other, migrate::{Probe}};\n"),
        ):
            with self.subTest(relative=relative):
                self.check_rows([(relative, source)], rejected=True, base=store)

    def test_store_boundary_and_repository_reject_claim_root_exports(self):
        # The claim unit sits above the boundary and the repositories. Its
        # crate-root re-exports (`TaskCoordination`, `AdmissionCall`,
        # `admission_refusal`) are the same edge as the `crate::claim` path.
        store = self.root / "crates/orbit-store/src"
        for layer in ("boundary", "repository"):
            with self.subTest(layer=layer):
                self.check_rows([
                    (f"{layer}/direct.rs", "use crate::claim::TaskCoordination;\n"),
                    (f"{layer}/root.rs", "use crate::TaskCoordination;\n"),
                    (f"{layer}/root_group.rs", "use crate::{Other, AdmissionCall};\n"),
                    (f"{layer}/root_inline.rs", "fn probe() { crate::admission_refusal(); }\n"),
                    (f"{layer}/root_super.rs", "use super::super::TaskCoordination;\n"),
                    # [ORB-33167] A crate-root glob re-exports the claim items.
                    (f"{layer}/glob.rs", "pub use crate::*;\nfn probe(_: &TaskCoordination) {}\n"),
                    (f"{layer}/glob_group.rs", "use crate::{Other, *};\n"),
                    (f"{layer}/glob_super.rs", "pub use super::super::*;\n"),
                ], rejected=True, base=store)
                self.check_rows([
                    (f"{layer}/lower.rs", "use crate::contract::Probe;\n"),
                    (f"{layer}/root_lower.rs", "use crate::{Store, StoreTx};\n"),
                    (f"{layer}/comment.rs", "// use crate::TaskCoordination;\n"),
                    (f"{layer}/glob_lower.rs", "pub use crate::contract::*;\n"),
                    (f"{layer}/glob_self.rs", "mod tests { use super::*; }\n"),
                    (f"{layer}/glob_comment.rs", "// pub use crate::*;\n"),
                ], rejected=False, base=store)
        # The claim unit itself may name its own root exports and the boundary.
        self.check_rows([
            ("claim/own.rs", "use crate::TaskCoordination;\nuse crate::boundary::Probe;\n"),
        ], rejected=False, base=store)

    def test_task_store_and_boundary_root_exports_are_directional(self):
        # [ORB-33053] lib.rs re-exports the task store and the commit boundary
        # at the crate root. Each lower layer refuses the owning module and
        # that root spelling, grouped or not; legal downward edges stay open.
        store = self.root / "crates/orbit-store/src"
        self.check_rows([
            ("contract/task_path.rs", "use crate::task::TaskV2Store;\n"),
            ("contract/task_root.rs", "use crate::TaskV2Store;\n"),
            ("contract/task_grouped.rs", "use crate::{Other, TaskHistoryRepository};\n"),
            ("driver/file/task_path.rs", "use crate::task::TaskV2Store;\n"),
            ("driver/file/task_root.rs", "use crate::TaskV2Store;\n"),
            ("driver/file/boundary_root.rs", "use crate::TaskCommitBoundary;\n"),
            ("driver/sqlite/task_path.rs", "use crate::task::TaskV2Store;\n"),
            ("driver/sqlite/task_root.rs", "use crate::TaskV2Store;\n"),
            ("repository/task_path.rs", "use crate::task::TaskV2Store;\n"),
            ("repository/task_root.rs", "use crate::TaskV2Store;\n"),
            ("repository/boundary_path.rs", "use crate::boundary::TaskCommitBoundary;\n"),
            ("repository/boundary_root.rs", "use crate::TaskCommitBoundary;\n"),
            ("repository/boundary_grouped.rs", "use crate::{Other, AdmissionCall};\n"),
            ("repository/task_bundle/boundary_root.rs", "use crate::TaskCommitBoundary;\n"),
            ("repository/task_bundle/boundary_path.rs",
             "use crate::boundary::TaskCommitBoundary;\n"),
            ("boundary/task_path.rs", "use crate::task::TaskV2Store;\n"),
            ("boundary/task_root.rs", "use crate::TaskV2Store;\n"),
            ("claim/task_path.rs", "use crate::task::TaskV2Store;\n"),
            ("claim/task_root.rs", "use crate::TaskV2Store;\n"),
        ], rejected=True, base=store)
        self.check_rows([
            ("contract/own_task.rs", "use super::task::Probe;\n"),
            ("driver/file/contract.rs", "use crate::contract::Probe;\n"),
            ("repository/driver.rs", "use crate::driver::sqlite::Probe;\n"),
            ("repository/root_store.rs", "use crate::Store;\n"),
            ("repository/task_bundle/contract.rs", "use crate::contract::Probe;\n"),
            ("boundary/repository.rs", "use crate::repository::Probe;\n"),
            ("boundary/driver.rs", "use crate::driver::file::Probe;\n"),
            ("claim/boundary.rs", "use crate::boundary::TaskCommitBoundary;\n"),
        ], rejected=False, base=store)

    def test_retired_orbit_store_fs_path_is_rejected(self):
        retired = self.root / "crates/orbit-store/src/fs"
        retired.mkdir()
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(f"retired orbit-store ownership path still exists: {retired}", result.stdout)

    def test_super_relative_crate_paths_rejected(self):
        # `crate::adapter`, `crate::driver…`, `crate::repository` and
        # `crate::Store`/`StoreTx` are named-path guards. The same edge written
        # with `super::` from that file's module is the same import.
        self.check_rows([
            ("probe.rs", "use super::super::adapter::Probe;\n"),
            ("nested/probe.rs", "use super::super::super::adapter::Probe;\n"),
            ("grouped.rs", "use super::super::{adapter::Probe};\n"),
            ("inline.rs", "fn probe() { super::super::adapter::Probe; }\n"),
        ], rejected=True)
        self.check_rows([
            ("probe.rs", "use super::adapter::Probe;\n"),
            ("kept.rs", "use super::super::std::io::Probe;\n"),
        ], rejected=False)
        store = self.root / "crates/orbit-store/src"
        self.check_rows([
            ("contract/probe.rs", "use super::super::repository::Probe;\n"),
            ("contract/driver.rs", "use super::super::driver::Probe;\n"),
            ("driver/file/probe.rs", "use super::super::super::driver::sqlite::Probe;\n"),
            ("driver/file/store.rs", "use super::super::super::Store;\n"),
            ("driver/file/tx.rs", "use super::super::super::StoreTx;\n"),
            ("driver/sqlite/probe.rs", "use super::super::super::repository::Probe;\n"),
            ("driver/sqlite/file.rs", "use super::super::super::driver::file::Probe;\n"),
        ], rejected=True, base=store)
        self.check_rows([
            ("driver/file/probe.rs", "use super::super::super::contract::Probe;\n"),
        ], rejected=False, base=store)

    def test_lower_store_layers_cannot_import_claim_rules(self):
        # [ORB-33084] Contract, both drivers, the boundary and the repositories sit
        # below the claim rules, so a `crate::claim` import there is an upward edge,
        # direct, grouped or through `super::`. Claim may reach the boundary, the
        # legal downward direction.
        store = self.root / "crates/orbit-store/src"
        self.check_rows([
            ("contract/probe.rs", "use crate::claim::TaskCoordination;\n"),
            ("driver/file/probe.rs", "use crate::claim::TaskCoordination;\n"),
            ("driver/sqlite/probe.rs", "use crate::{Other, claim::TaskCoordination};\n"),
            ("boundary/probe.rs", "use crate::claim::TaskCoordination;\n"),
            ("repository/probe.rs", "use crate::claim::TaskCoordination;\n"),
            ("repository/task_bundle/probe.rs", "use crate::claim::TaskCoordination;\n"),
            ("repository/tests/probe.rs", "use crate::claim::TaskCoordination;\n"),
        ], rejected=True, base=store)
        self.check_rows([
            ("contract/super_probe.rs", "use super::super::claim::Probe;\n"),
            ("driver/file/super_probe.rs", "use super::super::super::claim::Probe;\n"),
            ("driver/sqlite/super_probe.rs", "use super::super::super::claim::Probe;\n"),
            ("repository/super_probe.rs", "use super::super::claim::Probe;\n"),
            ("repository/task_bundle/super_probe.rs", "use super::super::super::claim::Probe;\n"),
        ], rejected=True, base=store)
        self.check_rows([
            ("driver/file/probe.rs", "use crate::contract::Probe;\n"),
            ("driver/sqlite/probe.rs", "use crate::contract::Probe;\n"),
            ("repository/probe.rs", "use crate::driver::sqlite::Probe;\n"),
            ("repository/task_bundle/probe.rs", "use crate::contract::Probe;\n"),
            ("claim/probe.rs", "use crate::boundary::TaskCommitBoundary;\n"),
        ], rejected=False, base=store)
        self.check_rows([
            ("claim/probe.rs", "use crate::task::Probe;\n"),
        ], rejected=True, base=store)

    def test_store_facade_cannot_import_claim_rules_or_root_exports(self):
        # The Store facade is below claim, boundary and task: their snapshots
        # call Store::read, so imports in the reverse direction would close an
        # internal dependency cycle. Direct paths and crate-root re-exports
        # must both be rejected.
        store = self.root / "crates/orbit-store/src"
        self.check_rejected_exact_rows(store, [
            ("store.rs", "use crate::claim::TaskCoordination;\n", 1),
            ("store.rs", "fn check(_: &crate::TaskCoordination) {}\n", 1),
            ("store.rs", "use crate::{AdmissionCall, TaskCoordination};\n", 1),
            ("store.rs", "fn check() { crate::admission_refusal(); }\n", 1),
            ("store.rs", "use crate::boundary::TaskCommitBoundary;\n", 1),
            ("store.rs", "use crate::TaskCommitBoundary;\n", 1),
            ("store.rs", "use crate::task::TaskV2Store;\n", 1),
            ("store.rs", "use crate::TaskV2Store;\n", 1),
            ("store.rs", "use crate::migrate::Probe;\n", 1),
            ("store.rs", "use crate::{Other, migrate::Probe};\n", 1),
            ("store.rs", "fn check() { crate::migrate::Probe; }\n", 1),
        ])
        self.check_files({
            "store.rs": (
                "use crate::contract::AuditEventInsertParams;\n"
                "use crate::repository::audit::AuditEventRepository;\n"
                "// crate::claim, TaskCoordination and crate::migrate are not facade dependencies.\n"
            ),
        }, rejected=False, base=store)
        # The FileStore facade is in the same tier as Store and the
        # repositories it hands out, so those imports stay legal, but it must
        # not name boundary, claim, task or migrate owners, direct or through
        # crate-root re-exports.
        self.check_rejected_exact_rows(store, [
            ("file_store.rs", "use crate::boundary::TaskCommitBoundary;\n", 1),
            ("file_store.rs", "use crate::TaskCommitBoundary;\n", 1),
            ("file_store.rs", "use crate::claim::TaskCoordination;\n", 1),
            ("file_store.rs", "use crate::TaskCoordination;\n", 1),
            ("file_store.rs", "use crate::task::TaskV2Store;\n", 1),
            ("file_store.rs", "use crate::TaskV2Store;\n", 1),
            ("file_store.rs", "use crate::migrate::Probe;\n", 1),
            ("file_store.rs", "use crate::{Other, migrate::Probe};\n", 1),
        ])
        self.check_files({
            "file_store.rs": (
                "use crate::driver::file::Probe;\n"
                "use crate::repository::Probe;\n"
                "// crate::claim, TaskCoordination and crate::migrate are not facade dependencies.\n"
            ),
        }, rejected=False, base=store)

    def test_lower_store_layers_cannot_import_claim_root_exports(self):
        # [ORB-33166] The claim unit's crate-root re-exports (`TaskCoordination`,
        # `AdmissionCall`, `admission_refusal`) are the same edge as `crate::claim`
        # for the layers below the claim rules. Contract and both drivers reject
        # them direct, grouped, inline and through `super::`, beside the literal
        # path. Their legal imports and a commented line still pass.
        store = self.root / "crates/orbit-store/src"
        for layer, climb, legal in (
            ("contract", "super::super", "use orbit_types::Probe;\n"),
            ("driver/file", "super::super::super", "use crate::contract::Probe;\n"),
            ("driver/sqlite", "super::super::super", "use crate::contract::Probe;\n"),
        ):
            with self.subTest(layer=layer):
                self.check_rows([
                    (f"{layer}/root.rs", "use crate::TaskCoordination;\n"),
                    (f"{layer}/root_group.rs", "use crate::{Other, AdmissionCall};\n"),
                    (f"{layer}/root_inline.rs", "fn probe() { crate::admission_refusal(); }\n"),
                    (f"{layer}/root_super.rs", f"use {climb}::TaskCoordination;\n"),
                    (f"{layer}/literal.rs", "use crate::claim::TaskCoordination;\n"),
                ], rejected=True, base=store)
                self.check_rows([
                    (f"{layer}/legal.rs", legal),
                    (f"{layer}/comment.rs", "// use crate::TaskCoordination;\n"),
                ], rejected=False, base=store)

    def test_task_store_cannot_import_migrate(self):
        # [ORB-39287] The task store sits below migrations in the orbit-store
        # order, so `crate::migrate` is an upward edge from `task/`, direct,
        # grouped, inline or through `super::`. Test trees stay excluded and
        # legal downward edges (claim, boundary, Store) remain open.
        store = self.root / "crates/orbit-store/src"
        self.check_rows([
            ("task/direct.rs", "use crate::migrate::Probe;\n"),
            ("task/grouped.rs", "use crate::{Other, migrate::Probe};\n"),
            ("task/inline.rs", "fn check() { crate::migrate::Probe; }\n"),
            ("task/super_probe.rs", "use super::super::migrate::Probe;\n"),
            ("task/inner.rs", "mod inner {\n    use super::super::super::migrate::Probe;\n}\n"),
        ], rejected=True, base=store)
        self.check_rows([
            ("task/lower.rs", "use crate::claim::Probe;\n"),
            ("task/boundary.rs", "use crate::boundary::Probe;\n"),
            ("task/root_store.rs", "use crate::Store;\n"),
            ("task/comment.rs", "// use crate::migrate::Probe;\n"),
            ("task/tests/probe.rs", "use crate::migrate::Probe;\n"),
        ], rejected=False, base=store)

    def test_lower_store_layers_cannot_import_store_or_file_facades(self):
        # [ORB-39287] contract and both drivers sit below the store and
        # file_store facades, so neither the owning module nor its crate-root
        # exports (`Snapshot`, `Tx`, `FileStore`, `FileSnapshot`, `FileTx`,
        # `AutoTaskStore`) may be named there. Contract also refuses
        # `crate::Store`/`crate::StoreTx`; driver/sqlite defines those types,
        # so they stay legal there.
        store = self.root / "crates/orbit-store/src"
        facade_sources = [
            "use crate::store::Snapshot;\n",
            "use crate::Snapshot;\n",
            "use crate::Tx;\n",
            "use crate::file_store::FileStore;\n",
            "use crate::FileStore;\n",
            "use crate::FileSnapshot;\n",
            "use crate::FileTx;\n",
            "use crate::AutoTaskStore;\n",
        ]
        for layer in ("contract", "driver/file", "driver/sqlite"):
            with self.subTest(layer=layer):
                self.check_rows([
                    (f"{layer}/facade{index}.rs", source)
                    for index, source in enumerate(facade_sources)
                ], rejected=True, base=store)
        self.check_rows([
            ("contract/facade_grouped.rs", "use crate::{Other, Snapshot};\n"),
            ("contract/facade_inline.rs", "fn check() { crate::FileStore; }\n"),
            ("contract/store_root.rs", "use crate::Store;\n"),
            ("contract/store_tx.rs", "use crate::StoreTx;\n"),
            ("driver/file/facade_grouped.rs", "use crate::{Other, file_store::FileStore};\n"),
            ("driver/file/facade_inline.rs", "fn check() { crate::AutoTaskStore; }\n"),
            ("driver/sqlite/facade_grouped.rs", "use crate::{Other, store::Snapshot};\n"),
            ("driver/sqlite/facade_inline.rs", "fn check() { crate::FileSnapshot; }\n"),
        ], rejected=True, base=store)
        self.check_rows([
            ("contract/legal.rs", "use orbit_types::Probe;\n"),
            ("contract/comment.rs", "// use crate::store::Snapshot;\n"),
            ("driver/file/legal.rs", "use crate::contract::Probe;\n"),
            ("driver/file/comment.rs", "// use crate::FileStore;\n"),
            ("driver/sqlite/legal.rs", "use crate::contract::Probe;\n"),
            ("driver/sqlite/store_root.rs", "use crate::Store;\n"),
            ("driver/sqlite/store_tx.rs", "use crate::StoreTx;\n"),
            ("driver/sqlite/store_grouped.rs", "use crate::{Store, StoreTx};\n"),
            ("driver/sqlite/store_inline.rs", "fn check() { crate::Store; }\n"),
            ("driver/sqlite/comment.rs", "// use crate::file_store::FileStore;\n"),
        ], rejected=False, base=store)

    def test_inline_module_super_resolves_at_its_lexical_depth(self):
        # [ORB-26522] `mod nested` in a file directly under unit adds
        # one module. Two `super` segments there name unit::adapter,
        # which the public guard allows, in the module body and in a function
        # nested there. Three `super` segments name crate::adapter in both
        # of those places and stay rejected. A function body on its own adds
        # no module; that row lives with the file-depth cases above.
        self.check_rows([
            ("probe.rs", "mod nested {\n    use super::super::adapter::Probe;\n}\n"),
            ("body.rs", "mod nested {\n    fn probe() {\n"
             "        super::super::adapter::Probe;\n    }\n}\n"),
        ], rejected=False)
        self.check_rows([
            ("escape.rs", "mod nested {\n    use super::super::super::adapter::Probe;\n}\n"),
            ("escape_body.rs", "mod nested {\n    fn probe() {\n"
             "        super::super::super::adapter::Probe;\n    }\n}\n"),
        ], rejected=True)

    # Every caller of the shared `super::` scanner outside named-path mode, as
    # `(file, supers at file depth that reach the forbidden name, name)`.
    INLINE_DEPTH_CALLERS = (
        # orbit-core migrate, task, job, the grouped layer checks.
        ("migrate/probe.rs", 2, "adapter"),
        ("app/task/probe.rs", 3, "app::run"),
        ("unit/distributed/probe.rs", 3, "app::experiment"),
        ("app/agent/probe.rs", 2, "experiment"),
        ("app/task/probe.rs", 3, "app::agent"),
        ("app/review/probe.rs", 3, "app::codebase"),
        ("unit/backlog_forecast/probe.rs", 3, "app::codebase"),
        ("app/codebase/probe.rs", 3, "unit::backlog_forecast"),
        # orbit-core bootstrap, composition and runtime layering.
        ("unit/workspace/sync.rs", 3, "bootstrap"),
        ("adapter/tool_host/operation.rs", 3, "composition"),
        ("runtime/probe.rs", 2, "migrate"),
    )
    INLINE_DEPTH_CONFIG_CALLERS = (
        ("operation/probe.rs", 2, "layering"),
        ("crew/probe.rs", 2, "registry"),
        ("layering/probe.rs", 2, "store"),
        ("registry/probe.rs", 2, "resolved"),
        ("resolved/probe.rs", 2, "layering"),
    )
    INLINE_DEPTH_ENGINE_CALLERS = (
        ("context/probe.rs", 2, "activity_job"),
        ("executor/automation/probe.rs", 3, "activity_job"),
        ("activity_job/cli_runner/probe.rs", 2, "DECLARED_FAILURE_EVIDENCE_KEY"),
    )
    # Named-path callers already resolved inline depth; they stay in step.
    INLINE_DEPTH_CORE_CALLERS = (
        ("app/resident/probe.rs", 3, "app::routine"),
        ("app/review/probe.rs", 3, "unit::landing"),
        ("app/task/probe.rs", 3, "app::review"),
        ("app/run/worker.rs", 3, "app::review"),
        ("app/automation/probe.rs", 3, "app::auto_task"),
        ("app/automation/probe.rs", 3, "app::review"),
        ("unit/distributed/probe.rs", 3, "unit::pull_drain"),
        ("app/run/worker.rs", 3, "unit::distributed"),
    )
    INLINE_DEPTH_STORE_CALLERS = (
        ("contract/probe.rs", 2, "repository"),
        ("driver/file/probe.rs", 3, "driver::sqlite"),
        ("driver/sqlite/probe.rs", 3, "repository"),
    )

    @staticmethod
    def inline_chain(supers, name):
        return "mod inner {\n    use " + "super::" * supers + name + "::Probe;\n}\n"

    def inline_depth_bases(self):
        crates = self.root / "crates"
        return (
            (crates / "orbit-core/src", self.INLINE_DEPTH_CALLERS + self.INLINE_DEPTH_CORE_CALLERS),
            (crates / "orbit-config/src", self.INLINE_DEPTH_CONFIG_CALLERS),
            (crates / "orbit-engine/src", self.INLINE_DEPTH_ENGINE_CALLERS),
            (crates / "orbit-store/src", self.INLINE_DEPTH_STORE_CALLERS),
        )

    def test_inline_module_child_escape_rejected_for_every_scanner_caller(self):
        # An inline `mod inner` is one module deeper than its file, so the
        # chain that leaves the scanned module needs one more `super` there.
        # The ordinary and crate-root modes once resolved it from the file's
        # depth alone and missed the edge out of a task or job file.
        for base, callers in self.inline_depth_bases():
            self.check_rows([
                (relative, self.inline_chain(supers + 1, name))
                for relative, supers, name in callers
            ], rejected=True, base=base)
        self.check_rows([
            ("../app/task/probe.rs", "mod outer {\n    mod inner {\n"
             "        use super::super::super::super::super::app::run::Probe;\n    }\n}\n"),
            ("../app/task/body.rs", "mod inner {\n    fn probe() {\n"
             "        super::super::super::super::app::run::step();\n    }\n}\n"),
            # The plain path is caught by a text pattern first; the grouped
            # tree reaches the scanner.
            ("../app/task/grouped.rs",
             "mod inner {\n    use super::super::super::super::{app::automation::Probe};\n}\n"),
            ("../app/run/grouped.rs", "mod inner {\n    use super::{super::super::super::{unit::pull_drain::Probe}};\n}\n"),
        ], rejected=True)
        # Single-file callers are scanned by exact path; one run covers them.
        exact = {
            "crates/orbit-core/src/unit/tag_instruction.rs":
                self.inline_chain(3, "app::experiment"),
            "crates/orbit-engine/src/sandbox_spawn.rs": self.inline_chain(2, "activity_job"),
            "crates/orbit-config/src/alias.rs": self.inline_chain(2, "layering"),
            "crates/orbit-config/src/seeding.rs": self.inline_chain(2, "store"),
            "crates/orbit-config/src/resolved/compatibility.rs": self.inline_chain(3, "store"),
        }
        with self.fixture_files(self.root, exact):
            result = self.run_guard()
            self.assertEqual(result.stderr, "", result.stderr)
            self.assertEqual(result.returncode, 1, result.stdout)
            for relative in exact:
                with self.subTest(file=relative):
                    self.assertIn(f"{self.root / relative}:2:", result.stdout)

    def test_inline_module_sibling_path_accepted_for_every_scanner_caller(self):
        # The same chain that leaves the module at file depth stays inside it
        # from an inline child: `super::super::job` there is
        # `app::task::job`, a module of task. It was once reported as
        # the upper module.
        for base, callers in self.inline_depth_bases():
            self.check_rows([
                (relative, self.inline_chain(supers, name))
                for relative, supers, name in callers
            ], rejected=False, base=base)
        self.check_rows([
            ("../app/task/probe.rs", "mod outer {\n    mod inner {\n"
             "        use super::super::super::super::app::run::Probe;\n    }\n}\n"),
            ("../app/task/body.rs", "mod inner {\n    fn probe() {\n"
             "        super::super::super::app::run::step();\n    }\n}\n"),
            ("../app/run/grouped.rs", "mod inner {\n    use super::{super::super::{unit::pull_drain::Probe}};\n}\n"),
        ], rejected=False)
        self.check_files({
            "crates/orbit-core/src/unit/tag_instruction.rs":
                self.inline_chain(2, "app::experiment"),
            "crates/orbit-engine/src/sandbox_spawn.rs": self.inline_chain(1, "activity_job"),
            "crates/orbit-config/src/alias.rs": self.inline_chain(1, "layering"),
            "crates/orbit-config/src/seeding.rs": self.inline_chain(1, "store"),
            "crates/orbit-config/src/resolved/compatibility.rs": self.inline_chain(2, "store"),
        }, rejected=False, base=self.root)

    def test_inline_module_with_unicode_identifier_resolves_at_its_lexical_depth(self):
        # [ORB-26563] `mod détours` is a compiler-valid inline module. Two
        # `super` segments there name unit::adapter (allowed); three
        # name crate::adapter and stay rejected.
        self.check_rows([
            ("probe.rs", "mod détours {\n    use super::super::adapter::Probe;\n"
             "    fn probe() { let _ = Probe; }\n}\n"),
        ], rejected=False)
        self.check_rows([
            ("escape.rs", "mod détours {\n    use super::super::super::adapter::Probe;\n"
             "    fn probe() { let _ = Probe; }\n}\n"),
        ], rejected=True)

    def test_inline_module_inside_function_body_resolves_at_its_lexical_depth(self):
        # [ORB-26562] A `mod` item declared inside a function body adds a module
        # segment, as one in a module body does. In `mod outer { fn local() {
        # mod inner { … } } }` under unit/probe.rs, `super` climbs
        # inner -> outer -> probe -> unit, so three segments reach
        # unit (allowed) and four reach crate::adapter (rejected). A `fn`
        # in the same body adds no segment, so two `super` segments from it reach
        # unit and three reach crate::adapter.
        self.check_rows([
            ("probe.rs", "mod outer {\n    fn local() {\n        mod inner {\n"
             "            use super::super::super::adapter::Probe;\n"
             "            fn probe() { let _ = Probe; }\n        }\n    }\n}\n"),
            ("body_fn.rs", "mod outer {\n    fn local() {\n        fn inner() {\n"
             "            use super::super::adapter::Probe;\n        }\n    }\n}\n"),
        ], rejected=False)
        self.check_rows([
            ("escape.rs", "mod outer {\n    fn local() {\n        mod inner {\n"
             "            use super::super::super::super::adapter::Probe;\n        }\n    }\n}\n"),
            ("escape_body_fn.rs", "mod outer {\n    fn local() {\n        fn inner() {\n"
             "            use super::super::super::adapter::Probe;\n        }\n    }\n}\n"),
        ], rejected=True)

    def test_function_local_macro_forwarding_mod_does_not_mask_super(self):
        # [ORB-26580] A `mod name { … }` token tree passed to a function-local
        # macro (with `()`, `[]`, or `{}` delimiters) is macro input, not a
        # real inline module unless expanded as one. Inside `unit/probe.rs`,
        # `super::super::adapter` climbs to `crate::adapter` and must be
        # rejected, while `super::adapter` stays within `unit`.
        # Genuine function-local inline modules—even after `-> !` or inside
        # `({ … })`—still add one module segment.
        self.check_rows([
            ("probe.rs",
             "pub fn probe() {\n"
             "    macro_rules! forward {\n"
             "        (mod $name:ident { $item:item }) => { $item };\n"
             "    }\n"
             "    forward!(mod envelope {\n"
             "        use super::super::adapter::Probe;\n"
             "    });\n"
             "    let _ = Probe;\n"
             "}\n"),
            ("probe_braces.rs",
             "pub fn probe() {\n"
             "    macro_rules! forward {\n"
             "        (mod $name:ident { $item:item }) => { $item };\n"
             "    }\n"
             "    forward! {\n"
             "        mod envelope {\n"
             "            use super::super::adapter::Probe;\n"
             "        }\n"
             "    }\n"
             "    let _ = Probe;\n"
             "}\n"),
            ("probe_brackets.rs",
             "pub fn probe() {\n"
             "    macro_rules! forward {\n"
             "        (mod $name:ident { $item:item }) => { $item };\n"
             "    }\n"
             "    forward![mod envelope {\n"
             "        use super::super::adapter::Probe;\n"
             "    }];\n"
             "    let _ = Probe;\n"
             "}\n"),
            ("never_local_mod_escape.rs",
             "pub fn probe() -> ! {\n"
             "    mod inner {\n"
             "        pub fn check() {\n"
             "            let _ = super::super::super::adapter::Probe;\n"
             "        }\n"
             "    }\n"
             "    loop {}\n"
             "}\n"),
        ], rejected=True)
        self.check_rows([
            ("probe_allowed.rs",
             "pub fn probe() {\n"
             "    macro_rules! forward {\n"
             "        (mod $name:ident { $item:item }) => { $item };\n"
             "    }\n"
             "    forward!(mod envelope {\n"
             "        use super::adapter::Probe;\n"
             "    });\n"
             "    let _ = Probe;\n"
             "}\n"),
            ("never_local_mod.rs",
             "pub fn probe() -> ! {\n"
             "    mod inner {\n"
             "        pub fn check() {\n"
             "            let _ = super::super::adapter::Probe;\n"
             "        }\n"
             "    }\n"
             "    loop {}\n"
             "}\n"),
            ("paren_block_local_mod.rs",
             "pub fn probe() {\n"
             "    let _ = ({\n"
             "        mod inner {\n"
             "            pub fn check() {\n"
             "                let _ = super::super::adapter::Probe;\n"
             "            }\n"
             "        }\n"
             "        1\n"
             "    });\n"
             "}\n"),
        ], rejected=False)

    def test_item_preserving_macro_preserves_inline_module_super_depth(self):
        # [ORB-26589] A macro that emits an `$item:item` or token tree intact
        # keeps the inline module in the expanded AST, so `super::super` inside
        # `unit/probe.rs`'s `mod inner` resolves to `unit::adapter`
        # (allowed) while three `super` segments reach `crate::adapter` (rejected),
        # regardless of whether the macro uses `{}`, `()`, or `[]`. Non-item
        # macros (like `stringify!` or a discarding macro) and multi-arm or
        # rewrapping rules follow what their transcriber emits.
        self.check_rows([
            ("keep_braces_ok.rs",
             "pub fn probe() {\n"
             "    macro_rules! keep { ($item:item) => { $item }; }\n"
             "    keep! { mod inner {\n"
             "        pub fn check() { let _ = super::super::adapter::Probe; }\n"
             "    } }\n"
             "    inner::check();\n"
             "}\n"),
            ("keep_parens_ok.rs",
             "pub fn probe() {\n"
             "    macro_rules! keep { ($item:item) => { $item }; }\n"
             "    keep!(mod inner {\n"
             "        pub fn check() { let _ = super::super::adapter::Probe; }\n"
             "    });\n"
             "    inner::check();\n"
             "}\n"),
            ("keep_brackets_ok.rs",
             "pub fn probe() {\n"
             "    macro_rules! keep { ($item:item) => { $item }; }\n"
             "    keep![mod inner {\n"
             "        pub fn check() { let _ = super::super::adapter::Probe; }\n"
             "    }];\n"
             "    inner::check();\n"
             "}\n"),
            ("keep_tt_ok.rs",
             "macro_rules! keep_tt { ($($t:tt)*) => { $($t)* }; }\n"
             "keep_tt! {\n"
             "    mod inner {\n"
             "        pub fn check() { let _ = super::super::adapter::Probe; }\n"
             "    }\n"
             "}\n"),
            ("keep_many_ok.rs",
             "macro_rules! keep_many { ($($item:item)*) => { $($item)* }; }\n"
             "keep_many! {\n"
             "    const N: usize = { 1 };\n"
             "    mod inner {\n"
             "        pub fn check() { let _ = super::super::adapter::Probe; }\n"
             "    }\n"
             "}\n"),
            ("keep_gated_ok.rs",
             "macro_rules! gate { ($meta:meta, $item:item) => { #[cfg($meta)] $item }; }\n"
             "gate!(all(), mod inner {\n"
             "    pub fn check() { let _ = super::super::adapter::Probe; }\n"
             "});\n"),
            ("rewrap_ok.rs",
             "macro_rules! rewrap { (mod $name:ident { $item:item }) => { pub mod $name { $item } }; }\n"
             "rewrap!(mod inner {\n"
             "    pub fn check() { let _ = super::super::adapter::Probe; }\n"
             "});\n"),
            ("wrap_outer_ok.rs",
             "macro_rules! wrap_outer { ($item:item) => { mod outer { $item } }; }\n"
             "wrap_outer!(mod inner {\n"
             "    pub fn check() { let _ = super::super::super::adapter::Probe; }\n"
             "});\n"),
            ("either_item_arm_ok.rs",
             "macro_rules! either {\n"
             "    (mod $name:ident { $item:item }) => { $item };\n"
             "    ($item:item) => { $item };\n"
             "}\n"
             "either!(pub fn check() {\n"
             "    mod inner { pub fn inner_check() { let _ = super::super::adapter::Probe; } }\n"
             "});\n"),
            ("external_cfg_if_ok.rs",
             "external_macros::cfg_if! {\n"
             "    if #[cfg(all())] {\n"
             "        mod inner {\n"
             "            pub fn check() { let _ = super::super::adapter::Probe; }\n"
             "        }\n"
             "    }\n"
             "}\n"),
        ], rejected=False)
        self.check_rows([
            ("keep_braces_escape.rs",
             "pub fn probe() {\n"
             "    macro_rules! keep { ($item:item) => { $item }; }\n"
             "    keep! { mod inner {\n"
             "        pub fn check() { let _ = super::super::super::adapter::Probe; }\n"
             "    } }\n"
             "    inner::check();\n"
             "}\n"),
            ("keep_parens_escape.rs",
             "pub fn probe() {\n"
             "    macro_rules! keep { ($item:item) => { $item }; }\n"
             "    keep!(mod inner {\n"
             "        pub fn check() { let _ = super::super::super::adapter::Probe; }\n"
             "    });\n"
             "    inner::check();\n"
             "}\n"),
            ("keep_brackets_escape.rs",
             "pub fn probe() {\n"
             "    macro_rules! keep { ($item:item) => { $item }; }\n"
             "    keep![mod inner {\n"
             "        pub fn check() { let _ = super::super::super::adapter::Probe; }\n"
             "    }];\n"
             "    inner::check();\n"
             "}\n"),
            ("discard_mod_escape.rs",
             "pub fn probe() {\n"
             "    macro_rules! discard { ($($t:tt)*) => {}; }\n"
             "    discard!(mod fake { use super::super::adapter::Probe; });\n"
             "}\n"),
            ("stringify_wrapper_escape.rs",
             "pub fn probe() {\n"
             "    macro_rules! to_str { ($item:item) => { const S: &str = stringify!($item); }; }\n"
             "    to_str!(mod fake { use super::super::adapter::Probe; });\n"
             "}\n"),
            ("stringify_builtin_escape.rs",
             "pub fn probe() {\n"
             "    let _ = stringify!(mod fake { use super::super::adapter::Probe; });\n"
             "}\n"),
            ("either_strip_arm_escape.rs",
             "macro_rules! either {\n"
             "    (mod $name:ident { $item:item }) => { $item };\n"
             "    ($item:item) => { $item };\n"
             "}\n"
             "either!(mod envelope { use super::super::adapter::Probe; });\n"),
            ("rewrap_escape.rs",
             "macro_rules! rewrap { (mod $name:ident { $item:item }) => { pub mod $name { $item } }; }\n"
             "rewrap!(mod inner {\n"
             "    pub fn check() { let _ = super::super::super::adapter::Probe; }\n"
             "});\n"),
            ("forwarded_strip_escape.rs",
             "pub fn probe() {\n"
             "    macro_rules! forward { (mod $name:ident { $item:item }) => { $item }; }\n"
             "    macro_rules! outer { ($($t:tt)*) => { forward!($($t)*); }; }\n"
             "    outer!(mod envelope { use super::super::adapter::Probe; });\n"
             "}\n"),
        ], rejected=True)

    def test_metavariable_named_macro_wrapper_counts_inline_module_depth(self):
        # A module emitted as `mod $name` contributes a lexical module level,
        # just like a literal-name wrapper. Three `super` segments from the
        # inner module reach unit::adapter; four escape to crate::adapter.
        self.check_rows([
            ("named_wrap_ok.rs",
             "macro_rules! named { ($n:ident, $i:item) => { mod $n { $i } }; }\n"
             "named!(outer, mod inner {\n"
             "    pub fn check() { let _ = super::super::super::adapter::Probe; }\n"
             "});\n"),
        ], rejected=False)
        self.check_rows([
            ("named_wrap_escape.rs",
             "macro_rules! named { ($n:ident, $i:item) => { mod $n { $i } }; }\n"
             "named!(outer, mod inner {\n"
             "    pub fn check() { let _ = super::super::super::super::adapter::Probe; }\n"
             "});\n"),
        ], rejected=True)

    def test_macro_reemitting_under_different_module_wrappers_keeps_depth(self):
        # [ORB-26602] Re-emitting an item under two differing wrappers of equal
        # depth (such as `mod $n { $i } mod other { $i }`) still places `$i`
        # one module deeper, so `super::super::adapter` stays within
        # `unit` while `super::super::super::adapter` escapes to `crate`.
        self.check_rows([
            ("dual_wrap_ok.rs",
             "macro_rules! dual { (mod $n:ident { $i:item }) => { mod $n { $i } mod other { $i } }; }\n"
             "dual!(mod inner {\n"
             "    pub fn check() { let _ = super::super::adapter::Probe; }\n"
             "});\n"),
            ("mix_wrap_ok.rs",
             "macro_rules! mix { ($n:ident, $i:item) => { mod $n { $i } mod other { $i } }; }\n"
             "mix!(outer, pub fn check() { let _ = super::super::adapter::Probe; });\n"),
        ], rejected=False)
        self.check_rows([
            ("dual_wrap_escape.rs",
             "macro_rules! dual { (mod $n:ident { $i:item }) => { mod $n { $i } mod other { $i } }; }\n"
             "dual!(mod inner {\n"
             "    pub fn check() { let _ = super::super::super::adapter::Probe; }\n"
             "});\n"),
            ("mix_wrap_escape.rs",
             "macro_rules! mix { ($n:ident, $i:item) => { mod $n { $i } mod other { $i } }; }\n"
             "mix!(outer, pub fn check() { let _ = super::super::super::adapter::Probe; });\n"),
        ], rejected=True)

    def test_large_token_tree_invocation_keeps_inline_module_depth(self):
        # [ORB-26595] A `$($t:tt)*` pass-through over about 2000 tokens nested
        # the arm matcher past Python's recursion limit and crashed the guard
        # with a RecursionError. Such an invocation now falls back to the
        # summary of its arms, which keeps the inline module's depth for an
        # item-preserving macro: `super::super` stays in `unit` (allowed)
        # and three `super` segments reach `crate::adapter` (rejected).
        def large_invocation(supers):
            items = [f"    pub const C{index}: usize = {index};\n" for index in range(260)]
            return ("macro_rules! keep_tt { ($($t:tt)*) => { $($t)* }; }\n"
                    "keep_tt! {\n"
                    + "".join(items)
                    + "    mod inner {\n"
                    f"        pub fn check() {{ let _ = {supers}::adapter::Probe; }}\n"
                    "    }\n"
                    "}\n")
        self.check_rows([
            ("keep_tt_large_ok.rs", large_invocation("super::super")),
        ], rejected=False)
        self.check_rows([
            ("keep_tt_large_escape.rs", large_invocation("super::super::super")),
        ], rejected=True)

    def test_tools_builtin_grouped_imports_rejected_in_either_spelling(self):
        # [ORB-26107] `r#builtin` names the same module as `builtin`. The
        # tokenizer once split the raw identifier into `r` and `#`, so a grouped
        # alias of it passed while a consumer used the alias.
        tools = self.root / "crates/orbit-tools/src"
        self.check_rows([
            ("quota_probe.rs", source + "\n") for source in (
                "use crate::{builtin as adapters};",
                "use crate::{r#builtin as adapters};",
                "use crate::{OrbitTool, r#builtin as adapters};",
                "use crate::{\n    OrbitTool,\n    r#builtin::{Probe},\n};",
            )
        ], rejected=True, base=tools)
        self.check_rows([
            ("quota_probe.rs",
             "use crate::{r#builtins as adapters, r#builtin_probe::Probe};\n"),
        ], rejected=False, base=tools)

    def test_tools_mcp_and_plugin_registry_paths_rejected(self):
        tools = self.root / "crates/orbit-tools/src"
        self.check_rows([
            (f"{module}/nested/probe.rs", source + "\n")
            for module in ("mcp", "plugin")
            for source in (
                "use crate::ToolRegistry;",
                "use crate::registry as catalog;",
                "use super::super::{r#ToolRegistry as Registry};",
                "use crate::*; fn probe(_: &ToolRegistry) {}",
                "fn probe() { super::super::registry::builtin_mcp_rules(\"example\"); }",
            )
        ], rejected=True, base=tools)
        self.check_rows([
            ("mcp/probe.rs",
             '// use crate::registry;\nconst NOTE: &str = "crate::ToolRegistry";\n'),
            ("plugin/tests/probe.rs", "use crate::ToolRegistry;\n"),
        ], rejected=False, base=tools)

    def test_tools_github_auth_and_budget_leaf_cannot_name_github_quota(self):
        # [ORB-38723] gh_budget is the leaf below github_auth and github_quota.
        tools = self.root / "crates/orbit-tools/src"
        self.check_rows([
            (f"github_auth/{name}.rs", source + "\n")
            for name in ("app", "nested/probe")
            for source in (
                "fn probe() { crate::github_quota::store::budget_spent(d); }",
                "use crate::github_quota::gh_request_deadline;",
                "use crate::{github_quota::store::monotonic_now};",
                "fn probe() { super::super::github_quota::store::budget_spent(d); }",
            )
        ], rejected=True, shared={"gh_budget.rs": "use std::time::Instant;\n"}, base=tools)
        # The leaf is an exact path, so its rows share one file.
        self.check_rejected_exact_rows(tools, [
            ("gh_budget.rs", source + "\n", 1) for source in (
                "use crate::github_quota::store::budget_spent;",
                "use crate::github_auth::bind_gh_environment;",
                "use crate::{github_quota::store};",
            )
        ])
        self.check_rows([
            ("github_auth/app.rs",
             "fn probe() { crate::gh_budget::budget_spent(d); }\n"),
            ("github_auth/mod.rs",
             "// crate::github_quota::store::budget_spent\n"
             'const NOTE: &str = "crate::github_quota::store";\n'),
            ("github_auth/tests/mod.rs", "use crate::github_quota::with_fixed_clock;\n"),
        ], rejected=False, shared={"gh_budget.rs": "use std::time::Instant;\n"}, base=tools)
        self.check_files({
            "gh_budget.rs":
                "use orbit_exec::ExecRequest;\n"
                "// use crate::github_quota::store;\n"
                'const NOTE: &str = "crate::github_auth";\n',
        }, rejected=False, base=tools)

    def test_tools_context_cannot_name_plugin(self):
        # [ORB-39282] context sits below plugin: the plugin types ToolContext
        # carries live in context.rs, so naming plugin from it re-forms the
        # context/tool/program_policy/plugin cycle.
        tools = self.root / "crates/orbit-tools/src"
        self.check_rejected_exact_rows(tools, [
            ("context.rs", source + "\n", 1) for source in (
                "pub struct Probe { pub caller: Option<crate::plugin::BrokeredCaller> }",
                "use super::plugin::BrokerCall;",
                "use crate::{host, plugin::PluginProgramGrants};",
            )
        ])
        self.check_files({
            "context.rs":
                "pub struct Probe { pub caller: Option<BrokeredCaller> }\n"
                "// crate::plugin::BrokeredCaller\n"
                'const NOTE: &str = "crate::plugin";\n',
        }, rejected=False, base=tools)

    def test_tools_plugin_mcp_result_cannot_name_mcp_backend(self):
        # [ORB-32023] mcp_result sits below mcp: mcp names mcp_result for the
        # result mapping, so mcp_result must not reach back into the backend,
        # directly or through the `pub use mcp::McpBackend` re-export in
        # plugin/mod.rs (STD-02 R39). A bare McpBackend token is the same edge.
        plugin = self.root / "crates/orbit-tools/src/plugin"
        self.check_rejected_exact_rows(plugin, [
            ("mcp_result.rs", source + "\n", 1) for source in (
                "use super::mcp::McpBackend;",
                "use super::{mcp::McpBackend};",
                "use super::McpBackend;",
                "use super::{McpBackend};",
                "use crate::plugin::McpBackend;",
                "fn probe() { super::mcp::read(); }",
                "fn probe() { super::McpBackend; }",
            )
        ])
        self.check_files({
            "mcp_result.rs":
                "use super::envelope::plugin_error;\n"
                "use orbit_common::OrbitError;\n"
                "// use super::McpBackend;\n"
                'const NOTE: &str = "super::mcp::McpBackend";\n',
        }, rejected=False, base=plugin)

    def test_existing_direct_imports_rejected(self):
        # One batch per detector, as in the forecast shim rows above.
        self.check_rows([
            ("../app/run/worker.rs", f"use crate::{module}::Probe;\n")
            for module in ("unit::distributed", "unit::pull_drain")
        ], rejected=True)
        self.check_rows([
            ("../app/run/worker.rs", f"use super::super::{module}::Probe;\n")
            for module in ("super::unit::distributed", "super::unit::pull_drain")
        ], rejected=True)

    def test_commented_grouped_imports_rejected(self):
        for owner, modules in (
            ("../app/run", ("super::unit::distributed", "super::unit::pull_drain", "super::app::review")),
            ("../app/task", ("super::app::run", "super::app::review", "super::unit::distributed")),
        ):
            self.check_rows([
                (f"{owner}/worker.rs", f"use {tree};\n")
                for module in modules
                for comment in ("// note\n", "/* keep */", "/* outer /* nested */ keep */")
                for tree in (
                    f"super::super::{{{comment} {module}::Probe}}",
                    f"super::super::{{RunOwnerLiveness, {comment} {module}::Probe}}",
                    f"super::{comment} super::{{{module}::Probe}}",
                    f"super::super::{comment} {{{module}::Probe}}",
                    f"super::{{super::{{{comment} {module}::Probe}}}}",
                )
            ], rejected=True)

    def test_quoted_grouped_paths_accepted(self):
        rows = []
        for owner, module in (("../app/run", "super::unit::distributed"), ("../app/task", "super::app::review")):
            tree = f"super::super::{{{module}::Probe}}"
            rows += [(f"{owner}/worker.rs", source + "\n") for source in (
                f"// use {tree};",
                f"/* use {tree}; */",
                f'const NOTE: &str = "use {tree};";',
                f'const NOTE: &str = "\\\" use {tree};";',
                f'const NOTE: &str = r"use {tree};";',
                f'const NOTE: &str = r##"\" # use {tree};"##;',
                f'const NOTE: &[u8] = br#"use {tree};"#;',
            )]
        self.check_rows(rows, rejected=False)

    def test_within_job_imports_accepted(self):
        # Accepted rows share one run: any false hit on any row fails it.
        self.check_rows([
            (relative, f"use {tree};\n") for relative, tree in (
                ("../app/run/pr_repair/adoption.rs", "super::super::{RunOwnerLiveness, run_owner_liveness}"),
                ("../app/run/worker.rs", "super::{distributed::Probe, super::unit::pull_drain::Other}"),
                ("../app/run/pr_repair/adoption.rs", "super::super::{distributed::Probe}"),
            )
        ], rejected=False)

    def test_test_fixtures_accepted(self):
        self.check_files({
            relative: "use crate::unit::distributed::Probe;\n"
                      "use crate::unit::pull_drain::Other;\n"
                      "fn probe() { let _: Option<Probe> = None; }\n"
            for relative in ("../app/run/tests/worker.rs", "../app/run/tests.rs")
        }, rejected=False)

    def test_common_error_cannot_name_fs(self):
        src = self.root / "crates/orbit-common/src"
        self.check_rows([(relative, source + "\n") for relative, source in (
            ("error/probe.rs", "use crate::fs::io::FileLockTimeout;"),
            ("error/probe.rs", "pub use crate::fs::file_lock::FileLockHolderInfo;"),
            ("error/probe.rs", "use crate::{env::Env, fs::{io::is_readonly_or_access_error}};"),
            ("error/probe.rs", "use crate::fs as filesystem;"),
            ("error/kind/probe.rs", "use super::super::super::fs::io::FileLockTimeout;"),
            ("error/probe.rs", "fn probe() { crate::fs::io::is_readonly_or_access_error; }"),
        )], rejected=True, base=src)
        self.check_rows([(relative, source + "\n") for relative, source in (
            ("error/probe.rs", "use crate::error::FileLockTimeout;"),
            ("error/probe.rs", "use std::fs;"),
            ("error/probe.rs", "// use crate::fs::io::FileLockTimeout;"),
        )], rejected=False, base=src)

    def test_common_security_cannot_name_test_env(self):
        src = self.root / "crates/orbit-common/src"
        self.check_rows([(relative, source + "\n") for relative, source in (
            ("security/probe.rs", "fn probe() { crate::test_env::scoped_env_active(); }"),
            ("security/probe.rs", "pub(crate) use crate::test_env::scoped_env_active;"),
            ("security/probe.rs", "use crate::{env::Env, test_env::{scoped}};"),
            ("security/redaction/probe.rs", "use super::super::super::test_env::scoped;"),
        )], rejected=True, base=src)
        self.check_rows([(relative, source + "\n") for relative, source in (
            ("security/probe.rs", "fn probe() { crate::env::scoped_env_active(); }"),
            ("security/probe.rs", "// crate::test_env was the old owner."),
        )], rejected=False, base=src)

    def test_common_root_cannot_reexport_fs_or_test_env(self):
        src = self.root / "crates/orbit-common/src"
        for source in (
            "pub use fs::io::FileLockTimeout;\n",
            "pub(crate) use crate::test_env::scoped;\n",
            "pub use {\n    env::Env,\n    fs::io::FileLockTimeout,\n};\n",
            "pub use crate::fs as filesystem;\n",
            "pub use self::test_env::*;\n",
            "pub use std::fs as std_fs;\npub use fs::io::FileLockTimeout;\n",
        ):
            with self.subTest(source=source):
                self.check_files({"lib.rs": source}, rejected=True, base=src)
        # A local `fs` module beside a standard-library alias or group is legal:
        # the external path names std, not the crate-root `fs` module.
        self.check_files(
            {"lib.rs": "pub mod fs;\npub mod test_env;\npub use env::Env;\n"},
            rejected=False, base=src)
        self.check_files(
            {"lib.rs": "pub mod fs;\npub mod test_env;\n"
                       "use std::fs as std_fs;\n"
                       "pub(crate) use ::std::{fs as std_fs_group, io};\n"},
            rejected=False, base=src)

    def test_config_registry_cannot_name_resolved(self):
        snapshot = "registry/settings/snapshot.rs"
        self.check_rows([(snapshot, source + "\n") for source in (
            "use crate::resolved::default_crews;",
            "use crate::{resolved::default_crews, raw::Probe};",
            "use super::super::super::resolved::Probe;",
            "use crate::ResolvedConfig;",
            "fn probe() { crate::resolved::default_crews(); }",
            # [ORB-22452] Every crate-root re-export of resolved config from
            # lib.rs counts as the same edge, in use and inline form.
            "use crate::{CompatibilityConfigKey, CompatibilityConfigKeyDisposition, "
            "RETIRED_SYSTEM_CREW, RETIRED_SYSTEM_CREW_WARNING, "
            "compatibility_config_keys_at, compatibility_config_keys_present, "
            "disabled_crew_message, executor_host_os, names_retired_system_crew};",
            "use crate::executor_host_os;",
            "use crate::disabled_crew_message;",
            "fn probe() { crate::executor_host_os(); }",
            "fn probe() { crate::disabled_crew_message(); }",
        )], rejected=True, base=self.root / "crates/orbit-config/src")
        self.check_files(
            {snapshot: "use crate::crew_defaults::builtin_default_crews;\n"},
            rejected=False, base=self.root / "crates/orbit-config/src")

    def test_config_resolved_cannot_name_layering(self):
        # Layering admits documents through ResolvedConfig constructors, so the
        # resolved view stays below it, however the loader is spelled.
        src = self.root / "crates/orbit-config/src"
        self.check_rows([(relative, source + "\n") for relative, source in (
            ("resolved/config.rs", "use crate::layering::load_layered_resolved;"),
            ("resolved/config.rs", "use crate::layering::{load_layered_resolved};"),
            ("resolved/config.rs", "use crate::{layering::{self, load_layered_resolved}, raw::Probe};"),
            ("resolved/crew.rs", "use crate::layering as layered;"),
            ("resolved/crew.rs", "use super::super::layering::load::Probe;"),
            ("resolved/execution_env.rs", "use crate::load_effective_config;"),
            ("resolved/compatibility.rs", "use crate::{EffectiveConfigValue, ConfigFallback};"),
            ("resolved/mod.rs", "fn probe() { let _ = crate::layering::load_layered_resolved; }"),
        )], rejected=True, base=src)
        self.check_rows([(relative, source + "\n") for relative, source in (
            ("layering/load.rs", "use crate::resolved::{ResolvedConfig, warn_compatibility_keys};"),
            ("layering/load.rs", "impl ResolvedConfig { pub fn load() {} }"),
            ("resolved/config.rs", "use crate::config_document;"),
            ("resolved/config.rs", "// use crate::layering::load_layered_resolved;"),
            ("resolved/config.rs", 'const NOTE: &str = "crate::layering::load_layered_resolved";'),
        )], rejected=False, base=src)

    def test_config_crew_defaults_leaf_reaches_nothing_higher(self):
        base = self.root / "crates/orbit-config/src"
        leaf = "crew_defaults.rs"
        # The path scan and the use-allowlist scan both run on this file.
        self.check_rejected_exact_rows(base, [
            (leaf, source + "\n", 1) for source in (
                "use crate::resolved::Probe;",
                "use super::registry::Probe;",
                "use crate::raw::Probe;",
                "use toml::Value;",
                # [ORB-22452] Inline paths to crates outside std, orbit-common
                # and orbit-types count as the same edge as a use.
                "fn probe() -> toml::Value { toml::Value::Boolean(true) }",
                "fn probe() { let _ = serde_json::Value::Null; }",
                'fn probe() { let _ = serde::de::value::Error::custom(""); }',
            )
        ], rg_single_file=True)
        self.check_files({leaf: (
            "use std::collections::BTreeMap;\nuse orbit_common::model_defaults::{\n    A, B,\n};\n"
            "use orbit_types::identity::{Crew, CrewAssignment};\n")}, rejected=False, base=base)

    def test_config_domain_modules_cannot_name_the_registry(self):
        # [ORB-22707] The registry calls these modules' admitters, so they
        # must not reach back into it, directly or by a crate-root re-export.
        src = self.root / "crates/orbit-config/src"
        self.check_rows([(relative, source + "\n") for relative, source in (
            ("crew/ladder.rs", "use crate::ConfigSnapshot;"),
            ("crew/performance.rs", "impl crate::ConfigSnapshot {}"),
            ("operation/policy.rs", "use crate::registry::ConfigSnapshot;"),
            ("operation/layer.rs", "use super::super::registry::read_optional;"),
            ("provider_limit/policy.rs", "use crate::{ConfigSnapshot, CrewPerformancePolicy};"),
            ("provider_limit/budget.rs", "fn probe() { let _ = &crate::CONFIG_KEY_REGISTRY; }"),
        )], rejected=True, base=src)
        self.check_rejected_exact_rows(src, [
            ("alias.rs", "use crate::registry::read_optional;\n", 1),
            ("seeding.rs", "use crate::{describe_config_key, raw::Probe};\n", 1),
        ])
        self.check_rows([(relative, source + "\n") for relative, source in (
            ("crew/ladder.rs", "use crate::config_document;"),
            ("operation/policy.rs", "use super::crew::ReviewCrewPool;"),
            ("provider_limit/policy.rs", "use crate::CrewPerformancePolicy;"),
        )], rejected=False, base=src)
        self.check_files({"alias.rs": "use crate::config_document;\n"},
                         rejected=False, base=src)

    def test_config_document_leaf_admits_only_external_crates(self):
        base = self.root / "crates/orbit-config/src"
        leaf = "document/paths.rs"
        self.check_rejected_exact_rows(base, [
            (leaf, source + "\n", 1) for source in (
                "use crate::registry::Probe;",
                "use super::raw::Probe;",
                "fn probe() { crate::document::io::read(); }",
                "use serde_json::Value;",
            )
        ], rg_single_file=True)
        self.check_files({leaf: (
            "use std::path::Path;\nuse orbit_common::OrbitError;\n"
            "use orbit_common::security::redaction::redact_home_dir;\n"
            "use serde::de::DeserializeOwned;\n")}, rejected=False, base=base)

    def check_crate_edge(self, dependency, kind, target, rejected):
        metadata = self.root / "metadata.json"
        manifest = self.root / "crates/orbit-core/Cargo.toml"
        metadata.write_text(json.dumps({
            "workspace_members": ["orbit-core"],
            "packages": [{"id": "orbit-core", "name": "orbit-core",
                          "manifest_path": str(manifest),
                          "dependencies": [{"name": dependency, "kind": kind,
                                            "target": target}]}],
        }))
        result = self.run_guard()
        self.assertEqual(result.stderr, "", result.stderr)
        self.assertEqual(result.returncode, 1 if rejected else 0, result.stdout)

    def test_core_policy_edge_is_dev_only(self):
        # [ORB-22418] ARCHITECTURE.md records orbit-core -> orbit-policy as
        # dev-only and crates/orbit-core/Cargo.toml declares it under
        # [dev-dependencies]; the guard must reject a normal, build, or
        # target-normal edge while keeping the dev-only edge legal.
        # Production policy use stays with orbit-runtime and orbit-tools.
        for kind, target in ((None, None), ("build", None), (None, "cfg(unix)")):
            with self.subTest(kind=kind, target=target):
                self.check_crate_edge("orbit-policy", kind, target, rejected=True)
        for kind, target in (("dev", None), ("dev", "cfg(unix)")):
            with self.subTest(kind=kind, target=target):
                self.check_crate_edge("orbit-policy", kind, target, rejected=False)

    def test_orbit_web_lower_modules_do_not_name_api_or_serve(self):
        # [ORB-25492] state, projections, the leaves and their siblings sit
        # below api and serve. A comment or a string is not an edge. A missing leaf fails closed.
        web = self.root / "crates/orbit-web/src"
        self.check_rows([
            ("state/up.rs", source + "\n") for source in (
                "use crate::api::host_error_code;",
                "use crate::{state::DashboardState, api::host_error_code};",
                "fn probe() { crate::serve::build_state(); }",
            )
        ], rejected=True, base=web)
        self.check_rows([
            ("state/down.rs", "use crate::runtime_memo::RoutineMemoKey;\n"),
            ("state/down.rs", "// crate::api::host_error_code stays a comment\n"),
            ("state/down.rs", 'const NOTE: &str = "crate::serve::build_state";\n'),
        ], rejected=False, base=web)
        self.check_rejected_exact_rows(web, [
            ("projections.rs", "use crate::api::tasks::reads;\n", 1),
            ("connect.rs", "use crate::serve::open_browser;\n", 1),
            ("host_tunnels.rs", "use crate::{serve::DEFAULT_DASHBOARD_PORT};\n", 1),
            ("health.rs", "fn probe() { crate::api::router(); }\n", 1),
            ("assets.rs", "use crate::serve::build_app;\n", 1),
            ("shutdown.rs", "use crate::serve::run_server;\n", 1),
            ("runtime_memo.rs", "use crate::api::routines::RoutineMemoKey;\n", 1),
            ("runtime_memo.rs", "use crate::serve::shutdown_signal;\n", 1),
        ])
        self.check_files({
            "connect.rs": "pub(crate) const DEFAULT_DASHBOARD_PORT: u16 = 7878;\n",
            "shutdown.rs": "use orbit_core::OrbitError;\n",
            "assets.rs": "use crate::state::DashboardState;\n",
            "host_tunnels.rs": "use crate::connect::DEFAULT_DASHBOARD_PORT;\n"
                               "// api::forward is the HTTP side.\n",
            "projections.rs": "use crate::runtime_memo::TASK_RISKINESS_TTL;\n"
                              "// use crate::api::tasks::reads;\n"
                              'const NOTE: &str = "crate::serve::shutdown_signal";\n',
            "health.rs": "fn probe() {}\n",
            "runtime_memo.rs": "use orbit_core::OrbitError;\n",
        }, rejected=False, base=web)
        for required_leaf in ("runtime_memo.rs", "shutdown.rs"):
            missing = web / required_leaf
            missing.unlink()
            try:
                result = self.run_guard()
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("dependency scan path missing", result.stderr)
                self.assertIn(required_leaf, result.stderr)
                self.assertNotIn("dependency direction guard passed", result.stdout)
            finally:
                missing.write_text("")

    def test_orbit_web_host_tunnels_and_host_api_error_direction(self):
        # [ORB-38722] host_tunnels sits below state and shares HostApiErrorCode
        # through host_api_error; host_api_error sits below api, serve, state
        # and host_tunnels. Comments and string literals are not edges, and a
        # missing leaf fails closed.
        web = self.root / "crates/orbit-web/src"
        self.check_rejected_exact_rows(web, [
            ("host_tunnels.rs", "use crate::state::HostApiErrorCode;\n", 1),
            ("host_tunnels.rs", "use crate::{connect::DEFAULT_DASHBOARD_PORT, state::HostApiErrorCode};\n", 1),
            ("host_tunnels.rs", "fn probe() { let _ = crate::state::HostApiErrorCode::InternalError; }\n", 1),
            ("host_api_error.rs", "use crate::state::HostTarget;\n", 1),
            ("host_api_error.rs", "use crate::api::host;\n", 1),
            ("host_api_error.rs", "use crate::serve::ServeArgs;\n", 1),
            ("host_api_error.rs", "use crate::host_tunnels::HostTunnels;\n", 1),
            ("host_api_error.rs", "fn probe() { crate::state::DashboardState::single; }\n", 1),
        ])
        self.check_files({
            "host_tunnels.rs": (
                "use crate::host_api_error::HostApiErrorCode;\n"
                "// use crate::state::HostApiErrorCode;\n"
                'const NOTE: &str = "crate::state::HostApiErrorCode";\n'
                "fn lock_state(state: u8) -> u8 { state }\n"
            ),
            "host_api_error.rs": (
                "use axum::http::StatusCode;\n"
                "use orbit_common::OrbitError;\n"
                "use serde::Serialize;\n"
                "// crate::state::HostApiErrorCode moved here\n"
                'const NOTE: &str = "crate::api::host";\n'
            ),
        }, rejected=False, base=web)
        missing = web / "host_api_error.rs"
        missing.unlink()
        try:
            result = self.run_guard()
            self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("dependency scan path missing", result.stderr)
            self.assertIn("host_api_error.rs", result.stderr)
            self.assertNotIn("dependency direction guard passed", result.stdout)
        finally:
            missing.write_text("")

    def test_orbit_web_api_helpers_and_workspaces_direction(self):
        # [ORB-40291] api/helpers never names routines, and production code
        # under api/workspaces never names api::tasks. A missing root fails closed.
        web = self.root / "crates/orbit-web/src"
        self.check_rejected_exact_rows(web, [
            ("api/helpers.rs", "fn probe() { super::routines::authorization_denied(); }\n", 1),
            ("api/helpers.rs", "use super::{routines};\n", 1),
            ("api/workspaces/list.rs", "fn probe() { crate::api::tasks::create::binding_token(); }\n", 1),
            ("api/workspaces/list.rs", "use crate::{api::{tasks::create}};\n", 1),
            ("api/workspaces/list.rs", "use super::super::tasks::create;\n", 1),
        ])
        self.check_files({
            "api/helpers.rs": "// super::routines is the handler side.\n",
            "api/workspaces/list.rs": (
                "use crate::api::blocking;\n"
                "// crate::api::tasks reads workspace identity from here.\n"
                'const NOTE: &str = "crate::api::tasks";\n'
            ),
        }, rejected=False, base=web)
        for relative in ("api/helpers.rs", "api/workspaces"):
            target = web / relative
            parked = web / "parked"
            target.rename(parked)
            try:
                result = self.run_guard()
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("dependency scan path missing", result.stderr)
                self.assertIn(relative, result.stderr)
                self.assertNotIn("dependency direction guard passed", result.stdout)
            finally:
                parked.rename(target)


class RunnerReportingTests(unittest.TestCase):
    """Runner checks that run serially after the concurrent cases.

    Cases here run one at a time in this process, so process-wide patches
    (`os`, `subprocess`, `threading`, `time`, module constants) belong here,
    never in `RelativeImportTests`, whose cases share one process on a
    `ThreadPoolExecutor`.
    """

    def test_unreaped_process_test_skips_without_waitid_or_wnowait(self):
        # `os.__dict__` is process-global, so this runs here, after the
        # concurrent cases, like the other process-wide patches below.
        case = RelativeImportTests(
            "test_fixture_process_that_exited_unreaped_cannot_execute"
        )
        for missing in ("waitid", "WNOWAIT"):
            with self.subTest(missing=missing), mock.patch.dict(os.__dict__):
                os.__dict__.pop(missing, None)
                with self.assertRaises(unittest.SkipTest):
                    RelativeImportTests.test_fixture_process_that_exited_unreaped_cannot_execute(case)

    def test_collector_alone_refuses_to_pass_without_batches(self):
        case = RelativeImportTests("test_deferred_batches_report_as_expected")
        result = unittest.TestResult()
        case(result)
        self.assertEqual(len(result.failures), 1)
        self.assertIn("requires the default concurrent runner", result.failures[0][1])

    def test_concurrent_runner_discloses_skip_and_reason(self):
        class SkippedCase(unittest.TestCase):
            def test_missing_bash(self):
                self.skipTest("/bin/bash is not installed")

        output = io.StringIO()
        with mock.patch.object(unittest.defaultTestLoader, "loadTestsFromTestCase",
                               side_effect=[[SkippedCase("test_missing_bash")], []]), redirect_stderr(output):
            self.assertEqual(run_cases_concurrently(), 0)
        self.assertIn("SKIP:", output.getvalue())
        self.assertIn("/bin/bash is not installed", output.getvalue())
        self.assertIn("skipped=1", output.getvalue())

    def test_architecture_ratchet_uses_same_cfg_rules(self):
        spec = importlib.util.spec_from_file_location(
            "architecture_ratchet", SCRIPTS / "check-architecture-ratchet.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        with tempfile.TemporaryDirectory(dir=FIXTURE_PARENT) as temp:
            root = Path(temp)
            path = root / "crates/example/src/lib.rs"
            path.parent.mkdir(parents=True)
            for condition, visible in (("all(test,)", False), ("all(test)", False),
                                       ("any(test, unix,)", True), ("any(test, unix)", True)):
                with self.subTest(condition=condition):
                    path.write_text(f"#[cfg({condition})]\nuse crate::edge::Probe;\n")
                    sources = module.rust_sources(root)
                    self.assertEqual("crate::edge::Probe" in sources[0].masked, visible)

    def test_fixture_launchers_without_exit_observation_primitive(self):
        case = RelativeImportTests("test_deferred_batches_report_as_expected")
        case.setUp()
        self.addCleanup(case.doCleanups)
        compiler = case.root / "rustc"
        compiler.write_text("#!/bin/bash\nprintf 'compiler out\\n'\nprintf 'compiler err\\n' >&2\n")
        compiler.chmod(0o755)
        case.guard = case.root / "guard.sh"
        case.guard.write_text("printf 'guard out\\n'\nprintf 'guard err\\n' >&2\n")
        env = dict(os.environ, PATH=f"{case.root}:{os.environ.get('PATH', '')}")
        for missing in ("waitid", "WNOWAIT"):
            with self.subTest(missing=missing), mock.patch.dict(os.__dict__):
                os.__dict__.pop(missing, None)
                with mock.patch.dict(os.environ, env), mock.patch(
                    __name__ + ".RUSTC_COMPILE_TIMEOUT_SECONDS", 2
                ), mock.patch(__name__ + ".GUARD_TIMEOUT_SECONDS", 2):
                    compiled = case.compile_rustc_fixture([])
                    guard = case.run_guard()
                self.assertEqual((compiled.returncode, compiled.stdout, compiled.stderr),
                                 (0, "compiler out\n", "compiler err\n"))
                self.assertEqual((guard.returncode, guard.stdout, guard.stderr),
                                 (0, "guard out\n", "guard err\n"))

    def test_fixture_timeout_keeps_group_owned_until_final_signal(self):
        case = RelativeImportTests("test_deferred_batches_report_as_expected")
        case.setUp()
        self.addCleanup(case.doCleanups)
        case.guard = case.root / "guard.sh"
        case.guard.write_text("exec /bin/sleep 10\n")
        signal_group = _signal_owned_group
        for fallback in (False, True):
            if not fallback and not (hasattr(os, "waitid") and hasattr(os, "WNOWAIT")):
                continue
            signals = []
            reader_threads = []
            joined_reader_threads = []
            thread_class = threading.Thread
            thread_join = thread_class.join

            def make_thread(*args, **kwargs):
                thread = thread_class(*args, **kwargs)
                if getattr(kwargs.get("target"), "__name__", None) == "read_status":
                    reader_threads.append(thread)
                return thread

            def track_join(thread, *args, **kwargs):
                if thread in reader_threads:
                    joined_reader_threads.append(thread)
                return thread_join(thread, *args, **kwargs)

            def observe(process, signum):
                self.assertIsNone(process.returncode)
                signals.append(signum)
                signal_group(process, signum)

            with self.subTest(fallback=fallback), mock.patch.dict(os.__dict__):
                if fallback:
                    os.__dict__.pop("waitid", None)
                with (
                    mock.patch.object(threading, "Thread", side_effect=make_thread),
                    mock.patch.object(thread_class, "join", new=track_join),
                    mock.patch(__name__ + ".GUARD_TIMEOUT_SECONDS", 0.15),
                    mock.patch(__name__ + ".TERMINATION_GRACE_SECONDS", 0.05),
                    mock.patch(__name__ + "._signal_owned_group", side_effect=observe),
                ):
                    with self.assertRaisesRegex(AssertionError, "timed out"):
                        case.run_guard()
            self.assertEqual(signals, [signal.SIGTERM, signal.SIGKILL])
            if fallback:
                self.assertEqual(len(reader_threads), 1)
                self.assertEqual(joined_reader_threads, reader_threads)

    def test_fallback_exit_without_status_is_swept_and_reaped(self):
        case = RelativeImportTests("test_deferred_batches_report_as_expected")
        scenarios = (
            (
                "killed leader",
                [sys.executable, "-c", (
                    "import os, signal, time; os.close(1); os.close(2); "
                    "os.kill(os.getppid(), signal.SIGKILL); time.sleep(10)"
                )],
                dict(os.environ),
                -signal.SIGKILL,
            ),
            (
                "startup failure",
                ["true"],
                dict(os.environ, PYTHONHOME="/nonexistent-orbit-probe"),
                None,
            ),
        )
        with mock.patch.dict(os.__dict__):
            os.__dict__.pop("waitid", None)
            os.__dict__.pop("WNOWAIT", None)
            with mock.patch(__name__ + ".TERMINATION_GRACE_SECONDS", 0.03):
                for label, command, env, expected_returncode in scenarios:
                    with self.subTest(scenario=label):
                        with _fixture_process(command, env=env) as process:
                            result = case._supervise_group(
                                process,
                                command,
                                timeout_seconds=1.5,
                                timeout_message="fallback leader timed out",
                            )
                        if expected_returncode is None:
                            self.assertNotEqual(result.returncode, 0)
                        else:
                            self.assertEqual(result.returncode, expected_returncode)

    def test_fallback_exit_observes_finished_status_reader(self):
        thread = mock.Mock()
        thread.is_alive.return_value = False
        with mock.patch.dict(os.__dict__):
            os.__dict__.pop("waitid", None)
            os.__dict__.pop("WNOWAIT", None)
            for status in ([], [""], ["0"]):
                with self.subTest(status=status):
                    process = mock.Mock(_fixture_status=(thread, status))
                    self.assertTrue(_leader_exited_without_reaping(process))

    def test_supervisor_sweeps_group_before_reap_on_eof_and_clean_exit(self):
        for scenario in ("eof_after_term", "unknown_probe", "clean_exit"):
            with self.subTest(scenario=scenario):
                events = []
                state = {"leader_exited": scenario == "clean_exit", "reaped": False}
                case = RelativeImportTests("compile_rustc_fixture")

                class FakeProcess:
                    pid = 987654
                    returncode = None
                    stdout = io.StringIO("ok\n" if scenario == "clean_exit" else "")
                    stderr = io.StringIO("" if scenario == "clean_exit" else "leader-term\n")

                    def wait(self, timeout=None):
                        events.append("wait")
                        state["reaped"] = True
                        self.returncode = 0
                        return 0

                    def terminate(self):
                        events.append("terminate")

                    def kill(self):
                        events.append("kill")

                def fake_killpg(pgid, sig):
                    self.assertFalse(state["reaped"], f"signal {sig} after reap: {events}")
                    self.assertEqual(pgid, FakeProcess.pid)
                    events.append(("killpg", int(sig)))
                    if sig == signal.SIGTERM:
                        state["leader_exited"] = True
                    elif sig == 0 and scenario == "unknown_probe":
                        raise PermissionError("probe denied")

                def fake_waitid(idtype, idval, options):
                    self.assertFalse(state["reaped"], f"waitid after reap: {events}")
                    return mock.Mock(si_pid=FakeProcess.pid) if state["leader_exited"] else None

                clock = {"now": 0.0}

                def fake_sleep(seconds):
                    clock["now"] += seconds

                def fake_monotonic():
                    if scenario != "clean_exit" and ("killpg", int(signal.SIGTERM)) not in events:
                        clock["now"] += 0.05
                    return clock["now"]

                with (
                    mock.patch("os.killpg", side_effect=fake_killpg),
                    mock.patch("os.waitid", side_effect=fake_waitid, create=True),
                    mock.patch("os.P_PID", 1, create=True),
                    mock.patch("os.WNOWAIT", 0x1000000, create=True),
                    mock.patch("time.sleep", side_effect=fake_sleep),
                    mock.patch("time.monotonic", side_effect=fake_monotonic),
                ):
                    if scenario == "clean_exit":
                        result = case._supervise_group(
                            FakeProcess(),
                            ["rustc"],
                            timeout_seconds=5,
                            timeout_message="timed out",
                        )
                        self.assertEqual(result.returncode, 0)
                        self.assertEqual(result.stdout, "ok\n")
                        self.assertEqual(
                            events,
                            [("killpg", 0), ("killpg", int(signal.SIGKILL)), "wait"],
                        )
                    else:
                        with self.assertRaises(AssertionError) as raised:
                            case._supervise_group(
                                FakeProcess(),
                                ["rustc"],
                                timeout_seconds=0.05,
                                timeout_message="rustc timed out",
                            )
                        self.assertIn("rustc timed out", str(raised.exception))
                        self.assertIn("leader-term", str(raised.exception))
                        wait_index = events.index("wait")
                        self.assertIn(("killpg", int(signal.SIGTERM)), events[:wait_index])
                        self.assertIn(("killpg", int(signal.SIGKILL)), events[:wait_index])
                        self.assertEqual(events[wait_index:], ["wait"])

    def test_launchers_report_undecodable_pipe_output_as_capture_failure(self):
        """Malformed diagnostic bytes fail the launcher instead of yielding empty stderr."""
        child = (
            "import os, subprocess, sys\n"
            "pid_path = sys.argv[1]\n"
            "sleeper = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])\n"
            "open(pid_path, 'w').write(str(sleeper.pid))\n"
            "os.write(2, b'warning: example\\xff\\n')\n"
        )
        real_popen = subprocess.Popen
        # The Popen patch is process-wide, so this runs here, after the concurrent cases.
        case = RelativeImportTests("compile_rustc_fixture")
        case.guard = Path("guard.sh")
        case.env = dict(os.environ)
        temporary = tempfile.TemporaryDirectory(prefix="capture-failure-", dir=FIXTURE_PARENT)
        self.addCleanup(temporary.cleanup)
        launchers = {
            "compiler": lambda: case.compile_rustc_fixture(["--version"]),
            "guard": lambda: case.run_guard(),
        }
        for name, launch in launchers.items():
            with self.subTest(launcher=name):
                pid_path = Path(temporary.name) / f"{name}-grandchild.pid"

                def popen(command, *args, **kwargs):
                    return real_popen([sys.executable, "-c", child, str(pid_path)], *args, **kwargs)

                with mock.patch.object(subprocess, "Popen", side_effect=popen):
                    with self.assertRaises(AssertionError) as raised:
                        launch()
                message = str(raised.exception)
                self.assertIn("output capture failed", message)
                self.assertIn("stderr: UnicodeDecodeError", message)
                grandchild = int(pid_path.read_text())
                deadline = time.monotonic() + GROUP_REAP_TIMEOUT_SECONDS
                alive = True
                while alive and time.monotonic() < deadline:
                    try:
                        os.kill(grandchild, 0)
                        time.sleep(0.02)
                    except ProcessLookupError:
                        alive = False
                self.assertFalse(alive, "capture failure left the process group running")

    def test_launchers_bound_cleanup_when_the_child_cannot_be_reaped(self):
        # Both launchers must fail within bounded waits once the second reap
        # times out, never fall into Popen.__exit__'s implicit wait(), and keep
        # the ordinary timeout diagnostic and group cleanup (STD-03 §R17/R22).
        # The concurrent runner shares this process, so the Popen stand-in only
        # misbehaves for children this thread launches.
        temporary = tempfile.TemporaryDirectory(prefix="reap-exhaustion-", dir=FIXTURE_PARENT)
        self.addCleanup(temporary.cleanup)
        fake = Path(temporary.name) / "rustc"
        fake.write_text("#!/bin/sh\nexec sleep 30\n")
        fake.chmod(0o755)
        owner = threading.get_ident()
        real_popen = subprocess.Popen
        supervisors = [("native", False), ("fallback", True)]
        if not (hasattr(os, "waitid") and hasattr(os, "WNOWAIT")):
            supervisors = [("fallback", True)]
        launchers = {
            "compile_rustc_fixture": lambda case: case.compile_rustc_fixture(
                ["--version"], label="fixture", env=case.env,
            ),
            "run_guard": lambda case: case.run_guard(shell="sleep"),
        }
        for supervisor, fallback in supervisors:
            for stubborn in (True, False):
                for name, launch in launchers.items():
                    with self.subTest(supervisor=supervisor, launcher=name, stubborn=stubborn):
                        waits = []
                        spawned = []

                        class WatchedPopen(real_popen):
                            def __init__(self, args, *rest, **kwargs):
                                self.mine = threading.get_ident() == owner
                                super().__init__(args, *rest, **kwargs)
                                if self.mine:
                                    spawned.append(self)

                            def poll(self):
                                # On Darwin a zombie-only group can yield EPERM.
                                # Popen.send_signal then polls the leader, which
                                # would reap our simulated unreapable child.
                                if stubborn and self.mine:
                                    return None
                                return super().poll()

                            def wait(self, timeout=None):
                                if not (stubborn and self.mine):
                                    return super().wait(timeout=timeout)
                                waits.append(timeout)
                                if timeout is None:
                                    raise AssertionError("unbounded wait on an unreapable child")
                                raise subprocess.TimeoutExpired(self.args, timeout)

                        case = RelativeImportTests(name)
                        case.guard = "30"
                        path = os.pathsep.join((temporary.name, os.environ.get("PATH", "")))
                        case.env = dict(os.environ, PATH=path)
                        case.rustc_deadline_seconds = 1
                        case.guard_deadline_seconds = 1
                        try:
                            with mock.patch.dict(os.__dict__):
                                if fallback:
                                    os.__dict__.pop("waitid", None)
                                    os.__dict__.pop("WNOWAIT", None)
                                with mock.patch.object(subprocess, "Popen", WatchedPopen):
                                    with self.assertRaises(AssertionError) as raised:
                                        launch(case)
                        finally:
                            for child in spawned:
                                if child.returncode is not None:
                                    continue
                                try:
                                    os.killpg(child.pid, signal.SIGKILL)
                                except (ProcessLookupError, PermissionError):
                                    pass
                                real_popen.wait(child, timeout=10)
                        message = str(raised.exception)
                        self.assertIn("timed out after 1s", message)
                        self.assertEqual(len(spawned), 1)
                        if stubborn:
                            self.assertEqual(waits, [GROUP_REAP_TIMEOUT_SECONDS] * 2)
                            self.assertIn("was not reaped", message)
                            self.assertIn(f"pid {spawned[0].pid}", message)
                        else:
                            self.assertNotIn("was not reaped", message)
                            self.assertEqual(spawned[0].returncode, -signal.SIGTERM)

# Each case builds its own fixture tree and spends most of its time in the
# guard's Python and ripgrep subprocesses, so independent cases run concurrently.
# Four workers match the hosted 4-vCPU guardrails runner.
CONCURRENT_CASES = 4


def available_cpus():
    if hasattr(os, "sched_getaffinity"):
        return len(os.sched_getaffinity(0))
    return os.cpu_count() or 1


def run_case(case):
    result = unittest.TestResult()
    case(result)
    return result


def run_cases_concurrently():
    """Run every case once, each with its own result, and report like unittest."""
    global DEFERRED
    cases = list(unittest.defaultTestLoader.loadTestsFromTestCase(RelativeImportTests))
    concurrent = [case for case in cases if case._testMethodName != DEFERRED_CASE]
    workers = max(1, min(CONCURRENT_CASES, available_cpus(), len(concurrent)))
    started = time.perf_counter()
    DEFERRED = {"accepted": [], "rejected": []}
    try:
        with ThreadPoolExecutor(max_workers=workers) as pool:
            results = list(pool.map(run_case, concurrent))
        # Every other case has registered its accepted batches by now.
        results += [run_case(case) for case in cases if case._testMethodName == DEFERRED_CASE]
    finally:
        DEFERRED = None
    # These runner checks must run after deferred collection: they exercise
    # the runner itself and must not share its active batch accumulator.
    reporting_cases = list(unittest.defaultTestLoader.loadTestsFromTestCase(RunnerReportingTests))
    cases += reporting_cases
    results += [run_case(case) for case in reporting_cases]
    elapsed = time.perf_counter() - started
    problems = [("ERROR", case, trace) for result in results for case, trace in result.errors]
    problems += [("FAIL", case, trace) for result in results for case, trace in result.failures]
    for kind, case, trace in problems:
        print("=" * 70, file=sys.stderr)
        print(f"{kind}: {case}", file=sys.stderr)
        print("-" * 70, file=sys.stderr)
        print(trace, file=sys.stderr)
    skipped = [(case, reason) for result in results for case, reason in result.skipped]
    for case, reason in skipped:
        print(f"SKIP: {case}: {reason}", file=sys.stderr)
    ran = sum(result.testsRun for result in results)
    unexpected = sum(len(result.unexpectedSuccesses) for result in results)
    print("-" * 70, file=sys.stderr)
    print(f"Ran {ran} tests in {elapsed:.3f}s ({workers} concurrent, "
          f"{GUARD_RUNS[0]} guard runs)", file=sys.stderr)
    # A case that ran nothing, or a lost result, is a failure, never a pass.
    if not cases or ran != len(cases) or problems or unexpected:
        print(f"FAILED (cases={len(cases)}, ran={ran}, problems={len(problems)}, "
              f"unexpected successes={unexpected})", file=sys.stderr)
        return 1
    print(f"OK (skipped={len(skipped)})" if skipped else "OK", file=sys.stderr)
    return 0


if __name__ == "__main__":
    # The bare class name selects the whole class, so it takes the same concurrent
    # runner as no argument. A named case or a unittest option keeps the serial runner.
    if sys.argv[1:] in ([], ["RelativeImportTests"]):
        sys.exit(run_cases_concurrently())
    unittest.main()

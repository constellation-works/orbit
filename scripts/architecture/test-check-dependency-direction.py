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

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from guard_scratch import SCRATCH_ROOT


SCRIPTS = Path(__file__).resolve().parent
CHECKOUT = SCRIPTS.parents[1]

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
    """Read a child pipe to EOF within MAX_CAPTURED_CHARS so waits never deadlock."""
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
_FALLBACK_LEADER = """
import os, signal, subprocess, sys
fd = int(sys.argv[1])
try:
    child = subprocess.Popen(sys.argv[2:])
except OSError as error:
    print(error, file=sys.stderr)
    os.write(fd, b"127"); os.close(fd); os.close(1); os.close(2)
    while True:
        signal.pause()
os.close(1); os.close(2)
os.write(fd, str(child.wait()).encode()); os.close(fd)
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
        process = native_launcher(options) if native_launcher is not None else subprocess.Popen(command, **options)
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
            return os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT) is not None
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
        # On Darwin, killpg raises EPERM for a zombie-only group.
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
    """Return a process state, '?' when probing is inconclusive, or None if gone."""
    try:
        with opener(f"/proc/{pid}/stat", "rb") as stat:
            raw = stat.read().decode("utf-8", "replace")
    except OSError:
        raw = ""
    if raw:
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
    """Wait until pid is gone or an unreaped zombie; '?' marks an unknown probe."""
    deadline = time.monotonic() + timeout_seconds
    while True:
        state = process_state(pid)
        if state is None or state in ("Z", "X") or time.monotonic() >= deadline:
            return state
        time.sleep(0.02)


class RelativeImportTests(unittest.TestCase):
    # Per-instance deadline overrides for the reap-exhaustion regression; the
    # concurrent runner shares the module constants, so tests never patch them.
    rustc_deadline_seconds = None
    guard_deadline_seconds = None

    RUNTIME_MACRO_PRELUDE = (
        "pub mod base { pub mod shared { pub struct Value; } pub struct Value; }\n"
        "pub mod builder { pub struct Value; }\n"
    )
    RUNTIME_FORWARDER = "macro_rules! emit { ($item:item) => { $item }; }\n"
    RUNTIME_STRINGIFIER = "macro_rules! emit { ($item:item) => { const _: &str = stringify!($item); }; }\n"
    RUNTIME_EXPORT = "#[macro_export]\n"
    RUNTIME_BASE_ALIAS = "pub use crate::base::shared as foundation;\n"
    RUNTIME_BUILDER_ITEM = "pub use crate::builder as foundation;"
    RUNTIME_EMIT_CALL = "emit!(pub use crate::builder as foundation;);\npub mod stored;\n"

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="dependency-direction-", dir=SCRATCH_ROOT)
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        # The mandatory scan roots and minimal workspace harness are shared with
        # test-ci-fast-guards.py and check-dependency-guard-fixture.py.
        self.guard, env_updates = dependency_guard_fixture.prepare_guard_workspace(self.root)
        self.env = dict(os.environ, **env_updates)
        crates = self.root / "crates"
        self.core = crates / "orbit-core/src"
        self.unit = self.core / "unit"
        self.runtime = crates / "orbit-runtime/src"
        self.store = crates / "orbit-store/src"
        self.tools = crates / "orbit-tools/src"
        self.config = crates / "orbit-config/src"
        self.common = crates / "orbit-common/src"
        self.web = crates / "orbit-web/src"
        self.engine = crates / "orbit-engine/src"
        self.vcs = self.root / dependency_guard_fixture.VCS

    @staticmethod
    def rows_for(path, sources):
        return [(path, source if source.endswith("\n") else source + "\n") for source in sources]

    @staticmethod
    def exact_for(path, sources, line=1):
        return [(path, source if source.endswith("\n") else source + "\n", line) for source in sources]

    @contextmanager
    def named_case(self, name):
        """Tag subTest failures and deferred batches with a readable scenario name."""
        previous = getattr(self, "_case_label", None)
        self._case_label = name
        try:
            with self.subTest(case=name):
                yield
        finally:
            self._case_label = previous

    def assert_cannot_execute(
        self, pid, timeout_seconds=GROUP_REAP_TIMEOUT_SECONDS, process_state=None,
    ):
        state = _wait_until_cannot_execute(
            pid, timeout_seconds, process_state=process_state or _process_state,
        )
        self.assertIn(state, (None, "Z", "X"), f"pid {pid} can still execute (state {state!r})")

    def _run_with_optional_files(self, *, files=None, base=None, env=None, shell="bash", guard=None):
        if files is None:
            return self.run_guard(env=env, shell=shell, guard=guard)
        with self.fixture_files(base or self.root, files):
            return self.run_guard(env=env, shell=shell, guard=guard)

    def assert_guard_ok(
        self, *, files=None, base=None, env=None, shell="bash", guard=None, require_pass_line=False,
    ):
        result = self._run_with_optional_files(files=files, base=base, env=env, shell=shell, guard=guard)
        self.assertEqual(result.stderr, "", result.stderr)
        self.assertEqual(result.returncode, 0, result.stdout)
        if require_pass_line:
            self.assertIn("dependency direction guard passed", result.stdout)
        return result

    def assert_guard_rejected(
        self, expected=(), *, files=None, base=None, env=None, shell="bash", guard=None,
        returncode=1, check_stderr_empty=True,
    ):
        result = self._run_with_optional_files(files=files, base=base, env=env, shell=shell, guard=guard)
        if check_stderr_empty:
            self.assertEqual(result.stderr, "", result.stderr)
        combined = result.stdout + result.stderr
        if returncode is None:
            self.assertNotEqual(result.returncode, 0, combined)
        else:
            self.assertEqual(result.returncode, returncode, result.stdout if check_stderr_empty else combined)
        target = result.stdout if check_stderr_empty else combined
        for text in expected:
            self.assertIn(text, target)
        return result

    def assert_missing_path_fails_closed(
        self, path, *, expect_missing_diag=True, missing_name=None, shell="bash",
    ):
        parked = self.root / f"parked-{path.name}-{zlib.crc32(str(path).encode()):08x}"
        path.rename(parked)
        try:
            result = self.run_guard(shell=shell)
            self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
            if expect_missing_diag:
                self.assertIn("dependency scan path missing", result.stderr)
                self.assertIn(missing_name or path.name, result.stderr)
            self.assertNotIn("dependency direction guard passed", result.stdout)
        finally:
            parked.rename(path)

    def assert_runtime_metadata_compiles(
        self, *, flags=(), label="rustc fixture compile", crate=None,
    ):
        crate_dir = crate or self.runtime
        out_dir = crate or self.root
        compiled = self.compile_rustc_fixture(
            ["--edition=2024", "--crate-type=lib", "--emit=metadata",
             *flags, "-o", str(out_dir / "runtime.rmeta"), str(crate_dir / "lib.rs")],
            label=label,
        )
        self.assertEqual(compiled.returncode, 0, compiled.stderr)

    def assert_runtime_compiles(self, files):
        """Check a runtime fixture compiles in production and test configurations."""
        with tempfile.TemporaryDirectory(prefix="runtime-compile-", dir=SCRATCH_ROOT) as compile_root:
            crate = Path(compile_root)
            for relative, source in files.items():
                (crate / relative).parent.mkdir(parents=True, exist_ok=True)
                (crate / relative).write_text(source)
            for mode, flags in (("production", ()), ("test", ("--test",))):
                self.assert_runtime_metadata_compiles(
                    flags=flags, label=f"runtime fixture compile ({mode})", crate=crate,
                )

    def check_runtime_macro_scope(self, source, rejected):
        with self.fixture_files(self.runtime, {
            "lib.rs": source,
            "stored/mod.rs": "pub use crate::foundation::Value;\n",
        }):
            self.assert_runtime_metadata_compiles()
            if rejected:
                self.assert_guard_rejected(("stored/mod.rs:1",))
            else:
                self.assert_guard_ok()

    def check_runtime_macro_cases(self, cases, *, both_delimiters=False, compile_both_modes=False):
        """Check `(name, body, rejected)` runtime macro-scope cases."""
        delimiters = (("(", ")"), ("[", "]")) if both_delimiters else (("(", ")"),)
        token = f"!({self.RUNTIME_BUILDER_ITEM})"
        for opening, closing in delimiters:
            for name, body, rejected in cases:
                label = {"case": name} if not both_delimiters else {"case": name, "delimiter": opening}
                with self.subTest(**label):
                    if both_delimiters:
                        self.assertIn(token, body, name)
                        rendered = body.replace(token, f"!{opening}{self.RUNTIME_BUILDER_ITEM}{closing}")
                    else:
                        rendered = body
                    source = self.RUNTIME_MACRO_PRELUDE + rendered
                    if compile_both_modes:
                        self.assert_runtime_compiles({
                            "lib.rs": source,
                            "stored/mod.rs": "pub use crate::foundation::Value;\n",
                        })
                    self.check_runtime_macro_scope(source, rejected=rejected)

    def check_edge_rule(
        self, name, *, base=None, rejected=(), rejected_exact=(), accepted=(),
        accepted_files=None, shared=None, rg_single_file=False,
    ):
        """Check one directional edge rule with named subTest/deferred attribution."""
        with self.named_case(name):
            if rejected:
                batches_to_check = (
                    rejected if isinstance(rejected[0], (list, tuple)) and rejected[0]
                    and isinstance(rejected[0][0], tuple)
                    else (rejected,)
                )
                for batch in batches_to_check:
                    self.check_rows(batch, rejected=True, shared=shared, base=base)
            if rejected_exact:
                self.check_rejected_exact_rows(
                    base or self.unit, rejected_exact, shared=shared, rg_single_file=rg_single_file,
                )
            if accepted:
                self.check_rows(accepted, rejected=False, shared=shared, base=base)
            if accepted_files is not None:
                self.check_files(accepted_files, rejected=False, base=base)

    def test_fixture_process_that_exited_unreaped_cannot_execute(self):
        if not hasattr(os, "waitid") or not hasattr(os, "WNOWAIT"):
            self.skipTest("requires os.waitid and os.WNOWAIT")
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
            ("ps_failed", subprocess.CompletedProcess([], 1, "Z\n", "ps failed"),
             UNKNOWN_PROCESS_STATE, True),
            ("ps_missing", FileNotFoundError("ps not found"), UNKNOWN_PROCESS_STATE, True),
        )
        for name, ps_probe, expected, can_execute in cases:
            with self.subTest(process=name):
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

    def test_fixture_trees_are_built_outside_the_checkout(self):
        """docs/standards/check.sh walks the checkout while this suite runs beside it."""
        self.assertFalse(SCRATCH_ROOT.is_relative_to(CHECKOUT), SCRATCH_ROOT)
        self.assertFalse(self.root.resolve().is_relative_to(CHECKOUT), self.root)

    def test_worker_crash_cleans_scratch(self):
        scratch = self.root / "worker-scratch"
        scratch.mkdir()
        env = dict(self.env, TMPDIR=str(scratch))

        def assert_crash_cleaned(expected):
            result = self.run_guard(env=env, shell=SYSTEM_BASH)
            self.assertGreater(result.returncode, 0, result.stderr)
            self.assertNotEqual(result.returncode, 141, result.stderr)
            for text in expected:
                self.assertIn(text, result.stderr)
            self.assertEqual(list(scratch.iterdir()), [])

        with self.subTest(case="invalid utf8"):
            bad = self.unit / "bad.rs"
            bad.write_bytes(b"\xff\xfe invalid utf8\n")
            try:
                assert_crash_cleaned(("dependency worker failed",))
            finally:
                bad.unlink(missing_ok=True)
        with self.subTest(case="substituted handler crash"):
            source = self.guard.read_text()
            needle = "        status = HANDLERS[cmd](argv[1:], out_buf, err_buf)"
            self.assertIn(needle, source)
            self.guard.write_text(source.replace(
                needle,
                "        if 'unit/backlog_forecast' in argv:\n"
                "            raise RuntimeError('fixture worker crash')\n" + needle,
            ))
            assert_crash_cleaned(("fixture worker crash", "dependency worker failed"))

    def test_worker_exits_after_parent_is_killed(self):
        marker = self.root / "worker-ready"
        worker_marker = self.root / "worker-python"
        gate = self.root / "parent-gate"
        os.mkfifo(gate)
        source = self.guard.read_text()
        ready = 'exec 5>&- 6>&-\n\nworker_call()'
        self.assertIn(ready, source)
        source = source.replace(
            ready,
            'exec 5>&- 6>&-\n'
            f'printf "%s\\n" "$worker_pid" > {shlex.quote(str(marker))}\n'
            f'read -r unused < {shlex.quote(str(gate))}\n\nworker_call()',
        ).replace(
            '    wf.write("READY\\n")',
            f'    pathlib.Path({str(worker_marker)!r}).write_text(str(__import__("os").getpid()))\n'
            '    wf.write("READY\\n")',
        )
        self.guard.write_text(source)
        process = subprocess.Popen(
            [SYSTEM_BASH, str(self.guard)], env=self.env, stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True,
        )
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
            _signal_owned_group(process, signal.SIGKILL)
            process.wait(timeout=GROUP_REAP_TIMEOUT_SECONDS)

    def test_renamed_rusqlite_is_not_allowed_in_production_dependencies(self):
        (self.root / "Cargo.toml").write_text('[workspace.dependencies]\nalias = { package = "rusqlite", version = "1" }\n')
        (self.root / "crates/orbit-core/Cargo.toml").write_text(
            '[package]\nname = "orbit-core"\n'
            '[dependencies]\ndb = { package = "rusqlite", version = "1" }\nalias = { workspace = true }\n'
            '[build-dependencies]\ndb = { package = "rusqlite", version = "1" }\n'
            "[target.'cfg(unix)'.dependencies]\ndb = { package = \"rusqlite\", version = \"1\" }\n"
        )
        result = self.assert_guard_rejected(
            [f"{section}.rusqlite is forbidden outside"
             for section in ("dependencies", "build-dependencies", "target.cfg(unix).dependencies")],
            returncode=None, check_stderr_empty=False,
        )
        self.assertEqual(result.stdout.count("Cargo.toml: dependencies.rusqlite is forbidden outside"), 1)

    def test_runtime_layer_accessors_and_builder_reexports(self):
        # Layer accessors, builder crate-root re-exports [ORB-32565], raw
        # identifiers [ORB-32630], char quotes, mixed/glob trees, root aliases
        # [ORB-32629], chained re-exports, and stringified docs.
        def probe_rows(entries, prefix="probe"):
            return [(f"{layer}/{prefix}_{index}.rs", source + "\n", 1)
                    for index, (layer, source) in enumerate(entries)]

        reexport_table = (
            ("layer_accessors_and_builder", None, (
                ("base", "fn f(runtime: RuntimeKernel) { runtime.stored(); }"),
                ("base", "fn f(runtime: RuntimeKernel) { runtime.host_mut(); }"),
                ("base", "fn f(runtime: RuntimeKernel) { runtime.run(); }"),
                ("base", "fn f(runtime: RuntimeKernel) { runtime.r#run(); }"),
                ("stored", "fn f(runtime: RuntimeKernel) { runtime.host(); }"),
                ("stored", "fn f(runtime: RuntimeKernel) { runtime.task_pr_forge(); }"),
                ("stored", "fn f(runtime: RuntimeKernel) { runtime.run_mut(); }"),
                ("host", "fn f(runtime: RuntimeKernel) { runtime.run(); }"),
                ("host", "fn f(other: RuntimeKernel) { other.run(); }"),
                ("base", "use crate::builder::Thing;"),
                ("stored", "use crate::{builder::Thing};"),
                ("host", "use crate::builder::Thing;"),
            ), {
                "base/allowed.rs": '// runtime.stored()\nconst X: &str = "runtime.host()";\n',
                "base/raw_binding.rs": "fn f() { let r#type = 1; let _ = r#type; }\n",
                "host/allowed.rs": "fn f(worker: Worker) { Worker::run(worker); }\n",
            }),
            ("builder_owned_root_reexports", "pub use builder::{Composed, Other as Renamed};\n", (
                ("stored", "use crate::builder::Composed;"),
                ("stored", "use crate::Composed;"),
                ("stored", "use crate::{Renamed};"),
                ("base", "fn f() { let _ = crate::Composed::new(); }"),
                ("host", "use crate::{Composed as Alias};"),
            ), {
                "lib.rs": "pub use base::binding::Partition;\npub use builder::Composed;\n",
                "stored/direct.rs": "use crate::base::binding::Partition;\n",
                "stored/reexported.rs": "use crate::Partition;\n",
                "host/reexported.rs": "use crate::{Partition};\n",
            }),
            ("builder_owned_self_root_reexports",
             "pub use self::builder::{Composed, Other as Renamed};\npub use self::{builder::Nested};\n", (
                ("stored", "use crate::Composed;"),
                ("stored", "use crate::{Renamed, Nested};"),
            ), {
                "lib.rs": "pub use self::base::binding::Partition;\npub use self::builder::Composed;\n",
                "stored/direct.rs": "use crate::base::binding::Partition;\n",
                "stored/reexported.rs": "use crate::Partition;\n",
                "host/reexported.rs": "use crate::{Partition};\n",
            }),
            ("raw_identifier_builder_alias", "pub use builder::Composed as r#type;\n", (
                ("stored", "pub use crate::r#type;"),
                ("stored", "use crate::{r#type};"),
                ("host", "use crate::{Other, r#type as Alias};"),
                ("base", "fn f() { let _ = crate::r#type::new(); }"),
            ), {
                "lib.rs": "pub use builder::Composed as r#type;\n",
                "stored/prefix.rs": "use crate::r#types::Thing;\n",
                "stored/nested.rs": "use crate::base::r#type::Thing;\n",
                "host/reexported.rs": "use crate::{r#other as Alias};\n",
            }),
            ("builder_reexports_after_char_quotes",
             "mod quoted { const QUOTE: char = '\"'; }\npub use builder::AfterChar;\n"
             'const CHAR_TEXT: &str = "sentinel";\n'
             "mod byte_quoted { const QUOTE: u8 = b'\"'; }\npub use builder::AfterByte;\n"
             'const BYTE_TEXT: &str = "sentinel";\n', (
                ("stored", "use crate::AfterChar;"),
                ("stored", "use crate::AfterByte;"),
            ), {
                "lib.rs": '// pub use builder::CommentExample;\nconst TEXT: &str = "pub use builder::StringExample;";\n'
                          "pub use base::binding::{Partition, CommentExample, StringExample};\n",
                "stored/probe.rs": "use crate::{Partition, CommentExample, StringExample};\n",
            }),
            ("crate_root_alias_of_builder_module", "pub use crate::builder as Assembly;\n", (
                ("stored", "pub use crate::Assembly::Composed;"),
                ("stored", "use crate::Assembly;"),
                ("base", "use crate::Assembly::Composed;"),
                ("host", "use crate::{Assembly::Composed as Alias};"),
                ("base", "fn f() { let _ = crate::Assembly::Composed::new(); }"),
            ), {
                "lib.rs": "pub use crate::builder as Assembly;\npub use crate::base as Foundation;\n"
                          "pub use self::base::binding as Binding;\n",
                "stored/direct.rs": "use crate::Foundation::binding::Partition;\n",
                "host/direct.rs": "use crate::{Foundation::binding::Partition};\nuse crate::Binding::Thing;\n",
            }),
            ("stringified_builder_alias",
             "#![doc = stringify!(pub use crate::builder as foundation;)]\npub use crate::builder as foundation;\n", (
                ("stored", "pub use crate::foundation::Value;"),
            ), {
                "lib.rs": "#![doc = stringify!(pub use crate::builder as foundation;)]\npub mod builder {}\n"
                          "pub mod base { pub mod shared { pub struct Value; } }\n"
                          "pub use crate::base::shared as foundation;\npub mod stored;\n",
                "stored/mod.rs": "pub use crate::foundation::Value;\n",
            }),
        )
        for name, shared_lib, rejected_entries, accepted_files in reexport_table:
            with self.named_case(name):
                shared = {"lib.rs": shared_lib} if shared_lib is not None else None
                rows = [("stored/mod.rs", "pub use crate::foundation::Value;\n", 1)] if name == "stringified_builder_alias" else probe_rows(rejected_entries)
                self.check_rejected_exact_rows(self.runtime, rows, shared=shared)
                self.check_files(accepted_files, rejected=False, base=self.runtime)

        with self.named_case("self_aliases_and_chained_reexports"):
            for shared_lib, source in (
                ("pub use self::builder as Assembly;\n", "use crate::Assembly::Composed;\n"),
                ("pub use self::builder::Composed;\n", "use crate::Composed;\n"),
            ):
                with self.subTest(lib=shared_lib.strip()):
                    self.check_rejected_exact_rows(
                        self.runtime, [("stored/probe.rs", source, 1)], shared={"lib.rs": shared_lib},
                    )
            for reverse in (False, True):
                bindings = ["pub use crate::builder as assembly;", "pub use crate::assembly::Composed;"]
                if reverse:
                    bindings.reverse()
                with self.subTest(reverse=reverse):
                    self.check_rejected_exact_rows(
                        self.runtime, [("stored/probe.rs", "pub use crate::Composed;\n", 1)],
                        shared={"lib.rs": "\n".join(bindings) + "\n"},
                    )
                    self.check_files({
                        "lib.rs": "\n".join(binding.replace("builder", "base") for binding in bindings) + "\n",
                        "stored/probe.rs": "pub use crate::Composed;\n",
                    }, rejected=False, base=self.runtime)

        with self.named_case("mixed_and_glob_builder_reexports"):
            for builder in ("builder", "r#builder"):
                with self.subTest(builder=builder):
                    self.check_files({
                        "lib.rs": f"pub use base::Partition;\npub mod assembly {{ pub use crate::{builder}::Composed as Partition; }}\n",
                        "stored/probe.rs": "use crate::Partition;\n",
                    }, rejected=False, base=self.runtime)
                    self.check_files({
                        "lib.rs": f"pub use crate::{builder}::Composed as Partition;\n",
                        "stored/probe.rs": "use crate::Partition;\n",
                    }, rejected=True, base=self.runtime)
            for tree, item in (
                ("{base::Partition, builder::Composed}", "Composed"),
                ("crate::{base::Partition, builder::{inner::{Thing as Renamed}}}", "Renamed"),
                ("{base::Partition, builder::{inner::self as Inner}}", "Inner"),
            ):
                with self.subTest(tree=tree):
                    self.check_files({"lib.rs": f"pub use {tree};\n", "stored/probe.rs": f"use crate::{item};\n"},
                                     rejected=True, base=self.runtime)
            for glob_tree in ("self::builder::*", "builder::*", "{base::Partition, builder::*}",
                              "crate::{base::Partition, builder::{inner::*}}"):
                with self.subTest(glob=glob_tree):
                    result = self.assert_guard_rejected(
                        files={"lib.rs": f"pub use {glob_tree};\n"}, base=self.runtime, check_stderr_empty=False,
                    )
                    self.assertIn("must not glob re-export builder", result.stdout)
            self.check_files({
                "lib.rs": "pub use crate::{base::{Partition, binding::Thing as BaseThing}, builder::Composed};\n",
                "stored/probe.rs": "use crate::{Partition, BaseThing};\n",
            }, rejected=False, base=self.runtime)

    def test_runtime_builder_value_alias_does_not_shadow_module_path(self):
        source = (
            "pub mod base { pub struct Binding; }\npub mod builder { pub fn build<T>() {} }\n"
            "pub mod assembly { pub use crate::base::Binding; pub fn owned<T>() {} }\n"
            "pub use crate::builder::build as assembly;\n"
            "pub use crate::assembly::Binding as OwnedBinding;\npub mod stored;\n"
        )
        with self.fixture_files(self.runtime, {"lib.rs": source, "stored/mod.rs": "pub use crate::assembly::Binding;\n"}):
            self.assert_runtime_metadata_compiles()
            self.assert_guard_ok()
        self.check_files({
            "lib.rs": source,
            "base/direct.rs": "use crate::{assembly::Binding};\n",
            "stored/relative.rs": "use super::super::assembly::Binding;\n",
            "host/chained.rs": "use crate::OwnedBinding;\n",
        }, rejected=False, base=self.runtime)
        turbofish = (
            "pub fn generic_paths() {\n    crate::assembly::<u8>();\n    super::assembly::<u8>();\n"
            "    crate::assembly::owned::<u8>();\n    super::assembly::owned::<u8>();\n}\n"
            "use crate::assembly::*;\n"
        )
        with self.fixture_files(self.runtime, {"lib.rs": source, "stored/mod.rs": turbofish}):
            self.assert_runtime_metadata_compiles()
            result = self.assert_guard_rejected()
            self.assertCountEqual(result.stdout.splitlines(), {
                f"{self.runtime / 'stored/mod.rs'}:2:    crate::assembly::<u8>();",
                f"{self.runtime / 'stored/mod.rs'}:3:    super::assembly::<u8>();",
                "orbit-runtime stored must not name builder or its crate-root re-exports",
            }, result.stdout)
        self.check_rejected_exact_rows(self.runtime, [
            (f"{layer}/value_{index}.rs", path, 1)
            for index, (layer, path) in enumerate((
                ("base", "fn f() { crate::assembly(); }\n"),
                ("stored", "use crate::assembly;\n"),
                ("host", "use super::super::assembly;\n"),
            ))
        ], shared={"lib.rs": source})

    def test_runtime_cfg_disabled_same_named_module_keeps_builder_alias_chain(self):
        source = (
            "pub mod builder { pub fn build() {} }\n#[cfg(any())]\npub mod assembly {}\n"
            "pub use crate::builder as assembly;\npub use crate::assembly::build as build_runtime;\n"
            "pub mod stored;\n"
        )
        with self.fixture_files(self.runtime, {"lib.rs": source, "stored/mod.rs": "pub use crate::build_runtime;\n"}):
            self.assert_runtime_metadata_compiles()
            self.assert_guard_rejected(("orbit-runtime stored must not name builder",))

    def test_runtime_item_macro_root_alias(self):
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
                        with self.fixture_files(self.runtime, {
                            "lib.rs": source, "stored/mod.rs": "pub use crate::foundation::Value;\n",
                        }):
                            self.assert_runtime_metadata_compiles()
                            if module == "builder":
                                self.assert_guard_rejected(("stored/mod.rs:1",))
                            else:
                                self.assert_guard_ok()

    def compile_rustc_fixture(self, args, label="rustc fixture compile", env=None):
        """Run rustc for a fixture compile under the shared deadline and reap on timeout."""
        command = ["rustc", *args]
        deadline = self.rustc_deadline_seconds or RUSTC_COMPILE_TIMEOUT_SECONDS
        with _fixture_process(
            command, env=env,
            native_launcher=lambda options: subprocess.Popen(["rustc", *args], **options),
        ) as process:
            return self._supervise_group(
                process, command, timeout_seconds=deadline,
                timeout_message=f"{label} timed out after {deadline}s (STD-03 §R17/R22)",
            )

    def _supervise_group(self, process, command, *, timeout_seconds, timeout_message):
        """Drain output and supervise an owned process-group leader under a bounded deadline."""
        stdout_chunks, stderr_chunks, failures = [], [], []
        lock = threading.Lock()
        stdout_thread = threading.Thread(
            target=_drain_stream, args=(process.stdout, stdout_chunks, lock, failures, "stdout"), daemon=True,
        )
        stderr_thread = threading.Thread(
            target=_drain_stream, args=(process.stderr, stderr_chunks, lock, failures, "stderr"), daemon=True,
        )
        timed_out = completed = reap_failed = False
        try:
            stdout_thread.start()
            stderr_thread.start()
            deadline = time.monotonic() + timeout_seconds
            while True:
                remaining = deadline - time.monotonic()
                with lock:
                    capture_failed = bool(failures)
                if capture_failed:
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
                    if (_leader_exited_without_reaping(process)
                            and not stdout_thread.is_alive() and not stderr_thread.is_alive()):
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
            stdout, stderr, capture_failures = "".join(stdout_chunks), "".join(stderr_chunks), list(failures)
        if reap_failed:
            cause = f"{timeout_message}; " if timed_out else ""
            detail = f"output capture failed: {'; '.join(capture_failures)}; " if capture_failures else ""
            self.fail(
                f"{cause}child pid {process.pid} was not reaped within two "
                f"{GROUP_REAP_TIMEOUT_SECONDS}s waits after SIGKILL; abandoning it so "
                f"fixture cleanup stays bounded (STD-03 §R17/R22); {detail}stdout={stdout!r} stderr={stderr!r}"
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

    def test_runtime_macro_textual_and_cfg_scope(self):
        fwd, strf, alias, call = (
            self.RUNTIME_FORWARDER, self.RUNTIME_STRINGIFIER, self.RUNTIME_BASE_ALIAS, self.RUNTIME_EMIT_CALL,
        )
        nested = f"mod nested {{\n    {fwd}    emit!(pub fn local() {{}});\n}}\n"
        gated_strf = strf.replace("macro_rules!", "#[cfg(all())]\n    macro_rules!")
        self.check_runtime_macro_cases([
            ("private sibling forwarder", nested + strf + alias + call, False),
            ("active root forwarder", nested + fwd + call, True),
            ("macro_use module forwarder", f"#[macro_use]\nmod nested {{\n    {fwd}}}\n" + call, True),
            ("later stringifier shadows forwarder", fwd + strf + alias + call, False),
            ("cfg-disabled stringifier keeps forwarder", fwd + "#[cfg(any())]\n" + strf + call, True),
            *((f"cfg-disabled macro_use module ({gate.splitlines()[0]})",
               fwd + f"{gate}\nmod nested {{\n    {gated_strf}}}\n" + call, True)
              for gate in ("#[cfg(any())]\n#[macro_use]", "#[macro_use]\n#[cfg(any())]")),
            ("active macro_use module stringifier shadows forwarder",
             fwd + f"#[macro_use]\nmod nested {{\n    {strf}}}\n" + alias + call, False),
            *((f"inner cfg-disabled macro_use module ({gate})",
               fwd + f"#[macro_use]\nmod nested {{\n    {gate}\n    {gated_strf}}}\n" + call, True)
              for gate in ("#![cfg(any())]", "#![cfg_attr(all(), cfg(any()))]")),
            ("inner cfg-enabled macro_use module shadows forwarder",
             fwd + f"#[macro_use]\nmod nested {{\n    #![cfg(all())]\n    {strf}}}\n" + alias + call, False),
        ], both_delimiters=True)

        trailing_gates = (
            ("#[cfg(not(any()),)]", "#[cfg(any(),)]"),
            ("#[cfg(not(any(),))]", "#[cfg(not(all(),))]"),
            ("#[cfg(all(),)]", "#[cfg(any(),)]"),
            ("#[cfg(not(any(),),)]", "#[cfg(not(all(),),)]"),
            ("#[cfg_attr(all(), cfg(not(any()),))]", "#[cfg_attr(all(), cfg(any(),))]"),
            ("#[cfg_attr(all(), cfg(all(),),)]", "#[cfg_attr(all(), cfg(any(),),)]"),
        )
        self.check_runtime_macro_cases([
            *((f"disabled macro_use forwarder ({outer or inner})",
               strf + f"{outer}\n#[macro_use]\nmod dead {{ {inner}\n{fwd}}}\n" + alias + call, False)
              for outer, inner in (("#[cfg(any())]", ""), ("", "#![cfg(any())]"),
                                   ("", "#![cfg_attr(all(), cfg(any()))]"))),
            ("active macro_use forwarder", strf + f"#[macro_use]\nmod live {{\n{fwd}}}\n" + call, True),
            *((f"composed cfg module ({predicate})",
               fwd + f"#[cfg({predicate})]\n#[macro_use]\nmod nested {{\n{strf}}}\n"
               + ("" if rejected else alias) + call, rejected)
              for predicate, rejected in (("not(any())", False), ("not(all())", True))),
            *(entry for active_gate, disabled_gate in trailing_gates for entry in (
                (f"trailing comma active ({active_gate})",
                 fwd + f"{active_gate}\n#[macro_use]\nmod nested {{\n{strf}}}\n" + alias + call, False),
                (f"trailing comma disabled ({disabled_gate})",
                 fwd + f"{disabled_gate}\n#[macro_use]\nmod nested {{\n{strf}}}\n" + call, True),
            )),
        ])
        self.check_runtime_macro_cases([
            (f"inert cfg_attr stringifier ({index})", fwd + definition + alias + call, False)
            for index, definition in enumerate((
                "#[cfg_attr(any(), cfg(any()))]\n" + strf,
                "#[cfg_attr(any(), cfg(any()))]\n#[macro_use]\nmod nested {\n" + strf + "}\n",
                "#[cfg_attr(not(all()), cfg(any()))]\n" + strf,
                "#[cfg_attr(all(), cfg_attr(any(), cfg(any())))]\n" + strf,
                "#[cfg_attr(test, cfg_attr(not(all()), cfg(any())))]\n" + strf,
                "#[cfg_attr(all(), cfg_attr(any(), cfg(any())))]\n#[macro_use]\nmod nested {\n" + strf + "}\n",
            ))
        ], compile_both_modes=True)

    def test_runtime_macro_export_and_cfg_scope(self):
        exp, fwd, strf, alias = (
            self.RUNTIME_EXPORT, self.RUNTIME_FORWARDER, self.RUNTIME_STRINGIFIER, self.RUNTIME_BASE_ALIAS,
        )
        crate_call, self_call = "crate::" + self.RUNTIME_EMIT_CALL, "self::" + self.RUNTIME_EMIT_CALL
        quoted, active = f"const _: &str = stringify!({exp}{fwd});\n", exp + strf + alias
        self.check_runtime_macro_cases([
            ("exported forwarder in inline module", f"mod nested {{\n    {exp}    {fwd}}}\n" + crate_call, True),
            ("exported forwarder in macro_use module",
             f"#[macro_use]\nmod nested {{\n    {exp}    {fwd}}}\n" + self_call, True),
            ("exported root forwarder shadowed by textual stringifier", exp + fwd + strf + crate_call, True),
            ("qualified call to exported stringifier", fwd + active + crate_call, False),
            ("private sibling forwarder stays hidden", f"mod nested {{\n    {fwd}}}\n" + active + crate_call, False),
            ("quoted exported forwarder", quoted + active + self_call, False),
            *((f"disabled module exported forwarder ({gate})",
               f"{gate}\nmod dead {{\n    {exp}    {fwd}}}\n" + active + self_call, False)
              for gate in ("#[cfg(any())]", "#[cfg(not(all()))]", "#[cfg(any())]\npub",
                           "#[cfg(r#any())]", "#[cfg(r#not(r#all()))]", "#[r#cfg(any())]")),
            ("disabled exported forwarder item", f"#[cfg(any())]\n{exp}{fwd}" + active + self_call, False),
            ("active exported forwarder beside inert ones",
             quoted + f"#[cfg(any())]\nmod dead {{\n    {exp}    {fwd}}}\n"
             + f"mod live {{\n    {exp}    {fwd}}}\n" + self_call, True),
        ], both_delimiters=True)

        raw_export = "#[macro_export]\nmacro_rules! r#emit { ($item:item) => { $item }; }\n"
        deep_true, deep_false = "all(" * 1000 + "all()" + ")" * 1000, "all(" * 1000 + "any()" + ")" * 1000
        harmless, body = f"#[cfg({deep_true})]\nmod harmless {{}}\n", f"{{\n    {exp}    {fwd}}}\n"
        disabled = "".join(
            f"{outer}mod dead_{number} {body}"
            for number, outer in enumerate(("#[cfg(any(),)]\n", "#[cfg_attr(all(), cfg(any()))]\n",
                                            "#[cfg(not(all(),))]\n", "#[cfg(all(any(), test))]\n",
                                            "#[cfg(r#any())]\n", "#[r#cfg(any())]\n"))
        ) + "".join(
            f"mod inner_{number} {{\n    {gate}\n    {exp}    {fwd}}}\n"
            for number, gate in enumerate(("#![cfg(any())]", "#![cfg_attr(all(), cfg(any()))]",
                                           "#![cfg(any(),)]", "#![cfg(not(all()))]",
                                           "#![r#cfg(any())]", "#![r#cfg_attr(all(), cfg(any()))]"))
        )
        self.check_runtime_macro_cases([
            *((f"raw-named exported forwarder ({callee})",
               raw_export + f"{callee}({self.RUNTIME_BUILDER_ITEM});\npub mod stored;\n", True)
              for callee in ("crate::r#emit!", "crate::emit!", "self::r#emit!", "self::emit!")),
            ("deep cfg legal base import", harmless + "pub use crate::base as foundation;\npub mod stored;\n", False),
            ("deep cfg disabled exported forwarder",
             harmless + f"#[cfg({deep_false})]\nmod dead {{ {exp}{fwd}}}\n" + active + self_call, False),
            ("deep cfg active exported forwarder",
             harmless + f"#[cfg({deep_true})]\nmod live {{ {exp}{fwd}}}\n" + self_call, True),
            ("folded false cfg modules", disabled + active + self_call, False),
            ("control: build-dependent outer cfg module", f"#[cfg_attr(test, cfg(any()))]\nmod live {body}" + self_call, True),
            ("control: build-dependent inner cfg module",
             f"mod live {{\n    #![cfg(not(test))]\n    {exp}    {fwd}}}\n" + self_call, True),
            ("control: active exported forwarder beside folded false ones", disabled + f"mod live {body}" + self_call, True),
        ])

    def test_runtime_raw_named_textual_forwarder_survives_rename_and_shadowing(self):
        fwd = "macro_rules! r#emit { ($item:item) => { $item }; }\n"
        strf = "macro_rules! r#invoke { ($item:item) => { const _: &str = stringify!($item); }; }\n"
        call = "invoke!(pub use crate::builder as foundation;);\npub mod stored;\n"
        self.check_runtime_macro_cases([
            ("rename raw-named textual forwarder", fwd + "use emit as invoke;\n" + call, True),
            ("same-named raw textual stringifier shadows renamed forwarder",
             fwd + "use emit as invoke;\n" + strf + "pub use crate::base as foundation;\n" + call, False),
        ])

    def test_runtime_macro_qualified_and_bare_imports(self):
        exp, fwd, strf, alias = (
            self.RUNTIME_EXPORT, self.RUNTIME_FORWARDER, self.RUNTIME_STRINGIFIER, self.RUNTIME_BASE_ALIAS,
        )
        self_emit = "self::" + self.RUNTIME_EMIT_CALL
        self_fwd = f"self::forward!({self.RUNTIME_BUILDER_ITEM});\npub mod stored;\n"
        self.check_runtime_macro_cases([
            ("root-imported forwarder, self path", fwd + "pub(crate) use emit;\n" + self_emit, True),
            ("call before the import", fwd + self_emit + "pub(crate) use emit;\n", True),
            ("renamed import of forwarder", fwd + "pub(crate) use emit as forward;\n" + self_fwd, True),
            ("import of stringifier stays legal", strf + alias + "pub(crate) use emit;\n" + self_emit, False),
            ("stringifier shadows forwarder before import",
             fwd + strf + alias + "pub(crate) use emit;\n" + self_emit, False),
        ], both_delimiters=True)

        show_str = "macro_rules! show { ($item:item) => { const _: &str = stringify!($item); }; }\n"
        invoke_str = "macro_rules! invoke { ($item:item) => { const _: &str = stringify!($item); }; }\n"
        child_export = f"mod private {{ {exp}{fwd}}}\n"
        self_invoke = f"self::invoke!({self.RUNTIME_BUILDER_ITEM});\npub mod stored;\n"
        self_alias = f"self::alias!({self.RUNTIME_BUILDER_ITEM});\npub mod stored;\n"
        again_call = f"again!({self.RUNTIME_BUILDER_ITEM});\npub mod stored;\n"
        builder_check = "pub mod stored;\nimpl stored::Value { pub fn marker() {} }\nconst _: fn() = builder::Value::marker;\n"
        base_check = "pub mod stored;\nimpl stored::Value { pub fn base_marker() {} }\nconst _: fn() = base::Value::base_marker;\n"
        bare_call = f"emit!({self.RUNTIME_BUILDER_ITEM});\n"
        base_direct = "pub use crate::base as foundation;\n"
        disabled_calls = "".join(
            f"{gate}\n{path}!{opening}{self.RUNTIME_BUILDER_ITEM}{closing};\n"
            for gate in ("#[cfg(any())]", "#[cfg(not(all()))]", "#[cfg(any(),)]", "#[cfg(all(any()))]",
                         "#[cfg(r#any())]", "#[r#cfg(any())]", "#[cfg_attr(all(), cfg(any()))]")
            for path in ("alias", "self::alias", "crate::alias")
            for opening, closing in (("(", ")"), ("[", "]"))
        )
        self.check_runtime_macro_cases([
            ("disabled forwarder import shares stringifier alias",
             exp + fwd + exp + show_str + "#[cfg(any())] use emit as invoke;\nuse show as invoke;\n" + alias + self_invoke, False),
            ("active forwarder import keeps alias rejected", exp + fwd + "use emit as invoke;\n" + self_invoke, True),
            ("bare import of child exported forwarder (emit)", child_export + "use emit as invoke;\n" + self_invoke, True),
            ("bare import of child exported forwarder (crate::emit)", child_export + "use crate::emit as invoke;\n" + self_invoke, True),
            ("textual stringifier shadows exported forwarder",
             child_export + strf + "use emit as invoke;\n" + base_direct + self_invoke, False),
            ("child-module exported forwarder, bare call", child_export + bare_call + builder_check, True),
            ("later crate-root exported forwarder, bare call", bare_call + exp + fwd + builder_check, True),
            ("qualified-call control after textual stringifier",
             child_export + strf + f"self::emit!({self.RUNTIME_BUILDER_ITEM});\n" + builder_check, True),
            ("preceding textual stringifiers shadow exported forwarders",
             child_export + strf + "macro_rules! later_emit { ($item:item) => { const _: &str = stringify!($item); }; }\n"
             + base_direct + bare_call + f"later_emit!({self.RUNTIME_BUILDER_ITEM});\n"
             + "#[macro_export]\nmacro_rules! later_emit { ($item:item) => { $item }; }\n" + base_check, False),
            ("qualified import of stringifier",
             fwd + show_str + "use show as emit;\nuse self::emit as alias;\n" + base_direct + self_alias, False),
            ("qualified import of forwarder alias", fwd + "use emit as invoke;\nuse self::invoke as alias;\n" + self_alias, True),
            ("bare import sees textual stringifier",
             fwd + "use emit as invoke;\n" + invoke_str + "use invoke as again;\n" + base_direct + again_call
             + "impl stored::Value { pub fn base_marker() {} }\nconst _: fn() = base::Value::base_marker;\n", False),
            ("bare import before shadow sees forwarder", fwd + "use emit as invoke;\nuse invoke as again;\n" + invoke_str + again_call, True),
            ("qualified import bypasses textual shadow", fwd + "use emit as invoke;\n" + invoke_str + "use self::invoke as again;\n" + again_call, True),
            # Disabled invocation paths never expand [ORB-33334].
            ("disabled calls beside base alias", fwd + "use emit as alias;\n" + base_direct + disabled_calls + "pub mod stored;\n", False),
            ("build-dependent call keeps builder alias live", fwd + "use emit as alias;\n" + base_direct + "#[cfg(test)]\n" + self_alias, True),
            ("active qualified chain beside disabled calls", fwd + "use emit as invoke;\nuse self::invoke as alias;\n" + disabled_calls + self_alias, True),
        ])

    def test_runtime_macro_import_aliases_and_reexports(self):
        fwd, strf, alias = self.RUNTIME_FORWARDER, self.RUNTIME_STRINGIFIER, self.RUNTIME_BASE_ALIAS
        reexport = "    pub(crate) use emit;\n"
        self_alias = f"self::alias!({self.RUNTIME_BUILDER_ITEM});\npub mod stored;\n"
        fallback = "pub use crate::base as foundation;\n"
        module_cases = [
            entry
            for attribute in ("#[macro_use]\n", "")
            for tag, module in (("macro_use" if attribute else "plain", f"{attribute}mod macros {{\n"),)
            for entry in (
                (f"module re-exported forwarder ({tag})",
                 f"{module}    {fwd}{reexport}}}\nuse macros::emit;\nuse self::emit as alias;\n{self_alias}", True),
                *((f"qualified module path {path} ({tag})",
                   f"{module}    {fwd}{reexport}}}\nuse {path};\nuse self::emit as alias;\n{self_alias}", True)
                  for path in ("crate::macros::emit", "self::macros::emit")),
                (f"renamed module import ({tag})",
                 f"{module}    {fwd}{reexport}}}\nuse macros::emit as invoke;\nuse self::invoke as alias;\n{self_alias}", True),
                (f"control: module path is a stringifier ({tag})",
                 f"{fwd}{module}    {strf}{reexport}}}\nuse macros::emit;\nuse self::emit as alias;\n{fallback}{self_alias}", False),
            )
        ] + [(
            "import before the module declaration",
            f"use macros::emit;\nuse self::emit as alias;\nmod macros {{\n    {fwd}{reexport}}}\n{self_alias}", True,
        )]
        self.check_runtime_macro_cases(module_cases)

        # Bare and raw calls of renamed macro imports [ORB-33261].
        invoke_str = "macro_rules! invoke { ($item:item) => { const _: &str = stringify!($item); }; }\n"
        tail = f"({self.RUNTIME_BUILDER_ITEM});\npub mod stored;\n"
        self.check_runtime_macro_cases([
            *((case, fwd + imported + callee + tail, True) for case, imported, callee in (
                ("bare call of renamed import", "use emit as invoke;\n", "invoke!"),
                ("self call of renamed import", "use emit as invoke;\n", "self::invoke!"),
                ("raw import, self call", "use emit as r#invoke;\n", "self::r#invoke!"),
                ("raw import, plain self call", "use emit as r#invoke;\n", "self::invoke!"),
                ("plain import, raw self call", "use emit as invoke;\n", "self::r#invoke!"),
                ("raw import, bare call", "use emit as r#invoke;\n", "invoke!"),
                ("chained renamed import", "use emit as invoke;\nuse invoke as again;\n", "again!"),
            )),
            ("bare call before the import", fwd + "invoke!" + tail + "use emit as invoke;\n", True),
            ("bare stringifier shadows the import", fwd + "use emit as invoke;\n" + invoke_str + alias + "invoke!" + tail, False),
            ("raw bare stringifier shadows the import", fwd + "use emit as invoke;\n" + invoke_str + alias + "r#invoke!" + tail, False),
        ], both_delimiters=True)

    def test_runtime_test_only_same_named_module_keeps_builder_alias(self):
        source = (
            "pub mod builder { pub fn build() {} }\n#[cfg(test)]\npub mod assembly { pub fn build() {} }\n"
            "#[cfg(not(test))]\npub use crate::builder as assembly;\npub mod stored;\n"
        )
        with self.fixture_files(self.runtime, {"lib.rs": source, "stored/mod.rs": "pub use crate::assembly::build;\n"}):
            for mode, flags in (("production", ()), ("test", ("--test",))):
                self.assert_runtime_metadata_compiles(flags=flags, label=f"rustc fixture compile ({mode})")
            self.assert_guard_rejected((
                "stored/mod.rs:1:pub use crate::assembly::build;",
                "orbit-runtime stored must not name builder",
            ))

    def test_runtime_cfg_root_modules_and_builder_aliases(self):
        # Trailing commas, inner `#![cfg(...)]`, and inert/disabling `cfg_attr` [ORB-33172, ORB-33042].
        cases = (
            ("inner_cfg_test_keeps_builder_alias",
             "pub mod builder { pub fn build() {} }\n"
             "#[cfg(all(),)]\npub mod assembly { #![cfg(test)] pub fn build() {} }\n"
             "#[cfg(not(test))]\npub use crate::builder as assembly;\npub mod stored;\n",
             [("pub use crate::assembly::build;\n", True, True)]),
            ("always_active_inner_cfg_keeps_base_path",
             "pub mod base { pub struct Binding; }\npub mod builder { pub fn build() {} }\n"
             "#[cfg(all(),)]\npub mod assembly { #![cfg(all(),)] pub use crate::base::Binding; }\n"
             "pub use crate::builder::build as assembly;\npub mod stored;\n",
             [("pub use crate::assembly::Binding;\n", False, False)]),
            ("inert_cfg_attr_module_keeps_base_path_and_builder_value",
             "pub mod base { pub struct Binding; }\npub mod builder { pub fn build() {} }\n"
             "#[cfg_attr(any(), cfg(any()))]\npub mod assembly { pub use crate::base::Binding; }\n"
             "pub use crate::builder::build as assembly;\npub mod stored;\n",
             [("pub use crate::assembly::Binding;\n", False, False),
              ("pub fn call() { crate::assembly(); }\n", True, False)]),
            ("cfg_attr_disabled_module_keeps_builder_alias",
             "pub mod base { pub struct Binding; }\npub mod builder { pub struct Binding; }\n"
             "#[cfg(all())]\n#[cfg_attr(not(test), cfg(any()))]\npub mod assembly { pub use crate::base::Binding; }\n"
             "#[cfg(not(test))]\npub use crate::builder as assembly;\npub mod stored;\n",
             [("pub use crate::assembly::Binding;\n", True, False)]),
        )
        for name, source, probes in cases:
            with self.named_case(name):
                for row, rejected, exact in probes:
                    self.assert_runtime_compiles({"lib.rs": source, "stored/mod.rs": row})
                    if exact:
                        self.check_rejected_exact_rows(self.runtime, [("stored/mod.rs", row, 1)], shared={"lib.rs": source})
                    else:
                        self.check_rows([("stored/mod.rs", row)], rejected=rejected, shared={"lib.rs": source}, base=self.runtime)

    def test_runtime_always_active_module_keeps_base_path_beside_builder_alias(self):
        # `#[cfg(all())]` declares its module in every configuration [ORB-33008].
        source = (
            "pub mod base { pub struct Binding; }\npub mod builder { pub fn build() {} }\n"
            "#[cfg(all())]\npub mod assembly { pub use crate::base::Binding; }\n"
            "pub use crate::builder::build as assembly;\npub mod stored;\n"
        )
        self.assert_runtime_compiles({"lib.rs": source, "stored/mod.rs": "pub use crate::assembly::Binding;\n"})
        self.check_files({"lib.rs": source, "stored/mod.rs": "pub use crate::assembly::Binding;\n"},
                         rejected=False, base=self.runtime)
        self.check_rejected_exact_rows(self.runtime, [
            (f"{layer}/value_{index}.rs", path, 1)
            for index, (layer, path) in enumerate((
                ("base", "fn f() { crate::assembly(); }\n"),
                ("stored", "use crate::assembly;\n"),
                ("host", "use super::super::assembly;\n"),
            ))
        ], shared={"lib.rs": source})
        gated = (
            "pub mod builder { pub fn build() {} }\n#[cfg(test)]\n#[cfg(all())]\npub mod assembly { pub fn build() {} }\n"
            "#[cfg(not(test))]\npub use crate::builder as assembly;\npub mod stored;\n"
        )
        self.assert_runtime_compiles({"lib.rs": gated, "stored/mod.rs": "pub use crate::assembly::build;\n"})
        self.check_rows([("stored/mod.rs", "pub use crate::assembly::build;\n")],
                        rejected=True, shared={"lib.rs": gated}, base=self.runtime)

    def test_runtime_cfg_attr_disabled_stringifier_keeps_forwarder(self):
        self.check_runtime_macro_cases([
            (f"disabled stringifier ({gate})",
             self.RUNTIME_FORWARDER + gate + "\n" + self.RUNTIME_STRINGIFIER + self.RUNTIME_EMIT_CALL, True)
            for gate in ("#[cfg(all())]\n#[cfg_attr(all(), cfg(any()))]",
                         "#[cfg_attr(all(), cfg_attr(all(), cfg(any())))]",
                         "#[cfg_attr(not(test), cfg(any()))]")
        ])

    def test_runtime_fixture_compile_deadline_holds_through_the_cli(self):
        # Every rustc-launching fixture case shares the named compiler deadline,
        # cleans up scratch directories and process groups on timeout, and
        # rejects a missing or non-positive deadline through the CLI.
        script = Path(__file__).resolve()
        tree = ast.parse(script.read_text(encoding="utf-8"), filename=str(script))
        direct_rustc_launchers = [
            node.name
            for node in ast.walk(tree) if isinstance(node, ast.FunctionDef)
            for call in ast.walk(node)
            if isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute)
            and isinstance(call.func.value, ast.Name) and call.func.value.id == "subprocess"
            and call.func.attr in {"run", "Popen", "call", "check_call", "check_output"}
            and any(isinstance(sub, ast.Constant) and sub.value == "rustc" for sub in ast.walk(call))
        ]
        self.assertEqual(direct_rustc_launchers, ["compile_rustc_fixture"],
                         f"unexpected bare rustc launchers: {direct_rustc_launchers}")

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
            "log_fd = os.open(os.environ['SURVIVOR_LOG'], os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)\n"
            "signal.signal(signal.SIGTERM, lambda *_args: os.write(log_fd, b'term-survived\\n'))\n"
            "ready_fd = int(os.environ['READY_FD']); os.write(ready_fd, b'1'); os.close(ready_fd)\n"
            "time.sleep(30)\n"
        )
        fake.write_text(
            f"#!{sys.executable}\nimport os, signal, subprocess, sys, time\n"
            "mode = 'test' if '--test' in sys.argv else 'production'\n"
            "out_flag = '-o' if '-o' in sys.argv else '--out-dir'\n"
            "out = sys.argv[sys.argv.index(out_flag) + 1]\n"
            "out_dir = out if out_flag == '--out-dir' else os.path.dirname(out)\n"
            "with open(os.environ['FAKE_RUSTC_LOG'], 'a') as log:\n    log.write(f'{mode} {out_dir}\\n')\n"
            "if mode == os.environ['FAKE_RUSTC_STALL'] or os.environ['FAKE_RUSTC_STALL'] == 'all':\n"
            "    if os.environ.get('FAKE_RUSTC_SCENARIO') == 'redirected_term_survivor':\n"
            "        ready_read, ready_write = os.pipe()\n"
            "        descendant = subprocess.Popen(\n"
            "            [sys.executable, '-c', os.environ['FAKE_DESCENDANT_CODE']],\n"
            "            env=dict(os.environ, READY_FD=str(ready_write)), stdin=subprocess.DEVNULL,\n"
            "            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, pass_fds=(ready_write,))\n"
            "        os.close(ready_write); os.read(ready_read, 1); os.close(ready_read)\n"
            "        def on_term(*_args):\n"
            "            sys.stderr.write('leader-exited-on-term\\n'); sys.stderr.flush(); sys.exit(0)\n"
            "        signal.signal(signal.SIGTERM, on_term)\n"
            "        with open(os.environ['FAKE_RUSTC_PIDS'], 'a') as pids:\n"
            "            pids.write(f'{os.getpid()} {descendant.pid}\\n')\n"
            "        time.sleep(30); sys.exit(1)\n"
            "    sleeper = subprocess.Popen(['sleep', '30'])\n"
            "    with open(os.environ['FAKE_RUSTC_PIDS'], 'a') as pids:\n"
            "        pids.write(f'{os.getpid()} {sleeper.pid}\\n')\n"
            "    sleeper.wait(); sys.exit(1)\n"
        )
        fake.chmod(0o755)
        deadline = 1
        rustc_diag = f"rustc fixture compile timed out after {deadline}s"
        runtime_prod = f"runtime fixture compile (production) timed out after {deadline}s"
        cases = (
            ("test_runtime_always_active_module_keeps_base_path_beside_builder_alias",
             "production", "pipe_sleeper", ["production"], runtime_prod),
            ("test_runtime_always_active_module_keeps_base_path_beside_builder_alias",
             "production", "redirected_term_survivor", ["production"], f"{runtime_prod} (STD-03 §R17/R22)"),
            ("test_runtime_always_active_module_keeps_base_path_beside_builder_alias",
             "test", "pipe_sleeper", ["production", "test"],
             f"runtime fixture compile (test) timed out after {deadline}s"),
            ("test_runtime_cfg_attr_disabled_stringifier_keeps_forwarder",
             "all", "pipe_sleeper", ["production"] * 3, rustc_diag),
            ("test_runtime_builder_value_alias_does_not_shadow_module_path",
             "all", "pipe_sleeper", ["production"], rustc_diag),
            ("test_runtime_cfg_disabled_same_named_module_keeps_builder_alias_chain",
             "all", "pipe_sleeper", ["production"], rustc_diag),
            ("test_runtime_item_macro_root_alias", "all", "pipe_sleeper", ["production"] * 8, rustc_diag),
            ("test_runtime_test_only_same_named_module_keeps_builder_alias",
             "test", "pipe_sleeper", ["production", "test"],
             f"rustc fixture compile (test) timed out after {deadline}s"),
            ("test_parent_import_visibility_respects_lexical_scopes",
             "all", "pipe_sleeper", ["production"] * 3, rustc_diag),
        )

        def run_cli_case(index, entry):
            case, stalled, scenario, seen, expected_diag = entry
            self.assertTrue(hasattr(RelativeImportTests, case), case)
            log = self.root / f"fake-rustc-{index}.log"
            pids_file = self.root / f"fake-rustc-{index}.pids"
            survivor_log = self.root / f"fake-rustc-{index}.survivor.log"
            env = dict(
                self.env, PATH=f"{fake_bin}{os.pathsep}{os.environ.get('PATH', '')}",
                FAKE_RUSTC_LOG=str(log), FAKE_RUSTC_PIDS=str(pids_file),
                FAKE_RUSTC_STALL=stalled, FAKE_RUSTC_SCENARIO=scenario,
                FAKE_DESCENDANT_CODE=fake_descendant, SURVIVOR_LOG=str(survivor_log),
                **{RUSTC_TIMEOUT_ENV: str(deadline)},
            )
            result = subprocess.run(
                [sys.executable, str(script), f"RelativeImportTests.{case}"],
                env=env, capture_output=True, text=True, timeout=120,
            )
            return case, stalled, scenario, seen, expected_diag, log, pids_file, survivor_log, result

        with ThreadPoolExecutor(max_workers=4) as pool:
            outcomes = list(pool.map(lambda pair: run_cli_case(*pair), enumerate(cases)))
        for case, stalled, scenario, seen, expected_diag, log, pids_file, survivor_log, result in outcomes:
            with self.subTest(case=case, stalled=stalled, scenario=scenario):
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn(expected_diag, result.stderr)
                if scenario == "redirected_term_survivor":
                    self.assertIn("leader-exited-on-term", result.stderr)
                    self.assertEqual(survivor_log.read_text().splitlines(), ["term-survived"])
                launches = [line.split(" ", 1) for line in log.read_text().splitlines()]
                self.assertEqual([mode for mode, _ in launches], seen)
                self.assertTrue(all(not Path(directory).exists() for _, directory in launches), launches)
                for pid in map(int, pids_file.read_text().split()):
                    self.assert_cannot_execute(pid)

    def test_guard_deadline_holds_through_the_cli(self):
        case = "test_runtime_raw_named_textual_forwarder_survives_rename_and_shadowing"
        fake_bin = self.root / "fake-bash-bin"
        fake_bin.mkdir()
        fake = fake_bin / "bash"
        fake.write_text(
            '#!/bin/bash\nsleep 30 &\nchild=$!\necho "$$ $child" > "$FAKE_GUARD_PIDS"\n'
            'trap \'wait "$child"; exit 1\' TERM\nwait "$child"\n'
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
        # RuntimeHost owns the contracts below dispatch; shared orbit-types paths remain legal.
        self.check_edge_rule(
            "engine_context_dispatch_contract", base=self.engine,
            rejected=[
                (relative, source + "\n")
                for relative in ("context/hosts/runtime_host/probe.rs",
                                 "context/hosts/null_host/defaults/probe.rs", "context/tests/probe.rs")
                for source in (
                    "use crate::activity_job::DispatchError;",
                    "use crate::{context::RuntimeHost, activity_job::{DispatchError}};",
                    "fn probe() { crate::activity_job::dispatch_v2_activity(); }",
                    f"use {'super::' * len(Path(relative).parts)}{{activity_job::DispatchError}};",
                )
            ],
            rejected_exact=self.exact_for("context/dispatch_contract.rs", (
                "use crate::context::RuntimeHost;",
                "use crate::{context::{RuntimeHost}};",
                "fn probe() { crate::activity_job::dispatch_v2_activity(); }",
            )),
            accepted=[("context/hosts/probe.rs",
                       "use crate::context::dispatch_contract::DispatchError;\n"
                       "use orbit_types::workflow::activity_job::Provider;\n"
                       '// crate::activity_job is above the port.\nconst NOTE: &str = "crate::activity_job::DispatchError";\n')],
            accepted_files={
                "context/dispatch_contract.rs":
                    "use std::path::PathBuf;\nuse orbit_common::OrbitError;\n"
                    "use orbit_types::workflow::activity_job::Provider;\n"
                    "use serde_json::Value;\nuse thiserror::Error;\n",
            },
        )

    def test_vcs_checks_dependency_direction(self):
        # Shared classifier must not reach back into landing; consumers must not go through landing.
        consumers = (("delivery", "super::super::"), ("delivery/base", "super::super::super::"),
                     ("candidate/claim", "super::super::super::"))
        landing_checks = (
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
        self.check_edge_rule(
            "vcs_checks_direction", base=self.vcs,
            rejected=[
                self.rows_for("checks/probe.rs", (
                    "use super::super::delivery::landing::Probe;",
                    "use crate::executor::automation::vcs::{delivery::landing::Probe};",
                    "use super::super::{git::Probe, delivery::landing::{Other}};",
                )),
                [(f"{consumer}/probe.rs", source.replace("super::super::", parent) + "\n")
                 for consumer, parent in consumers for source in landing_checks],
            ],
            rejected_exact=[
                ("checks/jobs.rs", "use super::recovery::FailedJob;\n", 1),
                ("checks/head.rs", "use super::rerun::RerunPlanRequest;\n", 1),
                ("checks/rerun/conclusion.rs", "use super::send::admit_rerun;\n", 1),
            ],
            accepted=[
                ("checks/probe.rs", "use super::super::pr::Probe;\n"
                 '// landing::checks is the retired path.\nconst EVIDENCE: &str = "the landing waits";\n'),
                ("delivery/probe.rs", "use super::super::checks::Probe;\n"
                 "use super::super::delivery::landing as l;\nuse l::Probe as Other;\n"),
                ("candidate/claim/probe.rs", "use super::super::super::checks::Probe;\n"
                 "use super::super::super::pr as p;\nuse p::Probe as Other;\n"),
            ],
            accepted_files={"checks/jobs.rs": "use super::failure::FailedJob;\n"},
        )

    def test_vcs_pr_dependency_direction(self):
        # PR may use operations and worktree may use Git; discover directory and single-file siblings.
        above = (
            "use super::delivery::Probe;", "use super::checks::Probe;",
            "use super::delivery::landing::Probe;", "use super::base::Probe;",
            "use super::push::Probe;", "use super::claim::Probe;",
            "use super::candidate::Probe;", "use super::{delivery::Probe};",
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
            "use super::super::*;", "use super::super::new_leaf::Probe;",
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
            "use super::super::*;", "use super::super::new_leaf::Probe;",
            "fn probe() { crate::executor::automation::vcs::new_subject::read(); }",
        )
        named_delivery = (
            "use super::delivery::Probe;", "use super::super::delivery::Probe;",
            "use super::{delivery::Probe};",
            "fn probe() { crate::executor::automation::vcs::delivery::Probe; }",
            "use super::delivery as renamed;\nfn probe() { renamed::read(); }",
        )
        per_file_rejected = (
            ("validation/command/probe.rs", ("use super::super::baseline::KnownRed;",
             "use crate::{validation::verify_base_failure};", "use super::super::run_host_sandbox_test;")),
            ("validation/evidence/probe.rs", ("use super::super::command as run;",
             "use crate::executor::automation::vcs::validation::{baseline as base};",
             "use crate::validation::CommandPort;", "use super::super::CommandPort as Port;", "use super::super::*;")),
            ("validation/probe.rs", ("use super::super::worktree::Checkout;",
             "use crate::{pr::Reader, git::Reader as Git};", "use crate::review_gate as gate;")),
            ("worktree/probe.rs", ("use crate::validation::CommandPort;",)),
            ("pr/probe.rs", ("use crate::git::Reader;", "use super::super::review::Gate;")),
            ("review/probe.rs", (
                "use super::super::delivery::Probe;", "use super::super::git::LocalReader;",
                "use crate::context as host;", "use crate::pr::{Reader as Forge, PullRequestStatus};",
                "use crate::validation::CommandPort;", "use crate::executor::automation::review as action;",
                "use std::{fs as disk, time::Instant};",
                "fn decide(query: impl Fn() -> bool) -> bool { query() }",
                "use super::super::pr::*;", "use super::super::candidate::push_batch_changes;",
                "use crate::run_review_skip_guard;",
            )),
            ("candidate/checkout.rs", (
                "use crate::executor::automation::vcs::deferred_sandbox::Probe;",
                "use crate::review_gate as gate;", "use super::super::review::Gate;",
                "use crate::review_skip_decision as skip;", "use super::super::delivery::base::chase;",
                "use super::super::*;", "use crate::landing_wait_gate_cleared as cleared;",
            )),
            ("candidate/claim/probe.rs", ("use super::super::super::delivery::Probe;",)),
            ("candidate/validate.rs", ("use super::super::delivery::landing::Probe;",)),
            ("candidate/freshness/probe.rs", ("use crate::executor::automation::vcs as root;\nuse root::delivery::Probe;",)),
            ("delivery/probe.rs", (
                "use super::super::git::Probe;", "use crate::git::Reader;",
                "use crate::executor::automation::vcs as root;\nuse root::git::Probe;",
                "fn probe() { crate::executor::automation::vcs::git::read(); }",
                "use crate::validation::CommandPort;",
            )),
            ("delivery/landing/probe.rs", ("use super::super::super::{worktree, git::{Probe as Tool}};",)),
            ("delivery/base/probe.rs", ("use super::super::super::git::Probe;",)),
            ("delivery/failure/probe.rs", ("use super::super::super::git::Probe;",)),
            ("delivery/complete/probe.rs", ("use super::super::super::validation::Probe;",)),
        )
        self.check_rows(
            self.rows_for("pr/probe.rs", above)
            + [(f"{subject}/probe.rs", source + "\n") for subject in ("worktree", "validation") for source in outside_worktree]
            + [(relative, source + "\n") for relative, sources in per_file_rejected for source in sources]
            + [(f"validation/{layer}/probe.rs", f"use super::super::{peer}::Probe;\n")
               for layer in ("evidence", "command", "baseline")
               for peer in ("adapter", "flaky", "host", "judgment", "log", "scope", "scratch_target")]
            + [(consumer, source + "\n")
               for consumer in ("checks/probe.rs", "candidate/resume/probe.rs") for source in named_delivery],
            rejected=True, base=self.vcs, shared={
                "validation/mod.rs": (
                    "mod adapter; mod flaky; mod host; mod judgment; mod log; mod scope; mod scratch_target;\n"
                    "pub use command::{CommandPort, CommandRequest};\npub use host::run_host_sandbox_test;\n"
                ),
                "new_leaf.rs": "pub struct Probe;\n",
                "new_subject/mod.rs": "pub fn read() {}\n",
            },
        )
        self.check_rejected_exact_rows(self.vcs, [
            row for relative in ("candidate/publication.rs", "candidate/claim/published.rs")
            for row in self.exact_for(relative, named_delivery)
        ])
        self.check_rows([
            ("pr/probe.rs",
             "use super::super::operations;\nuse super::answer::PullRequestStatus;\n"
             "use crate::executor::automation::vcs::{pr::Reader, operations::Key};\n"
             "use orbit_types::workflow::handoff::LandingRefusalReason;\n"
             "fn keep(base: &str) { let pr = 1; let checks = Vec::new(); let _ = (pr, checks, base); }\n"
             'const NOTE: &str = "delivery::checks landing base push claim";\n'
             "// crate::executor::automation::vcs::git::read\n"
             "pub(in crate::executor::automation::vcs::pr) fn previous_candidate_sha() {}\n"),
            ("validation/baseline/probe.rs", "use super::super::command::Command;\n"),
            ("review/probe.rs",
             "use super::super::candidate::{Revision, ValidationRecord};\n"
             "use crate::executor::automation::vcs::pr::answer::PullRequestStatus;\n"
             "use super::super::validation::BaseFailureVerdict;\n// std::time::Instant, crate::HostEnvironment\n"),
            ("validation/baseline/probe.rs",
             "use crate::executor::automation::vcs::validation::command::Command;\n"
             "pub(in crate::executor::automation::vcs::validation) fn choose() {}\n"),
            ("validation/command/probe.rs", "use super::super::evidence::CommandEvidence;\n"),
            ("validation/probe.rs", "use super::super::git::Reader;\nuse crate::git::Reader as Git;\n"),
            ("worktree/probe.rs",
             "use super::cleanup::remove;\nuse super::super::git as local;\n"
             "use crate::executor::automation::vcs::{git::Reader, worktree::cleanup};\n"
             "use orbit_types::workflow::handoff::LandingRefusalReason;\n"
             "fn keep() { local::read(); cleanup::remove(); }\n"
             '// crate::executor::automation::vcs::delivery::publish\nconst NOTE: &str = "vcs::pr::Reader";\n'),
            ("checks/probe.rs",
             'use super::super::pr::PullRequestStatus;\nfn keep(pr: u64) { let _ = pr; }\nconst KEY: &str = "pr";\n'),
            ("delivery/probe.rs",
             "use super::super::{candidate::BaseMerge, worktree::head_commit};\n"
             '// crate::executor::automation::vcs::git::read\nconst NOTE: &str = "vcs::git validation";\n'),
            ("candidate/claim/probe.rs", "use super::delivery::repository;\n"),
            ("candidate/resume/probe.rs",
             "use super::super::super::pr::identity::mismatches;\nuse super::super::super::pr::PullRequestStatus;\n"
             'fn keep(pr: u64) { let _ = (pr, mismatches, PullRequestStatus); }\nconst KEY: &str = "pr";\n'),
        ], rejected=False, base=self.vcs)
        self.check_files({
            "candidate/publication.rs": "use super::super::pr::Reader;\n",
            "candidate/claim/published.rs": "use super::super::super::pr::PullRequestStatus;\n",
        }, rejected=False, base=self.vcs)

    # What each VCS subject may use of the others, as in docs/design/vcs-domain/2_design.md.
    VCS_ALLOWED = {
        "git": "", "operations": "git", "worktree": "git", "commit": "git", "validation": "git",
        "pr": "operations", "checks": "git operations pr validation",
        "candidate": "git operations pr worktree validation commit checks",
        "review": "candidate validation pr",
        "delivery": "candidate review pr worktree commit checks operations",
    }

    def check_reported_under(self, base, files, rows):
        """Run the guard once; each row's line must be listed under that row's message."""
        result = self.assert_guard_rejected(files=files, base=base)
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
        path = "crate::executor::automation::vcs"
        subjects = tuple(self.VCS_ALLOWED)
        self.assertEqual(set(subjects), set(dependency_guard_fixture.VCS_SUBJECTS))
        facades = {
            "mod.rs": "pub fn root_item() {}\n" + "".join(f"pub use {subject}::{subject}_item;\n" for subject in subjects),
            "../mod.rs": "".join(f"pub use vcs::{{{subject}_item as {subject}_action}};\n" for subject in subjects),
            "../../../lib.rs": "".join(
                f"pub use executor::automation::vcs::{subject}_item as {subject}_root;\n" for subject in subjects
            ) + "pub mod git {\n    pub use crate::executor::automation::vcs::git::*;\n"
                "    pub use crate::executor::automation::vcs::operations_item;\n}\n",
        }
        globs = ("use super::super::*;", "use super::super::super::*;", f"use {path}::*;",
                 "use crate::executor::automation::*;", "use crate::executor::*;",
                 "use crate::executor::automation as actions;\nuse actions::*;", "use crate::*;")

        def shapes(used):
            return (
                f"use super::super::{used}::Probe;", f"use {path}::{used} as renamed;",
                f"use crate::executor::automation::{{vcs::{{{used}::{{Probe as Tool}}}}}};",
                f"fn probe() {{ {path}::{used}::read(); }}", f"use {path}::{used}_item;",
                f"use super::super::{{{used}_item as renamed}};", f"fn probe() {{ {path}::{used}_item(); }}",
                f"use crate::executor::automation::{used}_action;",
                f"use crate::{{{used}_root as renamed}};", f"fn probe() {{ crate::{used}_root(); }}",
            )

        files, rows, accepted = dict(facades), {}, dict(facades)
        source_root = SCRIPTS.parents[1] / dependency_guard_fixture.VCS
        for subject, allowed_str in self.VCS_ALLOWED.items():
            allowed = allowed_str.split()
            places = rows[f"orbit-engine vcs {subject} may depend only on "
                          f"{' '.join(allowed) or 'nothing'} among VCS siblings"] = []
            refused = [src for other in subjects if other not in (subject, *allowed) for src in shapes(other)]
            refused += [f"use super::super::{entry}::Probe;" for entry in dependency_guard_fixture.VCS_ENTRY_POINTS]
            refused += [f"use {path}::root_item;", *globs]
            if "operations" not in (subject, *allowed):
                refused += ["use crate::git::operations_item;", "use crate::git::*;"]
            files[f"{subject}/refused.rs"] = "\n".join(refused) + "\n"
            line = 0
            for src in refused:
                line += src.count("\n") + 1
                places.append((f"{subject}/refused.rs", line))
            accepted[f"{subject}/allowed.rs"] = "\n".join(
                [src for other in (subject, *allowed) for src in shapes(other)]
                + (["use crate::git::*;"] if {"git", "operations"} <= set(allowed) else [])
                + [f"// {path}::delivery::Probe", 'const NOTE: &str = "vcs::review_gate";']
            ) + "\n"
            upper = "review_gate" if subject == "delivery" else "delivery"
            for directory in sorted((source_root / subject).rglob("*/")):
                relative = directory.relative_to(source_root)
                if "tests" not in relative.parts:
                    files[f"{relative}/moved.rs"] = f"use {path}::{upper}::Probe;\n"
                    places.append((f"{relative}/moved.rs", 1))
        self.check_reported_under(self.vcs, files, rows)
        self.check_files(accepted, rejected=False, base=self.vcs)

    def test_recovery_callbacks_start_no_run(self):
        host = "adapter/engine_host/runtime_host"
        host_mod = host.replace("/", "::")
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
            "use crate::app::run::start_task_pr_auto_fix;", "use crate::app::run::submit_v2_run;",
            "use crate::app::run::{execute_pipeline_run_worker};",
            "fn probe() { crate::app::run::wake_parked_job_runs(); }",
            "use crate::app::run::*;", "use crate::app::*;", "use crate::*;",
            f"use crate::{host_mod}::claims::insert_job_run;",
            f"use crate::{host_mod}::claims::*;", f"use crate::{host_mod}::*;",
        )
        accepted = (
            "use crate::app::run::{ResumePlan, admit_run_final_recovery, ensure_run_not_terminal};\n"
            "use crate::app::run;\nfn submit_resume_run() { run::apply_run_final_recovery(); }\n"
            f"use crate::{host_mod}::claims::get_job_run;\n// crate::app::run::submit_resume_run starts a run.\n"
        )
        callbacks = ("host/recovery", "activity_tools", "auto_task", "checkpoints", "crew",
                     "invocation", "recovery", "recovery_evidence")
        self.check_reported_under(
            self.core,
            {**exports, **{f"{host}/{name}.rs": "\n".join(refused) + "\n" for name in callbacks}},
            {f"orbit-core recovery callback {name} must not start a run":
             [(f"{host}/{name}.rs", line + 1) for line in range(len(refused))] for name in callbacks},
        )
        self.check_files({**exports, **{f"{host}/{name}.rs": accepted for name in callbacks}},
                         rejected=False, base=self.core)

    def test_missing_scan_paths_fail_closed(self):
        # Missing ripgrep roots, single-file roots, and helper-only roots must fail closed.
        for path, expect_diag in (
            (self.config / "alias.rs", False), (self.config / "registry", False),
            (self.unit / "tag_instruction.rs", True), (self.core / "app/routine", True),
            (self.core / "runtime", True), (self.core / "app/task", False),
            (self.core / "migrate", False), (self.core / "app/automation", False),
            (self.core / "app/host", False), (self.core / "app/doctor", False),
        ):
            with self.subTest(path=str(path.relative_to(self.root))):
                self.assert_missing_path_fails_closed(path, expect_missing_diag=expect_diag)

    def test_failed_workspace_dependency_listing_does_not_pass(self):
        cargo = self.root / "bin" / "cargo"
        cargo.write_text(
            '#!/bin/sh\ncount_file="$GUARD_TEST_CARGO_COUNT"\ncount=0\n'
            'if [ -f "$count_file" ]; then count=$(cat "$count_file"); fi\n'
            'count=$((count + 1))\nprintf \'%s\\n\' "$count" > "$count_file"\n'
            'if [ "$count" -ge 2 ]; then echo "metadata unavailable" >&2; exit 1; fi\n'
            'exec cat "$GUARD_TEST_METADATA"\n'
        )
        cargo.chmod(0o755)
        result = self.assert_guard_rejected(
            ("workspace dependency listing failed",),
            env=dict(self.env, GUARD_TEST_CARGO_COUNT=str(self.root / "cargo-count")),
            returncode=None, check_stderr_empty=False,
        )
        self.assertNotIn("dependency direction guard passed", result.stdout)

    def run_guard(self, env=None, shell="bash", guard=None):
        """Run the public guard script once over the case's fixture tree."""
        with GUARD_RUNS_LOCK:
            GUARD_RUNS[0] += 1
        command = [shell, str(guard or self.guard)]
        deadline = self.guard_deadline_seconds or GUARD_TIMEOUT_SECONDS
        with _fixture_process(command, env=env or self.env) as process:
            return self._supervise_group(
                process, command, timeout_seconds=deadline,
                timeout_message=f"dependency guard timed out after {deadline}s",
            )

    def defer_batch(self, kind, *details):
        """Hand a batch to the deferred run instead of running the guard now."""
        if DEFERRED is None:
            return False
        sequence = getattr(self, "batch_sequence", 0)
        self.batch_sequence = sequence + 1
        label = getattr(self, "_case_label", None)
        test_name = f"{self.id()}[{label}]" if label else self.id()
        batch = (batches.AcceptedBatch if kind == "accepted" else batches.RejectedBatch)(
            test_name, sequence, *details)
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
            problems += [f"reported {relative}" for relative in files if f"{self.root / relative}:" in result.stdout]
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
        """Run the batches the other cases deferred, grouped into few guard runs."""
        if DEFERRED is None:
            self.fail("deferred batch collector requires the default concurrent runner")
        deferred = DEFERRED
        for files, members in batches.pack_accepted(deferred["accepted"]):
            problems = self.accepted_problems(files)
            if not problems:
                continue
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
                self.fail(f"rejected rows reported alone but not in the shared runs: {[row.source for row in batch.rows]}")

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
                str(self.relative_path(base, relative)): source for relative, source in files.items()}):
            return
        if rejected:
            self.assert_guard_rejected(files=files, base=base)
        else:
            result = self.assert_guard_ok(files=files, base=base)
            for relative in files:
                self.assertNotIn(f"{base / relative}:", result.stdout)

    def check_rejected_exact_rows(self, base, rows, shared=None, rg_single_file=False, shell="bash"):
        """Assert a diagnostic for each exact-path snippet at its own line."""
        files, next_line, diagnostics = dict(shared or {}), {}, []
        for relative, source, line in rows:
            self.assertNotIn(relative, shared or {})
            start = next_line.get(relative, 1)
            self.assertTrue(source.endswith("\n"), source)
            files[relative] = files.get(relative, "") + source
            next_line[relative] = start + source.count("\n")
            diagnostics.append((relative, start + line - 1, source.splitlines()[line - 1]))
        if rg_single_file:
            self.assertEqual(len(next_line), 1)
        result = self.assert_guard_rejected(files=files, base=base, shell=shell)
        output = set(result.stdout.splitlines())
        for relative, line, source in diagnostics:
            with self.subTest(path=relative, line=line, source=source):
                location = f"{line}" if rg_single_file else f"{base / relative}:{line}"
                self.assertIn(f"{location}:{source}", output, result.stdout)

    def check_rows(self, rows, rejected, shared=None, base=None):
        """Run the guard once over independent `(relative, source)` rows."""
        base = base or self.unit
        deferred = DEFERRED is not None
        tag = self.deferred_tag() if deferred else ""
        paths = {}
        for index, (relative, source) in enumerate(rows):
            path = Path(os.path.normpath(base / relative))
            if path.name != "mod.rs":
                path = path.with_name(f"{path.stem}_row{tag}{index}.rs")
            self.assertNotIn(path, paths, relative)
            paths[path] = (relative, source)
        written = [Path(os.path.normpath(base / relative)) for relative in shared or {}]
        shared_files = {str(path.relative_to(self.root)): source
                        for path, source in zip(written, (shared or {}).values())}
        if deferred:
            if rejected:
                self.defer_batch("rejected", tuple(
                    batches.Row(str(path.relative_to(self.root)), source, path.name == "mod.rs")
                    for path, (_, source) in paths.items()), shared_files)
            else:
                self.defer_batch("accepted", {
                    **shared_files, **{str(path.relative_to(self.root)): source for path, (_, source) in paths.items()}})
            return
        files = {**shared_files, **{str(path.relative_to(self.root)): source for path, (_, source) in paths.items()}}
        result = self.assert_guard_rejected(files=files, base=self.root) if rejected else self.assert_guard_ok(files=files, base=self.root)
        for path, row in paths.items():
            with self.subTest(row=row):
                if rejected:
                    self.assertIn(f"{path}:", result.stdout)
                else:
                    self.assertNotIn(f"{path}:", result.stdout)

    def test_core_app_port_and_layer_direction(self):
        # Host, doctor, update, exec, task, distributed, automation, tag_instruction,
        # crew_pool, resident and agent direction rules in orbit-core.
        rules = (
            ("host_and_doctor_browser_kit", None, [
                ("../app/host/probe.rs", "use crate::bootstrap::browser_kit::KitLayout;\n"),
                ("../app/doctor/probe.rs", "use crate::bootstrap::{\n    browser_kit::KitLayout,\n};\n"),
                ("../app/host/nested/mod.rs", "use super::super::super::bootstrap::browser_kit::KitLayout;\n"),
            ], (), [
                ("../app/host/kit.rs", "use orbit_exec::browser_kit::{KitLayout, PLAYWRIGHT_VERSION};\n"),
                ("../app/host/sandbox.rs", "use crate::bootstrap::linux_sandbox_host::BwrapSource;\n"),
                ("../app/doctor/note.rs", "// crate::bootstrap::browser_kit was the old path.\n"),
            ], None),
            ("doctor_no_composition", None, [
                ("../app/doctor/store_opener_probe.rs", "fn open() {\n    let _ = crate::composition::store_opener();\n}\n"),
                ("../app/doctor/store_opener/nested/mod.rs", "use crate::composition::store_opener;\n"),
            ], (), [("../app/doctor/store_opener_note.rs", "use crate::Core;\n")], None),
            ("update_authority_ledger", None, self.rows_for("../app/update/admission.rs", (
                "let fenced = crate::composition::layout_migration_fenced_authorities(a, b, c);",
                "let _ = crate::adapter::foo::bar();",
                "let _ = super::super::super::adapter::foo::bar();",
                "let _ = crate::bootstrap::foo::bar();",
            )), (), [("../app/update/admission.rs",
                      "let fenced = crate::unit::authority_ledger::layout_migration_fenced_authorities(a, b, c);\n")], None),
            ("exec_audit_settlement_without_adapter", None,
             [("../app/exec/audit/scope.rs", "use crate::adapter::command::take_tool_audit_recorded;\n")], (),
             [("../app/exec/audit/scope.rs", "use crate::app::exec::take_tool_audit_recorded;\n")], None),
            ("task_codebase_port", None, [
                [("../app/task/blocked_recovery/readout.rs", "use crate::app::codebase::{BlockCause, classify_block};\n")],
                [("../app/task/probe.rs", "use crate::app::{\n    codebase::Probe,\n};\n")],
                [("../app/task/probe/mod.rs", "use super::super::super::app::codebase::Probe;\n"),
                 ("../app/task/blocked_recovery/probe.rs", "use super::super::super::super::app::{codebase::Probe};\n")],
            ], (), (), {
                "../app/task/mod.rs": "pub(crate) trait TaskCodebasePort { fn record_landed_probe(&self); }\n",
                "../app/task/resolves.rs":
                    "impl OrbitRuntime { pub(crate) fn drive_task(&self) {\n"
                    "    crate::app::port::TaskCodebase { rt: self }.record_landed_probe();\n} }\n",
                "../app/codebase/diff_stat.rs": "impl TaskCodebasePort for TaskPort<'_> { fn record_landed_probe(&self) {} }\n",
                "../app/codebase/fact/block_cause.rs":
                    "use crate::unit::distributed::LeafSettlement;\npub(crate) use crate::app::task::classify_block;\n",
            }),
            ("task_resident_port", None, [
                ("../app/task/update/field.rs", "use crate::app::resident;\n"),
                ("../app/task/probe.rs", "use crate::{app::{resident::Probe}};\n"),
                ("../app/task/probe/mod.rs", "use super::super::super::app::resident::Probe;\n"),
                ("../app/task/update/probe.rs", "use super::super::super::super::{app::resident::Probe};\n"),
                ("../app/task/decision/answering.rs",
                 "fn drive_task(rt: &OrbitRuntime) { crate::app::resident::apply_resident_grant_answer(rt); }\n"),
                ("../app/task/update/locked.rs",
                 "use crate::app;\nfn drive_task(rt: &OrbitRuntime) { app::resident::validate_resident_comment_write(rt); }\n"),
            ], (), (), {
                "../app/task/port/resident_port.rs": "pub(crate) trait TaskResidentPort { fn admit_locked_resident_comment(&self); }\n",
                "../app/task/update/locked.rs":
                    "use crate::app::port::TaskResident;\nuse crate::app::task::TaskResidentPort;\n"
                    "fn drive_task(rt: &OrbitRuntime) { TaskResident(rt).admit_locked_resident_comment(); }\n",
                "../app/resident/comment.rs":
                    "use crate::app::task::TaskUpdateParams;\npub(super) fn validate_resident_comment_write(rt: &OrbitRuntime) {}\n",
                "../app/resident/task_port.rs":
                    "use crate::app::task::TaskResidentPort;\nimpl TaskResidentPort for TaskPort<'_> {\n"
                    "    fn admit_locked_resident_comment(&self) { super::comment::validate_resident_comment_write(self.0); }\n}\n",
            }),
            ("task_notice_port", None, [
                [("../app/task/resolves.rs", "use crate::app::notice::Probe;\n"),
                 ("../app/task/probe.rs", "use crate::app::{\n    notice::Probe,\n};\n"),
                 ("../app/task/probe_search.rs", "use crate::app::search::Probe;\n"),
                 ("../app/task/probe_agent.rs", "use crate::app::{ /* note */ agent::Probe };\n"),
                 ("../app/task/probe/mod.rs", "use super::super::super::app::notice::Probe;\n"),
                 ("../app/task/resolves.rs", "use super::super::super::app::notice::Probe;\n"),
                 ("../app/task/alias.rs", "use crate::app as a;\nfn f() { a::notice::close(); }\n")],
                [("../app/notice/probe.rs", "use crate::adapter::Probe;\n"),
                 ("../app/search/probe.rs", "use crate::bootstrap::Probe;\n")],
            ], (), (), {
                "../app/task/port/notice_port.rs": "pub(crate) trait TaskNoticePort { fn close_linked_notices_for_done_transition(&self); }\n",
                "../app/task/resolves.rs":
                    "use crate::app::task::TaskNoticePort;\nimpl OrbitRuntime { pub(crate) fn drive_task(&self) {\n"
                    "    crate::app::port::TaskNotice(self).close_linked_notices_for_done_transition();\n} }\n",
                "../app/port.rs": "pub(crate) use super::notice::TaskPort as TaskNotice;\n",
                "../app/notice/close.rs":
                    "pub(crate) struct TaskPort<'a>(pub(crate) &'a OrbitRuntime);\n"
                    "impl TaskNoticePort for TaskPort<'_> { fn close_linked_notices_for_done_transition(&self) {} }\n",
                "../app/notice/authority.rs": "use crate::app::task::TaskRecords;\n",
            }),
            ("task_cannot_reach_app_agent", None, [
                [("../app/task/decision/answering.rs", "use crate::app::agent::Probe;\n")],
                [("../app/task/probe.rs", "use crate::app::{\n    agent::Probe,\n};\n")],
                [("../app/task/probe/mod.rs", "use super::super::super::app::agent::Probe;\n"),
                 ("../app/task/decision/probe.rs", "use super::super::super::super::app::{agent::Probe};\n")],
            ], (), (), None),
            ("distributed_experiment_port", None, [
                ("../unit/distributed/serve/admission.rs", "fn admit(rt: &OrbitRuntime) { crate::app::experiment::capture(rt); }\n"),
                ("../unit/distributed/serve/admission.rs", "use crate::app::{experiment::Probe};\n"),
                ("../unit/distributed/worker.rs", "use super::super::super::app::experiment::Probe;\n"),
                ("../unit/distributed/worker.rs", "use super::super::super::{app::experiment::Probe};\n"),
                ("../unit/distributed/serve/admission.rs", "use super::super::super::super::app::{experiment::Probe};\n"),
            ], (), (), {
                "../unit/distributed/experiment_port.rs": "pub(crate) trait DistributedExperimentPort { fn capture_pull_experiments(&self); }\n",
                "../app/experiment/distributed_port.rs":
                    "impl DistributedExperimentPort for DistributedPort<'_> { fn capture_pull_experiments(&self) { super::capture(self.0); } }\n",
                "../unit/distributed/serve/admission.rs":
                    "fn admit(rt: &OrbitRuntime) { crate::app::port::DistributedExperiment(rt).capture_pull_experiments(); }\n",
                "../app/experiment/readout/admission.rs": "use crate::unit::distributed::claim_receipt;\n",
            }),
            ("automation_job_distributed_auto_task_ports", None, [
                row for module in ("../app/automation", "../app/run", "../unit/distributed") for row in (
                    (f"{module}/task.rs", "fn mint(runtime: &OrbitRuntime) {\n    crate::app::auto_task::fresh_mint_params(runtime);\n}\n"),
                    (f"{module}/probe.rs", "use crate::app::auto_task::Probe;\n"),
                    (f"{module}/grouped.rs", "use crate::app::{auto_task::Probe};\n"),
                    (f"{module}/multiline.rs", "use crate::app::{\n    task, auto_task::Probe,\n};\n"),
                    (f"{module}/relative.rs", "use super::super::super::app::auto_task::Probe;\n"),
                    (f"{module}/deep/relative.rs", "use super::super::super::super::{app::auto_task::Probe};\n"),
                )
            ], (), (), {
                "../app/automation/auto_task_port.rs": "pub(crate) trait AutomationAutoTaskPort { fn listed_auto_task_definitions(&self); }\n",
                "../app/auto_task/automation_port.rs":
                    "use crate::app::automation::AutomationAutoTaskPort;\n"
                    "impl AutomationAutoTaskPort for AutomationPort<'_> { fn listed_auto_task_definitions(&self) { super::scheduler::auto_task_listing(self.0); } }\n",
                "../app/automation/inspect.rs":
                    "use crate::app::automation::AutomationAutoTaskPort;\n"
                    "fn inspect(runtime: &OrbitRuntime) { crate::app::port::AutomationAutoTask(runtime).listed_auto_task_definitions(); }\n",
                "../app/run/pipeline/admission.rs": "fn freeze(rt: &OrbitRuntime) { crate::app::port::JobAutoTask(rt).freeze_job_auto_task_run(); }\n",
                "../unit/distributed/serve/admission.rs": "fn hold(rt: &OrbitRuntime) { crate::app::port::DistributedAutoTask(rt).step_bound_claim_hold(); }\n",
                "../app/auto_task/projection.rs": "fn project(runtime: &OrbitRuntime) { crate::app::automation::evaluate_auto_task(runtime); }\n",
            }),
            ("tag_instruction_experiment_port", None, (), self.exact_for("tag_instruction.rs", (
                "fn resolve(rt: &OrbitRuntime) { crate::app::experiment::overlay(rt); }",
                "use crate::app::experiment::Probe;", "use crate::app::{experiment::Probe};",
                "use crate::app::{\n    experiment::Probe,\n};",
                "use super::super::app::experiment::Probe;",
                "use super::super::app::{experiment::Probe};",
                "use super::super::{app::experiment::Probe};",
            )), (), {
                "../app/experiment/overlay.rs":
                    "use crate::unit::tag_instruction::LazyRevision;\npub(super) fn experiment_overlays_for_activity(rt: &OrbitRuntime) {}\n",
                "tag_instruction.rs":
                    "pub(crate) trait TagInstructionExperimentPort { fn tag_instruction_experiment_overlays(&self); }\n"
                    "impl OrbitRuntime { fn resolve(&self) { crate::app::port::TagInstructionExperiment(self).tag_instruction_experiment_overlays(); } }\n",
                "../app/experiment/tag_instruction_port.rs":
                    "impl TagInstructionExperimentPort for TagInstructionPort<'_> {\n"
                    "    fn tag_instruction_experiment_overlays(&self) { super::overlay::experiment_overlays_for_activity(self.0); }\n}\n",
                "../app/experiment/skills.rs": "use crate::unit::tag_instruction::LazyRevision;\n",
            }),
            ("task_job_experiment_ports_and_crew_pool", None, [
                row for module in ("../app/task", "../app/run") for row in (
                    (f"{module}/claimed.rs", "fn claim(rt: &OrbitRuntime) { crate::app::experiment::pool(rt); }\n"),
                    (f"{module}/claimed.rs", "use crate::app::{experiment::Probe};\n"),
                    (f"{module}/claimed.rs", "use super::super::super::app::experiment::Probe;\n"),
                )
            ], (), (), {
                "../app/task/port/experiment_port.rs": "pub(crate) trait TaskExperimentPort { fn task_has_experiment_crew_pool(&self); }\n",
                "../app/run/port/experiment_port.rs": "pub(crate) trait JobExperimentPort { fn job_experiment_crew_pool(&self); }\n",
                "../app/experiment/task_port.rs":
                    "impl TaskExperimentPort for TaskPort<'_> { fn task_has_experiment_crew_pool(&self) { super::run_policy::experiment_crew_pool(self.0); } }\n",
                "../app/experiment/job_port.rs":
                    "impl JobExperimentPort for JobPort<'_> { fn job_experiment_crew_pool(&self) { super::run_policy::experiment_crew_pool(self.0); } }\n",
                "../app/task/provider_limit/gate.rs":
                    "use crate::app::task::TaskExperimentPort;\nfn gate(rt: &OrbitRuntime) { crate::app::port::TaskExperiment(rt).task_has_experiment_crew_pool(); }\n",
                "crew_pool/admission.rs":
                    "use crate::unit::crew_pool::CrewPoolExperimentPort;\nfn admit(rt: &OrbitRuntime) { crate::app::port::JobExperiment(rt).job_experiment_crew_pool(); }\n",
                "../app/experiment/assignment.rs": "use crate::app::task::TaskRecords;\n",
            }),
            ("resident_routine_status_port", None, [
                ("../app/resident/probe.rs", "use crate::app::routine::Probe;\n"),
                ("../app/resident/deep/probe.rs", "fn probe(rt: &OrbitRuntime) { crate::app::routine::checkout_routine_statuses(rt); }\n"),
                ("../app/resident/mod.rs", "use super::super::app::routine::Probe;\n"),
                ("../app/resident/grouped.rs", "use crate::{app::{routine::Probe}};\n"),
                ("../app/resident/deep/grouped.rs", "use super::super::super::super::{app::routine::Probe};\n"),
            ], (), (), {
                "../app/resident/read.rs":
                    "use super::ResidentRoutineStatusPort;\nuse crate::app::port::ResidentRoutineStatus;\n"
                    "pub(crate) fn resident_cycle_routine_disabled(rt: &OrbitRuntime) { ResidentRoutineStatus(rt).disabled_resident_cycle_routine_name(); }\n",
                "../app/port.rs":
                    "pub(crate) use super::routine::ResidentRoutineStatus;\nuse crate::app::resident::ResidentRoutineStatusPort;\n"
                    "impl ResidentRoutineStatusPort for ResidentRoutineStatus<'_> {}\n",
            }),
            ("agents_cannot_reach_experiment", self.core, self.rows_for("app/agent/facts/scan.rs", (
                "use crate::app::experiment::Probe;", "use crate::app::{experiment::Probe};",
                "use super::super::super::experiment::Probe;", "use super::super::super::{experiment::Probe};",
                "fn scan(rt: &OrbitRuntime) { crate::app::experiment::readout(rt); }",
            )) + [("app/agent/mod.rs", "use super::experiment::Probe;\n")], (), (), {
                "app/experiment/readout.rs": "use crate::app::agent::Probe;\n",
                "app/codebase/diff_stat.rs": "pub(crate) fn landed_task_lines_changed(rt: &OrbitRuntime) {}\n",
                "app/agent/facts/scan.rs":
                    "fn scan(runtime: &OrbitRuntime) { crate::app::codebase::landed_task_lines_changed(runtime); }\n",
            }),
        )
        for name, base, rejected, rejected_exact, accepted, accepted_files in rules:
            self.check_edge_rule(
                name, base=base, rejected=rejected, rejected_exact=rejected_exact,
                accepted=accepted, accepted_files=accepted_files,
            )
        with self.named_case("crew_pool_direct_rejections"):
            self.check_files({"unit/crew_pool/claim.rs": "use super::super::super::app::{experiment::Probe};\n"},
                             rejected=True, base=self.core)
            self.check_files({"unit/crew_pool/admission.rs": "use crate::app::run::JobExperimentPort;\n"},
                             rejected=True, base=self.core)

    def test_core_lower_module_layer_matrices(self):
        # Matrix rules: lower modules must not name workspace_auto, backlog_forecast,
        # sweep_filing, or routine directly, grouped, or via `super::`.
        matrices = (
            ("workspace_auto", ("../app/task", "../app/run", "../app/automation", "../app/review",
                                "../unit/distributed", "../unit/pull_drain", "../unit/admission"),
             "fn probe(rt: &OrbitRuntime) { crate::unit::workspace_auto::workspace_auto_readiness(rt, &[], None, 50, &[]); }\n"),
            ("backlog_forecast", ("../app/task", "../app/run", "../app/automation", "../app/review",
                                  "../unit/distributed", "../unit/pull_drain", "../unit/admission", "../unit/workspace_auto"),
             "fn probe(rt: &OrbitRuntime) { crate::unit::backlog_forecast::backlog_forecasts(rt, 1); }\n"),
            ("sweep_filing", ("../app/task", "../app/run", "../app/review",
                              "../unit/admission", "../unit/workspace_auto", "../unit/backlog_forecast"),
             "fn probe() { crate::unit::sweep_filing::step(); }\n"),
        )
        for leaf, lowers, call in matrices:
            with self.named_case(f"lower_modules_cannot_reach_{leaf}"):
                self.check_rows([
                    row for lower in lowers for row in (
                        (f"{lower}/probe.rs", f"use crate::unit::{leaf}::Probe;\n"),
                        (f"{lower}/deep/probe.rs", call),
                        (f"{lower}/probe.rs", f"use crate::unit::{{\n    {leaf}::Probe,\n}};\n"),
                        (f"{lower}/probe.rs", f"use super::super::super::unit::{leaf}::Probe;\n"),
                    )
                ], rejected=True)

        with self.named_case("task_cannot_name_forecast"):
            shim = ("pub use crate::unit::backlog_forecast::BacklogForecastHistory;\n"
                    "pub use crate::unit::backlog_forecast::COMPUTE_BUDGET_ENV;\n")
            self.check_files({"../app/task/probe/mod.rs": shim}, rejected=True)
            self.check_rows([
                ("../app/task/probe/mod.rs", "pub use crate::unit::backlog_forecast::Options;\n"),
                ("../app/task/worker.rs", shim),
                ("../app/task/grouped.rs", "use crate::unit::{backlog_forecast::BacklogForecastHistory};\n"),
                ("../app/task/chain.rs", "pub use super::super::super::unit::backlog_forecast::BacklogForecastHistory;\n"),
            ], rejected=True)

        self.check_edge_rule(
            "automation_and_auto_task_cannot_reach_routines",
            rejected=[
                row for module in ("../app/automation", "../app/auto_task") for row in (
                    (f"{module}/probe.rs", "use crate::app::routine::Probe;\n"),
                    (f"{module}/deep/probe.rs", "fn probe(root: &Path) { crate::app::routine::clock_status(root); }\n"),
                    (f"{module}/grouped.rs", "use crate::{app::{routine::Probe}};\n"),
                    (f"{module}/mod.rs", "use super::super::app::routine::Probe;\n"),
                    (f"{module}/relative.rs", "use super::super::super::{app::routine::Probe};\n"),
                    (f"{module}/deep/grouped.rs", "use super::super::super::super::{app::{routine::Probe}};\n"),
                )
            ],
            accepted_files={
                "../app/automation/condition/evaluate.rs": "fn cadence(root: &Path) { orbit_clock::load_clock_settings(root); }\n",
                "../app/automation/pilot_presence.rs": "use orbit_automation::routines::loader::declared_routine_names;\n",
                "../app/auto_task/listing.rs": "use super::ScheduleDisplayState;\n",
                "../app/routine/sweep.rs":
                    "use crate::app::auto_task::run;\nuse crate::app::automation::SourceCache;\n"
                    "use crate::unit::backlog_forecast::record;\n",
            },
        )

    def test_forecast_codebase_edge_is_exactly_the_authorized_call(self):
        codebase = "pub(crate) fn task_riskiness_model(rt: &OrbitRuntime) {}\n"
        imp = "use crate::app::codebase::task_riskiness_model;\n"
        fn_body = "fn assemble(runtime: &OrbitRuntime) {\n    let risk_model = task_riskiness_model(runtime)?;\n}\n"
        allowed = f"{imp}// task_riskiness_model mentioned in a comment stays ignored.\n{fn_body}"
        assembly = "unit/backlog_forecast/assembly.rs"
        self.check_files({"app/codebase/risk.rs": codebase, assembly: allowed}, rejected=False, base=self.core)
        for relative, source in (
            (assembly, "fn assemble(runtime: &OrbitRuntime) {\n    let risk_model = crate::app::codebase::task_riskiness_model(runtime)?;\n}\n"),
            (assembly, "fn assemble(runtime: &OrbitRuntime) {\n    crate::app::codebase::other_codebase_function(runtime);\n}\n"),
            ("unit/backlog_forecast/projection.rs", allowed),
            (assembly, "use crate::app::codebase::Probe;\n"),
            (assembly, "use crate::app::codebase::task_riskiness_model as risk_fn;\n" + fn_body.replace("task_riskiness_model", "risk_fn")),
            (assembly, "use crate::app::codebase::{task_riskiness_model};\n" + fn_body),
            (assembly, "pub " + imp + fn_body),
            (assembly, f"mod inner {{\n    {imp}    fn assemble(runtime: &OrbitRuntime) {{\n        let risk_model = task_riskiness_model(runtime)?;\n    }}\n}}\n"),
            (assembly, imp.rstrip() + " // extra\n" + fn_body),
            (assembly, imp),
            (assembly, imp + "fn assemble(runtime: &OrbitRuntime) {\n    let risk_model = task_riskiness_model(runtime)?;\n    let extra = task_riskiness_model(runtime)?;\n}\n"),
            (assembly, imp + fn_body + fn_body.replace("fn assemble", "fn second")),
            (assembly, imp + fn_body.replace("runtime", "other")),
            (assembly, imp + "fn assemble(runtime: &OrbitRuntime) {\n    let f = task_riskiness_model;\n    let risk_model = f(runtime)?;\n}\n"),
            (assembly, imp + "pub use self::task_riskiness_model;\n" + fn_body),
            (assembly, "use crate::app::{codebase as risk};\n"),
            (assembly, "use super::super::super::app::codebase::Probe;\n"),
            ("app/codebase/probe.rs", "use crate::unit::backlog_forecast::Probe;\n"),
            ("app/codebase/probe.rs", "use super::super::super::unit::{backlog_forecast::Probe};\n"),
        ):
            with self.subTest(relative=relative, source=source):
                self.check_files({"app/codebase/risk.rs": codebase, relative: source}, rejected=True, base=self.core)
        self.check_files({
            "app/codebase/risk.rs": codebase, assembly: allowed,
            "unit/backlog_forecast/projection.rs": "use super::assembly::task_riskiness_model;\n",
        }, rejected=True, base=self.core)

    def test_codebase_parent_module_imports_and_review(self):
        parent_rejected = (
            "use crate::app as apps;\nuse apps::codebase::TaskRiskinessModel;\n",
            "use crate::{app as apps};\nuse apps::{codebase::TaskRiskinessModel};\n",
            "use crate::app as apps;\nuse apps as renamed;\nuse renamed::codebase::TaskRiskinessModel;\n",
            "use crate::app;\nuse app::codebase::TaskRiskinessModel;\n",
            "use crate::app::{self};\nuse app::codebase::TaskRiskinessModel;\n",
            "use crate::{app};\nuse app::{codebase::TaskRiskinessModel};\n",
            "use crate::app;\nfn probe(rt: &Runtime) { app::codebase::task_riskiness_model(rt); }\n",
            "use super::super::super::app;\nuse app::codebase::TaskRiskinessModel;\n",
            "use crate::app::{self as apps};\nuse apps::codebase::TaskRiskinessModel;\n",
        )
        for module in ("unit/backlog_forecast", "app/review", "app/task"):
            for source in parent_rejected:
                with self.subTest(module=module, source=source):
                    self.check_files({f"{module}/probe.rs": source}, rejected=True, base=self.core)
        for source in (
            "use crate::app as apps;\nuse apps::port::Other;\n",
            "use crate::app;\nuse app::port::Other;\n",
            "use crate::app::{self};\nuse app::port::Other;\n",
            "use crate::app::*;\nuse port::Other;\n",
        ):
            with self.subTest(accepted_source=source):
                self.check_files({"unit/backlog_forecast/probe.rs": source}, rejected=False, base=self.core)

        self.check_edge_rule(
            "review_cannot_name_codebase",
            rejected=[
                [("../app/review/admission.rs", "use crate::app::codebase::Probe;\n"),
                 ("../app/review/gate/context.rs", "fn probe() { crate::app::codebase::probe(); }\n")],
                [("../app/review/admission.rs", "use crate::app::{codebase::Probe};\n"),
                 ("../app/review/gate/context.rs", "use crate::app::{port::{Other}, codebase::{Probe}};\n")],
                [("../app/review/mod.rs", "use super::super::{app::codebase::Probe};\n"),
                 ("../app/review/admission.rs", "use super::super::super::app::codebase::Probe;\n"),
                 ("../app/review/gate/context.rs", "use super::{super::{super::{super::{app::codebase::Probe}}}};\n"),
                 ("../app/review/gate/admit/context.rs", "use super::super::super::super::super::{app::codebase::Probe};\n")],
                [("../app/review/admission.rs",
                  "use crate::app::codebase::task_riskiness_model;\n"
                  "fn probe(runtime: &OrbitRuntime) { let risk_model = task_riskiness_model(runtime)?; }\n")],
                [("../app/review/admission.rs",
                  "fn probe(runtime: &OrbitRuntime) { let risk_model = crate::app::codebase::task_riskiness_model(runtime)?; }\n")],
            ],
            accepted=[("../app/review/gate/admit/reviewer.rs",
                       "fn probe(runtime: &OrbitRuntime) { crate::app::port::ReviewCandidateSize { rt: runtime }.review_candidate_size(); }\n")],
        )

    def test_parent_import_visibility_respects_lexical_scopes(self):
        prelude = ("#![allow(dead_code, unused_imports)]\n"
                   "mod app { pub mod port { pub fn through_port() {} } "
                   "pub mod codebase { pub fn forbidden() {} } }\n")
        for source in (
            "mod allowed { fn f() { use crate::app; app::port::through_port(); } }\n"
            "mod other { mod app { pub mod codebase { pub fn local_only() {} } } fn f() { app::codebase::local_only(); } }\n",
            "fn f() { { use crate::app; app::port::through_port(); } "
            "{ mod app { pub mod codebase { pub fn local_only() {} } } app::codebase::local_only(); } }\n",
            "mod allowed { use crate::app as apps; fn f() { apps::port::through_port(); } }\n"
            "mod other { mod apps { pub mod codebase { pub fn local_only() {} } } fn f() { apps::codebase::local_only(); } }\n",
        ):
            with self.subTest(source=source):
                fixture = self.root / "fixture.rs"
                fixture.write_text(prelude + source)
                compiled = self.compile_rustc_fixture(
                    ["--edition", "2024", "--crate-type", "lib", "--out-dir", str(self.root), str(fixture)],
                )
                self.assertEqual(compiled.returncode, 0, compiled.stderr)
                self.check_files({"app/review/probe.rs": source}, rejected=False, base=self.core)
        self.check_rows([
            ("app/review/same.rs", "fn f() { use crate::app; app::codebase::forbidden(); }\n"),
            ("app/review/nested.rs", "use crate::app; fn f() { { app::codebase::forbidden(); } }\n"),
            ("app/review/chained.rs", "use crate::app as apps; fn f() { use apps as renamed; renamed::codebase::forbidden(); }\n"),
        ], rejected=True, base=self.core)

    def test_run_pipeline_and_landing_direction(self):
        # [ORB-24781, ORB-22708] `app::run::record` vs `pipeline`, moved job
        # pipelines, and lower modules reaching landing only via owned ports.
        run_exports = {
            "../app/run/mod.rs":
                "use pipeline::private_probe;\npub use pipeline::{Probe, submit_probe_run};\n"
                "pub(crate) use pipeline::wake_probe_runs;\n#[cfg(feature = \"test-support\")]\n"
                "pub use pipeline::probe_override::{\n    PROBE_PLACEHOLDER, install_process_wide as install_probe_worker,\n};\n"
                "pub(crate) use catalog::resolved_probe_spec;\n",
        }
        self.check_edge_rule(
            "run_cannot_reach_pipeline", shared=run_exports,
            rejected=self.rows_for("../app/run/record/audit.rs", (
                "use crate::app::run::pipeline::Probe;", "use crate::app::run::Probe;",
                "use crate::app::run::{resolved_probe_spec, Probe};",
                "use crate::app::{run::{wake_probe_runs}};", "use crate::app::run::install_probe_worker;",
                "use crate::app::run::PROBE_PLACEHOLDER;", "use crate::app::run::private_probe;",
            )) + [
                ("../app/run/record/delivery/observe.rs", "use super::super::super::submit_probe_run;\n"),
                ("../app/run/record/reconcile.rs", "fn settle(rt: &OrbitRuntime) { crate::app::run::submit_probe_run(rt); }\n"),
            ],
            accepted_files={
                **run_exports,
                "../app/run/record/audit_record.rs": "pub(crate) fn record_pipeline_audit(rt: &OrbitRuntime) {}\n",
                "../app/run/record/reconcile.rs":
                    "fn settle(rt: &OrbitRuntime) { super::audit_record::record_pipeline_audit(rt); crate::app::run::resolved_probe_spec(rt); }\n",
                "../app/run/pipeline/worker.rs":
                    "use crate::app::run::record_pipeline_audit;\nfn drive(rt: &OrbitRuntime) { record_pipeline_audit(rt); }\n",
                "../app/run/record/tests/reconcile.rs": "use crate::app::run::submit_probe_run;\n",
                "../app/run/record/definition.rs": "/// Written by `crate::app::run::submit_probe_run`.\nfn pipeline_note() {}\n",
                "../app/run/pipeline/exec/entry.rs": "fn enter(rt: &OrbitRuntime) { crate::app::run::submit_probe_run(rt); }\n",
            },
        )

        with self.named_case("moved_job_pipelines_keep_job_rules"):
            moved = ("app/run/pipeline", "app/run/pipeline/pipeline_action", "app/run/catalog", "app/run/record")
            joiners = ("adapter", "bootstrap", "composition")
            self.check_rows([
                (f"{module}/probe.rs", f"use crate::{upper}::Probe;\n")
                for module in moved
                for upper in ("app::review", "app::automation", "app::auto_task",
                              "app::experiment", "unit::landing", "unit::distributed")
            ], rejected=True, base=self.core)
            self.check_files({
                "app/run/pipeline/admission.rs":
                    "use crate::app::run::JobAutoTaskPort;\nuse crate::unit::crew_pool;\n"
                    "fn admit(rt: &OrbitRuntime) { crate::app::port::JobExperiment(rt).job_experiment_crew_pool(); }\n",
                "app/run/catalog/loading.rs": "use crate::app::run::PULL_DRAIN_JOB;\n",
            }, rejected=False, base=self.core)
            edges = {f"{layer}/probe_defs.rs": f"pub(crate) fn fresh_{layer}_function(rt: &OrbitRuntime) {{}}\n"
                     for layer in joiners}
            for module in moved:
                self.check_rows([(f"{module}/probe.rs", f"use crate::{layer}::Probe;\n") for layer in joiners],
                                rejected=True, base=self.core)
                self.check_rows([
                    (f"{module}/probe.rs", f"fn probe(rt: &OrbitRuntime) {{ crate::{layer}::probe_defs::fresh_{layer}_function(rt); }}\n")
                    for layer in joiners
                ], rejected=True, shared=edges, base=self.core)
            self.check_rows(self.rows_for("runtime/probe.rs", (
                "use crate::app::run::submit_pipeline_run;",
                "fn probe(rt: &OrbitRuntime) { crate::app::run::submit_pipeline_run(rt); }",
            )), rejected=True, base=self.core)
            self.check_rows(
                [("runtime/probe.rs", "fn probe(rt: &OrbitRuntime) { crate::app::run::pipeline::fresh_run_function(rt); }\n")],
                rejected=True, base=self.core,
                shared={"app/run/pipeline/defs.rs": "pub(crate) fn fresh_run_function(rt: &OrbitRuntime) {}\n"},
            )
            self.check_rows([
                ("app/task/probe.rs", "use crate::app::run::Probe;\n"),
                ("unit/crew_pool/probe.rs", "use crate::app::run::Probe;\n"),
            ], rejected=True, base=self.core)

        with self.named_case("lower_modules_landing_port"):
            method = {"../unit/landing/handoff.rs": "pub(crate) fn fresh_landing_method(rt: &OrbitRuntime) {}\n"}
            modules = ("../app/task", "../app/run", "../app/review", "../unit/distributed")
            self.check_rows([
                (f"{module}/probe.rs", "impl OrbitRuntime { fn probe(&self) { crate::unit::landing::fresh_landing_method(self); } }\n")
                for module in modules
            ], rejected=True, shared=method)
            self.check_rows([
                row for module in modules for row in (
                    (f"{module}/probe.rs", "use crate::unit::landing::Probe;\n"),
                    (f"{module}/deep/probe.rs", "fn probe() { crate::unit::landing::step(); }\n"),
                )
            ], rejected=True)
            self.check_rows([(f"{module}/probe.rs", "use crate::unit::{\n    landing::Probe,\n};\n")
                             for module in modules], rejected=True)
            self.check_rows([
                row for module in modules for row in (
                    ("../app/task/probe/mod.rs", "use super::super::super::unit::landing::Probe;\n")
                    if module == "../app/task" else (f"{module}/mod.rs", "use super::super::unit::landing::Probe;\n"),
                    (f"{module}/probe.rs", "use super::super::super::unit::landing::Probe;\n"),
                    (f"{module}/probe.rs", "use super::super::super::unit::{landing::Probe};\n"),
                    (f"{module}/deep/probe.rs", "use super::super::super::super::unit::{landing::Probe};\n"),
                )
            ], rejected=True)
            self.check_files({
                **method,
                "../app/task/handoff_claim.rs": "impl OrbitRuntime { pub(crate) fn landing_claim(&self) {} }\n",
                "../app/run/resume/pr_repair/admission.rs": "impl OrbitRuntime { fn admit(&self) { self.landing_claim(); } }\n",
                "../app/review/landing_dispatch_port.rs": "pub(crate) trait ReviewLandingDispatchPort { fn dispatch_recorded_landing_authority(&self); }\n",
                "../app/review/handoff/accept.rs": "impl OrbitRuntime { fn accept(&self) { ReviewLandingDispatch(self).dispatch_recorded_landing_authority(); } }\n",
                "../unit/landing/review_port.rs": "pub(crate) struct ReviewPort<'a>(pub(crate) &'a OrbitRuntime);\n",
                "../app/port.rs":
                    "impl ReviewLandingDispatchPort for ReviewLandingDispatch<'_> {\n"
                    "    fn dispatch_recorded_landing_authority(&self) { landing::fresh_landing_method(self.0); }\n}\n",
                "../unit/landing/context.rs": "fn land(rt: &OrbitRuntime) { rt.landing_claim(); }\n",
                "../unit/landing/dispatch.rs": "use crate::app::run::submit_pipeline_run;\n",
                "../unit/landing/identity.rs": "use crate::unit::distributed::claim_receipt;\n",
            }, rejected=False)

        with self.named_case("landing_store_reads_vs_runtime_calls"):
            attempt_def = "pub fn landing_attempts(rt: &OrbitRuntime) {}\n"
            callers = ("app/task/external_merge/candidate.rs", "app/task/external_merge/rescued.rs",
                       "app/review/handoff/console.rs")
            self.check_files({
                "unit/landing/attempt.rs": attempt_def,
                callers[0]: "fn probe() {\n    let attempt = tasks\n        .landing_attempts()\n        .unwrap();\n}\n",
                callers[1]: "fn probe() {\n    if tasks.landing_attempts()?.iter().any(|attempt| { true }) {}\n}\n",
                callers[2]: "fn probe() {\n    self.stores().tasks().landing_attempts()?\n}\n",
            }, rejected=False, base=self.core)
            self.check_rejected_exact_rows(self.core, [
                (relative, "impl OrbitRuntime {\n    fn probe(&self) {\n        crate::unit::landing::landing_attempts(self);\n    }\n}\n", 3)
                for relative in callers
            ], shared={"unit/landing/attempt.rs": attempt_def})

    # Final recovery's DAG rows: one reverse or sibling import per source.
    FINAL_RECOVERY_REJECTED_ROWS = [
        (f"{unit}.rs", source, 1) for unit, sources in (
            ("requeue_count", ("use super::apply::Probe;\n", "use super::{mechanical::Probe};\n")),
            ("publication", ("use super::planning::Probe;\n", "use super::requeue_count::Probe;\n")),
            ("mechanical", ("use super::apply::recent_probe;\n", "use super::planning::unresumable_probe;\n")),
            ("planning", ("use super::apply::recent_probe;\n", "use crate::app::task::final_recovery::{apply::Probe};\n")),
        ) for source in sources
    ]
    FINAL_RECOVERY_VALID_FILES = {
        "requeue_count.rs": "use super::FINAL_RECOVERY_REQUEUED_EVENT;\n",
        "publication.rs": "use super::plan::Plan;\nuse super::request::Probe;\n",
        "mechanical.rs": "use super::publication::unresumable_probe;\nuse super::requeue_count::recent_probe;\n",
        "planning.rs":
            "use super::mechanical::plan_probe;\nuse super::publication::unresumable_probe;\n"
            "use super::requeue_count::recent_probe;\n",
        "apply.rs": "use super::planning::{plan, refusal};\n",
    }

    def test_final_recovery_siblings_form_a_dag(self):
        recovery = self.core / "app/task/final_recovery"
        self.check_rejected_exact_rows(recovery, self.FINAL_RECOVERY_REJECTED_ROWS)
        self.check_files(self.FINAL_RECOVERY_VALID_FILES, rejected=False, base=recovery)

    def test_final_recovery_siblings_form_a_dag_under_system_bash(self):
        # [ORB-32125] macOS /bin/bash is Bash 3.2 (no associative arrays).
        if not os.path.exists(SYSTEM_BASH):
            if sys.platform == "darwin":
                self.fail(f"required system Bash {SYSTEM_BASH} is not installed")
            self.skipTest(f"{SYSTEM_BASH} is not installed")
        recovery = self.core / "app/task/final_recovery"
        self.check_rejected_exact_rows(recovery, self.FINAL_RECOVERY_REJECTED_ROWS, shell=SYSTEM_BASH)
        self.assert_guard_ok(
            files=self.FINAL_RECOVERY_VALID_FILES, base=recovery, shell=SYSTEM_BASH, require_pass_line=True,
        )
        self.assert_missing_path_fails_closed(
            self.core / "app/task", expect_missing_diag=True, missing_name="app/task", shell=SYSTEM_BASH,
        )

    def app_order_files(self, rows, sources):
        """The order table of `rows` (name, tier, names) and app `sources`, as fixture files."""
        page = dependency_guard_fixture.EMPTY_APP_ORDER + "".join(
            f"| `{name}` | {tier} | {names} |\n" for name, tier, names in rows)
        return {dependency_guard_fixture.APP_ORDER_PAGE: page,
                **{f"crates/orbit-core/src/app/{relative}": source for relative, source in sources.items()}}

    def wrong_direction_places(self, rows, sources):
        with self.fixture_files(self.root, self.app_order_files(rows, sources)):
            return app_order.wrong_direction(app_order.read_order(self.root), app_order.scan(self.root))

    def relative_core(self, path):
        return f"crates/orbit-core/src/{path.relative_to(self.core).as_posix()}"

    def test_app_order_table_and_globs(self):
        # [ORB-31022, ORB-31316] App order table checks, glob re-exports, and missing table.
        sources = {
            "notice/probe.rs": "use crate::app::resident::Mandate;\n",
            "notice/deep/probe.rs": "fn probe() { crate::app::resident::mandate(); }\n",
            "notice/grouped.rs": "use crate::{app::{task::Row, resident::Mandate}};\n",
            "notice/mod.rs": "pub use super::resident::Mandate;\n",
            "notice/relative.rs": "use super::super::{resident::Mandate};\n",
            "notice/quiet.rs":
                '// crate::app::resident::Mandate\nconst NOTE: &str = "crate::app::resident::Mandate";\n'
                "#[cfg(test)]\nmod tests { use crate::app::resident::Mandate; }\nuse crate::app::task::Row;\n",
        }
        app = self.core / "app"
        with self.subTest(case="undeclared_app_names"):
            result = self.assert_guard_rejected(
                [f"orbit-core app notice names app::resident at {self.relative_core(app / relative)}:1,"
                 for relative in ("notice/probe.rs", "notice/deep/probe.rs", "notice/grouped.rs",
                                  "notice/mod.rs", "notice/relative.rs")],
                files=self.app_order_files([("notice", "composing", "`task`")], sources),
                check_stderr_empty=False,
            )
            self.assertNotIn("notice/quiet.rs", result.stdout)
        with self.subTest(case="declared_app_names_pass"):
            self.assert_guard_ok(
                files=self.app_order_files([("notice", "composing", "`task`, `resident`")], sources),
                require_pass_line=True,
            )
        with self.subTest(case="stale_declared_name_fails"):
            self.assert_guard_rejected(
                ("orbit-core app notice no longer names app::evolution",),
                files=self.app_order_files([("notice", "composing", "`task`, `resident`, `evolution`")], sources),
                check_stderr_empty=False,
            )
        glob_sources = {
            "notice/plain.rs": "pub use crate::app::resident::*;\n",
            "notice/grouped.rs": "pub use crate::app::resident::{*};\n",
        }
        with self.subTest(case="undeclared_glob_reexports_rejected"):
            self.assert_guard_rejected(
                [f"orbit-core app notice names app::resident at {self.relative_core(app / relative)}:1,"
                 for relative in glob_sources],
                files=self.app_order_files(
                    [("notice", "core", app_order.NO_NAMES), ("resident", "composing", app_order.NO_NAMES)],
                    glob_sources,
                ),
                check_stderr_empty=False,
            )
        with self.subTest(case="declared_glob_reexports_accepted"):
            self.assert_guard_ok(
                files=self.app_order_files(
                    [("resident", "core", app_order.NO_NAMES), ("notice", "core", "`resident`")], glob_sources,
                ),
                require_pass_line=True,
            )
        with self.subTest(case="wrong_direction_glob_count"):
            rows = [("notice", "core", "`resident`"), ("resident", "composing", app_order.NO_NAMES)]
            for relative, source in glob_sources.items():
                with self.subTest(path=relative):
                    places = self.wrong_direction_places(rows, {relative: source})
                    self.assertEqual([(place.source, place.target, place.line) for place in places],
                                     [("notice", "resident", 1)])
        with self.subTest(case="missing_app_order_table"):
            self.assert_guard_rejected(
                ("missing `## App order` section",),
                files={dependency_guard_fixture.APP_ORDER_PAGE: "# orbit-core\n"},
                check_stderr_empty=False,
            )

    def test_cfg_must_require_test_to_hide_an_app_import(self):
        rows = [("notice", "composing", "—"), ("resident", "leaf", "—")]
        for cfg, test_only, import_line in (
            ("#[cfg(all(test, unix))]\n", True, 2), ("#[cfg(all(test,))]\n", True, 2),
            ("#[cfg(all(test, unix,))]\n", True, 2), ("#[cfg(any(test, unix,))]\n", False, 2),
            ("#[cfg(any(test, unix))]\n", False, 2), ("", False, 1),
        ):
            with self.subTest(cfg=cfg or "ungated"):
                files = self.app_order_files(rows, {"notice/probe.rs": f"{cfg}use crate::app::resident::Probe;\n"})
                with self.fixture_files(self.root, files):
                    places = app_order.scan(self.root)
                    wrong = app_order.wrong_direction(app_order.read_order(self.root), places)
                    if test_only:
                        self.assert_guard_ok()
                        self.assertEqual((places, wrong), ([], []))
                    else:
                        self.assert_guard_rejected((
                            f"orbit-core app notice names app::resident at crates/orbit-core/src/app/notice/probe.rs:{import_line},",
                        ))
                        self.assertEqual((len(places), places[0].line, len(wrong)), (1, import_line, 1))

    def test_unit_and_app_cannot_name_a_module_above_their_row(self):
        target = "auto_task::AutoTaskListingRow"
        core = "crates/orbit-core/src"
        sources = {
            f"{core}/unit/clock/settings.rs": f"use crate::app::{target};\n",
            f"{core}/unit/clock/grouped.rs": f"use crate::app::{{{target}}};\n",
            f"{core}/unit/clock/crate_grouped.rs": f"use crate::{{app::{{{target}}}}};\n",
            f"{core}/unit/clock/relative.rs": f"use super::super::super::app::{target};\n",
            f"{core}/unit/clock/settings/nested.rs": f"use super::{{super::{{super::{{super::{{\n    app::{target},\n}}}}}}}};\n",
            f"{core}/unit/clock/mod.rs": f"use super::super::app::{target};\n",
            f"{core}/unit/clock/call.rs": "fn cadence(rt: &OrbitRuntime) { crate::app::auto_task::listing(rt); }\n",
            f"{core}/unit/clock/peer.rs": "use crate::unit::backlog_forecast::Probe;\n",
            f"{core}/app/notice/probe.rs": f"use crate::app::{target};\n",
        }
        quiet = {
            f"{core}/unit/clock/quiet.rs":
                '// crate::app::auto_task::Probe\nconst NOTE: &str = "crate::app::auto_task::Probe";\n'
                "use super::ScheduleDisplayState;\n",
        }

        def order_files(rows):
            page = dependency_guard_fixture.EMPTY_APP_ORDER + "".join(
                f"| `{name}` | {tier} | {names} |\n" for name, tier, names in rows)
            return {dependency_guard_fixture.APP_ORDER_PAGE: page, **sources, **quiet}

        result = self.assert_guard_rejected(files=order_files([
            ("unit::clock", "unit", app_order.NO_NAMES), ("notice", "core", "`auto_task`"),
            ("auto_task", "composing", app_order.NO_NAMES), ("unit::backlog_forecast", "unit", app_order.NO_NAMES),
        ]))
        for path in sources:
            with self.subTest(path=path):
                owner = "app::notice" if "/app/notice/" in path else "unit::clock"
                named = "unit::backlog_forecast" if path.endswith("peer.rs") else "app::auto_task"
                line = 2 if path.endswith("nested.rs") else 1
                self.assertIn(f"orbit-core {owner} names {named} at {path}:{line}, against the declared order", result.stdout)
        self.assertNotIn("quiet.rs", result.stdout)
        self.assert_guard_ok(files=order_files([
            ("auto_task", "composing", app_order.NO_NAMES), ("unit::backlog_forecast", "unit", app_order.NO_NAMES),
            ("unit::clock", "unit", app_order.NO_NAMES), ("notice", "core", "`auto_task`"),
        ]), require_pass_line=True)

    def test_core_upper_functions_bootstrap_and_grouped_imports(self):
        with self.named_case("task_calls_into_upper_modules"):
            owners = {"automation": "app::automation", "tag_instruction": "unit::tag_instruction", "review": "app::review"}
            self.check_rows(
                [("../app/task/worker.rs", f"fn drive_task(rt: &OrbitRuntime) {{ crate::{path}::fresh_{owner}_function(rt); }}\n")
                 for owner, path in owners.items()],
                rejected=True,
                shared={(f"{owner}.rs" if owner == "tag_instruction" else f"../app/{owner}/state.rs"):
                        f"pub(crate) fn fresh_{owner}_function(rt: &OrbitRuntime) {{}}\n" for owner in owners},
            )
            self.check_files({
                "tag_instruction.rs": "pub(crate) fn fresh_owner_function(rt: &OrbitRuntime) {}\n",
                "../app/task/worker.rs": "fn drive_task(rt: &OrbitRuntime) { crate::unit::tag_instruction::fresh_owner_function(rt); }\n",
            }, rejected=True)
            self.check_rejected_exact_rows(self.core, [
                ("app/task/worker.rs", "fn drive(runtime: &OrbitRuntime) {\n    crate::app::automation::app_probe(runtime);\n}\n", 2),
                ("app/task/worker.rs", "fn drive_again(runtime: &OrbitRuntime) {\n    super::super::automation::app_parent_probe(runtime);\n}\n", 2),
            ], shared={
                "app/automation/state.rs":
                    "pub(in crate::app) fn app_probe(rt: &OrbitRuntime) {}\n"
                    "pub(in super::super) fn app_parent_probe(rt: &OrbitRuntime) {}\n",
            })

        with self.named_case("function_path_forms_and_bare_calls"):
            forms = (
                "fn drive(rt: &OrbitRuntime) {{ crate::{0}::fresh_owner_function(rt); }}\n",
                "use crate::{0}::fresh_owner_function;\n", "use crate::{0} as owner;\n",
                "use crate::{{{0}::fresh_owner_function}};\n",
                "use crate::{{\n    OrbitRuntime,\n    {0}::fresh_owner_function,\n}};\n",
                "fn drive(rt: &OrbitRuntime) {{ let call = crate::{0}::fresh_owner_function; call(rt); }}\n",
                "fn drive(rt: &OrbitRuntime) {{ super::super::super::{0}::fresh_owner_function(rt); }}\n",
            )
            for owner, module, caller in (("tag_instruction.rs", "unit::tag_instruction", "../app/task/worker.rs"),
                                          ("../adapter/state.rs", "adapter::state", "task_quality/runtime.rs")):
                self.check_rows([(caller, form.format(module)) for form in forms], rejected=True,
                                shared={owner: "pub(crate) fn fresh_owner_function(rt: &OrbitRuntime) {}\n"})
            self.check_rows([
                (caller, f"fn drive(runtime: &OrbitRuntime) {{ {call}; }}\n")
                for caller in ("../app/task/worker.rs", "task_quality/runtime.rs")
                for call in ("fresh_owner_function(runtime)", "<Other>::fresh_owner_function(runtime)",
                             "Vec::<OrbitRuntime>::fresh_owner_function(runtime)")
            ], rejected=False, shared={owner: "pub(crate) fn fresh_owner_function(rt: &OrbitRuntime) {}\n"
                                       for owner in ("tag_instruction.rs", "../adapter/state.rs")})

        with self.named_case("bootstrap_and_composition_paths_and_calls"):
            self.check_rows([
                (relative, f"use {tree};\n")
                for relative in ("workspace/sync.rs", "../adapter/tool_host/operation.rs")
                for module in ("bootstrap", "composition")
                for tree in (f"crate::{module}::Probe", f"crate::{{{module}::Probe}}",
                             f"crate::{{runtime::{{Other}}, /* note */ {module}::Probe}}",
                             f"super::super::super::{module}::Probe", f"super::super::super::{{{module}::Probe}}")
            ], rejected=True)
            self.check_rows(self.rows_for("workspace/sync.rs", (
                "use crate::{r#bootstrap_probe::Probe};", "use crate::r#compositions::Probe;",
            )), rejected=False)
            self.check_rows(self.rows_for("workspace/sync.rs", (
                "use crate::r#bootstrap::Probe;", "use crate::{r#composition::Probe};",
            )), rejected=True)
            self.check_rows(self.rows_for("../bootstrap/installed_binary.rs", (
                "use crate::composition::open_store_read_only;",
                "use crate::{composition::open_store_read_only};",
                "use super::super::composition::open_store_read_only;",
                "use super::super::{composition::open_store_read_only};",
                "use crate::r#composition::open_store_read_only;",
                "fn probe() { let _ = crate::composition::open_store_read_only; }",
            )), rejected=True)
            self.check_rows([
                ("../bootstrap/installed_binary.rs", "use crate::unit::store_opener::StoreOpener;\n"),
                ("../bootstrap/tests/fixture.rs", "use crate::composition::from_roots;\n"),
            ], rejected=False)
            for owner, module in (("../composition/runtime.rs", "composition::runtime"),
                                  ("../bootstrap/init.rs", "bootstrap::init")):
                with self.subTest(owner=owner):
                    self.check_rows([
                        (caller, f"impl Probe {{ fn drive(&self, runtime: &OrbitRuntime) {{ crate::{module}::fresh_joiner(runtime); }} }}\n")
                        for caller in ("task_quality/runtime.rs", "../adapter/engine_host/dispatch.rs")
                    ], rejected=True, shared={owner: "pub(crate) fn fresh_joiner(rt: &OrbitRuntime) {}\n"})

        with self.named_case("joiner_and_task_ports_accepted"):
            caller_source = ('// crate::bootstrap::init is only named here.\nconst NOTE: &str = "crate::composition::x";\n'
                             "fn drive(runtime: &OrbitRuntime) { runtime.ported_service(); runtime.private_joiner(); runtime.narrow_joiner(); }\n")
            self.check_files({
                "../composition/runtime.rs":
                    "impl OrbitRuntime { fn private_joiner(&self) {} pub(in crate::bootstrap) fn narrow_joiner(&self) {} }\n"
                    "impl AssistanceServicePort for OrbitRuntime { fn ported_service(&self) {} }\n",
                "task_quality/runtime.rs": caller_source, "../adapter/engine_host/dispatch.rs": caller_source,
                "../adapter/tests/fixture.rs": "use crate::bootstrap::init::Probe;\n",
                "../app/task/tests/fixture.rs": "use crate::composition::Probe;\n",
            }, rejected=False)
            self.check_files({
                "../app/task/mod.rs":
                    "pub(crate) trait TaskAutomationPort { fn schedule_probe(&self); }\n"
                    "pub(crate) trait TaskEvolutionPort { fn project_task_checkpoint_costs(&self); }\n",
                "../app/task/worker.rs":
                    "impl OrbitRuntime { pub(crate) fn drive_task(&self) {\n"
                    "    self.schedule_probe(); self.task_local_probe();\n"
                    "    crate::app::port::TaskEvolution(self).project_task_checkpoint_costs();\n} }\n",
                "../app/task/state.rs": "impl OrbitRuntime { pub(crate) fn task_local_probe(&self) {} }\n",
                "../app/automation/port.rs": "impl TaskAutomationPort for OrbitRuntime { fn schedule_probe(&self) {} }\n",
                "../app/port.rs": "pub(crate) use super::evolution::TaskPort as TaskEvolution;\n",
                "../app/evolution/ledger.rs":
                    "pub(crate) struct TaskPort<'a>(pub(crate) &'a OrbitRuntime);\n"
                    "impl TaskEvolutionPort for TaskPort<'_> { fn project_task_checkpoint_costs(&self) {} }\n",
            }, rejected=False)

        with self.named_case("grouped_direct_commented_quoted_and_within_job_imports"):
            for module in ("unit::distributed", "unit::pull_drain"):
                self.check_rows([(relative, f"use {tree};\n") for relative, tree in (
                    ("../app/run/worker.rs", f"super::super::super::{{{module}::Probe}}"),
                    ("../app/run/worker.rs", f"super::super::super::{{\n    RunOwnerLiveness,\n    {module}::{{Probe}},\n}}"),
                    ("../app/run/pipeline/exec/mod.rs", f"super::super::super::super::{{{module}::Probe}}"),
                    ("../app/run/resume/pr_repair/adoption.rs", f"super::super::super::super::super::{{{module}::Probe}}"),
                    ("../app/run/worker.rs", f"super::{{super::{{super::{module}::Probe}}}}"),
                )], rejected=True)
            for batch in (
                [("../app/task/probe.rs", "use crate::{OrbitRuntime, app::run::JobStuff};\n"),
                 ("../app/task/probe_nested.rs", "use crate::app::{\n    task::{Command},\n    run::Other,\n};\n")],
                [("../app/review/probe.rs", "use crate::{OrbitRuntime, app::codebase::Probe};\n")],
                [("probe.rs", "use crate::{OrbitRuntime, adapter::Probe};\n")],
                [("probe.rs", "use crate::{\n    OrbitRuntime,\n    adapter::{Probe},\n};\n")],
                [("../app/run/worker.rs", f"use crate::{module}::Probe;\n") for module in ("unit::distributed", "unit::pull_drain")],
                [("../app/run/worker.rs", f"use super::super::super::{module}::Probe;\n") for module in ("unit::distributed", "unit::pull_drain")],
            ):
                self.check_rows(batch, rejected=True)
            for relative, source in (
                ("contract/probe.rs", "use crate::{Other, repository::Probe};\n"),
                ("driver/file/probe.rs", "use crate::{Other, driver::sqlite::Probe};\n"),
                ("driver/sqlite/probe.rs", "use crate::{Other, migrate::{Probe}};\n"),
            ):
                with self.subTest(relative=relative):
                    self.check_rows([(relative, source)], rejected=True, base=self.store)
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
            self.check_rows([
                ("../app/task/probe.rs", "use crate::{OrbitRuntime, app::task::contracts::Probe};\n"),
                ("../app/task/probe_comment.rs", "// use crate::{app::run::Probe};\n"),
                ("../app/run/resume/pr_repair/adoption.rs", "use super::super::super::{RunOwnerLiveness, run_owner_liveness};\n"),
                ("../app/run/worker.rs", "use super::{distributed::Probe, super::unit::pull_drain::Other};\n"),
                ("../app/run/resume/pr_repair/adoption.rs", "use super::super::super::{distributed::Probe};\n"),
            ] + [
                (f"{owner}/worker.rs", source + "\n")
                for owner, module in (("../app/run", "super::unit::distributed"), ("../app/task", "super::app::review"))
                for tree in (f"super::super::{{{module}::Probe}}",)
                for source in (
                    f"// use {tree};", f"/* use {tree}; */", f'const NOTE: &str = "use {tree};";',
                    f'const NOTE: &str = "\\\" use {tree};";', f'const NOTE: &str = r"use {tree};";',
                    f'const NOTE: &str = r##"\" # use {tree};"##;', f'const NOTE: &[u8] = br#"use {tree};"#;',
                )
            ], rejected=False)
            self.check_files({
                relative: "use crate::unit::distributed::Probe;\nuse crate::unit::pull_drain::Other;\n"
                          "fn probe() { let _: Option<Probe> = None; }\n"
                for relative in ("../app/run/tests/worker.rs", "../app/run/tests.rs")
            }, rejected=False)

    def test_linked_scan_roots_report_layer_and_relative_imports(self):
        # [ORB-33867, ORB-33940] Linked scan roots keep their logical module path.
        def check_layout(root, guard, env):
            unit = root / "crates/orbit-core/src/unit"
            linked = root / "outside-unit"
            unit.rename(linked)
            unit.symlink_to(linked, target_is_directory=True)
            caller = linked / "task_quality/worker.rs"
            caller.parent.mkdir(parents=True, exist_ok=True)
            caller.write_text("fn drive(rt: &OrbitRuntime) {\n    crate::adapter::owner::fresh_owner_probe(rt);\n}\n")
            (root / "crates/orbit-core/src/adapter/owner.rs").write_text("pub(crate) fn fresh_owner_probe(rt: &OrbitRuntime) {}\n")
            self.assert_guard_rejected((f"{unit / 'task_quality/worker.rs'}:2:",), env=env, guard=guard)

        with self.subTest(layout="ordinary"):
            check_layout(self.root, self.guard, self.env)
        with self.subTest(layout="src-ancestor"):
            nested_root = self.root / "src/checkout"
            nested_guard, nested_env = dependency_guard_fixture.prepare_guard_workspace(nested_root)
            check_layout(nested_root, nested_guard, dict(os.environ, **nested_env))
        with self.subTest(layout="linked-outside-checkout"):
            checkout = self.root / "checkout"
            guard, env_updates = dependency_guard_fixture.prepare_guard_workspace(checkout)
            app = checkout / "crates/orbit-core/src/unit"
            linked = self.root / "external-copy/src/unit"
            linked.parent.mkdir(parents=True)
            app.rename(linked)
            app.symlink_to(linked, target_is_directory=True)
            (linked / "worker.rs").write_text("use super::super::adapter::Owner;\n")
            self.assert_guard_rejected((f"{app / 'worker.rs'}:1:",), env=dict(os.environ, **env_updates), guard=guard)

    def test_orbit_store_layer_and_facade_direction(self):
        # Claim, task, boundary, migrate, facade and super-relative rules in
        # orbit-store [ORB-33053, ORB-33084, ORB-33166, ORB-33167, ORB-39287].
        with self.named_case("claim_rules_and_root_exports_across_layers"):
            claim_layers = (
                ("boundary", "super::super", True, "use crate::contract::Probe;\n"),
                ("repository", "super::super", True, "use crate::contract::Probe;\n"),
                ("contract", "super::super", False, "use orbit_types::Probe;\n"),
                ("driver/file", "super::super::super", False, "use crate::contract::Probe;\n"),
                ("driver/sqlite", "super::super::super", False, "use crate::contract::Probe;\n"),
            )
            for layer, climb, include_globs, legal in claim_layers:
                with self.subTest(layer=layer):
                    rejected = [
                        (f"{layer}/direct.rs", "use crate::claim::TaskCoordination;\n"),
                        (f"{layer}/root.rs", "use crate::TaskCoordination;\n"),
                        (f"{layer}/root_group.rs", "use crate::{Other, AdmissionCall};\n"),
                        (f"{layer}/root_inline.rs", "fn probe() { crate::admission_refusal(); }\n"),
                        (f"{layer}/root_super.rs", f"use {climb}::TaskCoordination;\n"),
                        (f"{layer}/super_claim.rs", f"use {climb}::claim::Probe;\n"),
                    ]
                    accepted = [(f"{layer}/legal.rs", legal), (f"{layer}/comment.rs", "// use crate::TaskCoordination;\n")]
                    if include_globs:
                        rejected += [
                            (f"{layer}/glob.rs", "pub use crate::*;\nfn probe(_: &TaskCoordination) {}\n"),
                            (f"{layer}/glob_group.rs", "use crate::{Other, *};\n"),
                            (f"{layer}/glob_super.rs", "pub use super::super::*;\n"),
                        ]
                        accepted += [
                            (f"{layer}/root_lower.rs", "use crate::{Store, StoreTx};\n"),
                            (f"{layer}/glob_lower.rs", "pub use crate::contract::*;\n"),
                            (f"{layer}/glob_self.rs", "mod tests { use super::*; }\n"),
                            (f"{layer}/glob_comment.rs", "// pub use crate::*;\n"),
                        ]
                    self.check_rows(rejected, rejected=True, base=self.store)
                    self.check_rows(accepted, rejected=False, base=self.store)
            self.check_rows([
                ("driver/sqlite/grouped_claim.rs", "use crate::{Other, claim::TaskCoordination};\n"),
                ("repository/task_bundle/probe.rs", "use crate::claim::TaskCoordination;\n"),
                ("repository/task_bundle/super_probe.rs", "use super::super::super::claim::Probe;\n"),
                ("repository/tests/probe.rs", "use crate::claim::TaskCoordination;\n"),
                ("claim/task_probe.rs", "use crate::task::Probe;\n"),
            ], rejected=True, base=self.store)
            self.check_rows([
                ("claim/own.rs", "use crate::TaskCoordination;\nuse crate::boundary::Probe;\n"),
                ("claim/boundary.rs", "use crate::boundary::TaskCommitBoundary;\n"),
            ], rejected=False, base=self.store)

        with self.named_case("task_store_boundary_and_migrate_direction"):
            self.check_rows([
                *(row for layer in ("contract", "driver/file", "driver/sqlite", "repository", "boundary", "claim")
                  for row in ((f"{layer}/task_path.rs", "use crate::task::TaskV2Store;\n"),
                              (f"{layer}/task_root.rs", "use crate::TaskV2Store;\n"))),
                ("contract/task_grouped.rs", "use crate::{Other, TaskHistoryRepository};\n"),
                ("driver/file/boundary_root.rs", "use crate::TaskCommitBoundary;\n"),
                ("repository/boundary_path.rs", "use crate::boundary::TaskCommitBoundary;\n"),
                ("repository/boundary_root.rs", "use crate::TaskCommitBoundary;\n"),
                ("repository/boundary_grouped.rs", "use crate::{Other, AdmissionCall};\n"),
                ("repository/task_bundle/boundary_root.rs", "use crate::TaskCommitBoundary;\n"),
                ("repository/task_bundle/boundary_path.rs", "use crate::boundary::TaskCommitBoundary;\n"),
                ("task/direct.rs", "use crate::migrate::Probe;\n"),
                ("task/grouped.rs", "use crate::{Other, migrate::Probe};\n"),
                ("task/inline.rs", "fn check() { crate::migrate::Probe; }\n"),
                ("task/super_probe.rs", "use super::super::migrate::Probe;\n"),
                ("task/inner.rs", "mod inner {\n    use super::super::super::migrate::Probe;\n}\n"),
            ], rejected=True, base=self.store)
            self.check_rows([
                ("contract/own_task.rs", "use super::task::Probe;\n"),
                ("repository/driver.rs", "use crate::driver::sqlite::Probe;\n"),
                ("repository/root_store.rs", "use crate::Store;\n"),
                ("repository/task_bundle/contract.rs", "use crate::contract::Probe;\n"),
                ("boundary/repository.rs", "use crate::repository::Probe;\n"),
                ("boundary/driver.rs", "use crate::driver::file::Probe;\n"),
                ("task/lower.rs", "use crate::claim::Probe;\n"),
                ("task/boundary.rs", "use crate::boundary::Probe;\n"),
                ("task/root_store.rs", "use crate::Store;\n"),
                ("task/comment.rs", "// use crate::migrate::Probe;\n"),
                ("task/tests/probe.rs", "use crate::migrate::Probe;\n"),
            ], rejected=False, base=self.store)

        with self.named_case("super_relative_crate_paths"):
            self.check_rows([
                ("probe.rs", "use super::super::adapter::Probe;\n"),
                ("nested/probe.rs", "use super::super::super::adapter::Probe;\n"),
                ("grouped.rs", "use super::super::{adapter::Probe};\n"),
                ("inline.rs", "fn probe() { super::super::adapter::Probe; }\n"),
            ], rejected=True)
            self.check_rows([("probe.rs", "use super::adapter::Probe;\n"),
                             ("kept.rs", "use super::super::std::io::Probe;\n")], rejected=False)
            self.check_rows([
                ("contract/probe.rs", "use super::super::repository::Probe;\n"),
                ("contract/driver.rs", "use super::super::driver::Probe;\n"),
                ("driver/file/probe.rs", "use super::super::super::driver::sqlite::Probe;\n"),
                ("driver/file/store.rs", "use super::super::super::Store;\n"),
                ("driver/file/tx.rs", "use super::super::super::StoreTx;\n"),
                ("driver/sqlite/probe.rs", "use super::super::super::repository::Probe;\n"),
                ("driver/sqlite/file.rs", "use super::super::super::driver::file::Probe;\n"),
            ], rejected=True, base=self.store)
            self.check_rows([("driver/file/probe.rs", "use super::super::super::contract::Probe;\n")],
                            rejected=False, base=self.store)

        with self.named_case("store_and_file_store_facades"):
            common_facade_rejected = (
                "use crate::boundary::TaskCommitBoundary;", "use crate::TaskCommitBoundary;",
                "use crate::claim::TaskCoordination;", "use crate::task::TaskV2Store;",
                "use crate::TaskV2Store;", "use crate::migrate::Probe;", "use crate::{Other, migrate::Probe};",
            )
            self.check_rejected_exact_rows(self.store, self.exact_for("store.rs", common_facade_rejected + (
                "fn check(_: &crate::TaskCoordination) {}",
                "use crate::{AdmissionCall, TaskCoordination};",
                "fn check() { crate::admission_refusal(); }",
                "fn check() { crate::migrate::Probe; }",
            )))
            self.check_rejected_exact_rows(self.store, self.exact_for(
                "file_store.rs", common_facade_rejected + ("use crate::TaskCoordination;",),
            ))
            self.check_files({
                "store.rs":
                    "use crate::contract::AuditEventInsertParams;\nuse crate::repository::audit::AuditEventRepository;\n"
                    "// crate::claim, TaskCoordination and crate::migrate are not facade dependencies.\n",
                "file_store.rs":
                    "use crate::driver::file::Probe;\nuse crate::repository::Probe;\n"
                    "// crate::claim, TaskCoordination and crate::migrate are not facade dependencies.\n",
            }, rejected=False, base=self.store)

        with self.named_case("lower_layers_cannot_import_facades"):
            facade_sources = (
                "use crate::store::Snapshot;", "use crate::Snapshot;", "use crate::Tx;",
                "use crate::file_store::FileStore;", "use crate::FileStore;",
                "use crate::FileSnapshot;", "use crate::FileTx;", "use crate::AutoTaskStore;",
            )
            for layer in ("contract", "driver/file", "driver/sqlite"):
                with self.subTest(layer=layer):
                    self.check_rows([(f"{layer}/facade{index}.rs", source + "\n")
                                     for index, source in enumerate(facade_sources)],
                                    rejected=True, base=self.store)
            self.check_rows([
                ("contract/facade_grouped.rs", "use crate::{Other, Snapshot};\n"),
                ("contract/facade_inline.rs", "fn check() { crate::FileStore; }\n"),
                ("contract/store_root.rs", "use crate::Store;\n"),
                ("contract/store_tx.rs", "use crate::StoreTx;\n"),
                ("driver/file/facade_grouped.rs", "use crate::{Other, file_store::FileStore};\n"),
                ("driver/file/facade_inline.rs", "fn check() { crate::AutoTaskStore; }\n"),
                ("driver/sqlite/facade_grouped.rs", "use crate::{Other, store::Snapshot};\n"),
                ("driver/sqlite/facade_inline.rs", "fn check() { crate::FileSnapshot; }\n"),
            ], rejected=True, base=self.store)
            self.check_rows([
                ("contract/comment.rs", "// use crate::store::Snapshot;\n"),
                ("driver/file/comment.rs", "// use crate::FileStore;\n"),
                ("driver/sqlite/store_root.rs", "use crate::Store;\n"),
                ("driver/sqlite/store_tx.rs", "use crate::StoreTx;\n"),
                ("driver/sqlite/store_grouped.rs", "use crate::{Store, StoreTx};\n"),
                ("driver/sqlite/store_inline.rs", "fn check() { crate::Store; }\n"),
                ("driver/sqlite/comment.rs", "// use crate::file_store::FileStore;\n"),
            ], rejected=False, base=self.store)

        with self.named_case("retired_orbit_store_fs_path"):
            retired = self.store / "fs"
            retired.mkdir()
            try:
                self.assert_guard_rejected(
                    (f"retired orbit-store ownership path still exists: {retired}",),
                    check_stderr_empty=False,
                )
            finally:
                retired.rmdir()

    # Every caller of the shared `super::` scanner outside named-path mode, as
    # `(file, supers at file depth that reach the forbidden name, name)`.
    INLINE_DEPTH_CALLERS = (
        ("migrate/probe.rs", 2, "adapter"), ("app/task/probe.rs", 3, "app::run"),
        ("unit/distributed/probe.rs", 3, "app::experiment"), ("app/agent/probe.rs", 2, "experiment"),
        ("app/task/probe.rs", 3, "app::agent"), ("app/review/probe.rs", 3, "app::codebase"),
        ("unit/backlog_forecast/probe.rs", 3, "app::codebase"), ("app/codebase/probe.rs", 3, "unit::backlog_forecast"),
        ("unit/workspace/sync.rs", 3, "bootstrap"), ("adapter/tool_host/operation.rs", 3, "composition"),
        ("runtime/probe.rs", 2, "migrate"),
    )
    INLINE_DEPTH_CONFIG_CALLERS = (
        ("operation/probe.rs", 2, "layering"), ("crew/probe.rs", 2, "registry"),
        ("layering/probe.rs", 2, "store"), ("registry/probe.rs", 2, "resolved"), ("resolved/probe.rs", 2, "layering"),
    )
    INLINE_DEPTH_ENGINE_CALLERS = (
        ("context/probe.rs", 2, "activity_job"), ("executor/automation/probe.rs", 3, "activity_job"),
        ("activity_job/cli_runner/probe.rs", 2, "DECLARED_FAILURE_EVIDENCE_KEY"),
    )
    INLINE_DEPTH_CORE_CALLERS = (
        ("app/resident/probe.rs", 3, "app::routine"), ("app/review/probe.rs", 3, "unit::landing"),
        ("app/task/probe.rs", 3, "app::review"), ("app/run/worker.rs", 3, "app::review"),
        ("app/automation/probe.rs", 3, "app::auto_task"), ("app/automation/probe.rs", 3, "app::review"),
        ("unit/distributed/probe.rs", 3, "unit::pull_drain"), ("app/run/worker.rs", 3, "unit::distributed"),
    )
    INLINE_DEPTH_STORE_CALLERS = (
        ("contract/probe.rs", 2, "repository"), ("driver/file/probe.rs", 3, "driver::sqlite"),
        ("driver/sqlite/probe.rs", 3, "repository"),
    )

    @staticmethod
    def inline_chain(supers, name):
        return "mod inner {\n    use " + "super::" * supers + name + "::Probe;\n}\n"

    def inline_depth_bases(self):
        return (
            (self.core, self.INLINE_DEPTH_CALLERS + self.INLINE_DEPTH_CORE_CALLERS),
            (self.config, self.INLINE_DEPTH_CONFIG_CALLERS),
            (self.engine, self.INLINE_DEPTH_ENGINE_CALLERS),
            (self.store, self.INLINE_DEPTH_STORE_CALLERS),
        )

    def test_inline_module_super_depth_across_all_scanner_callers(self):
        # An inline `mod inner` is one module deeper than its file: `supers + 1`
        # escapes to the forbidden module, while `supers` stays inside it.
        single_files = (
            ("crates/orbit-core/src/unit/tag_instruction.rs", 2, "app::experiment"),
            ("crates/orbit-engine/src/sandbox_spawn.rs", 1, "activity_job"),
            ("crates/orbit-config/src/alias.rs", 1, "layering"),
            ("crates/orbit-config/src/seeding.rs", 1, "store"),
            ("crates/orbit-config/src/resolved/compatibility.rs", 2, "store"),
        )
        for rejected, delta, case_name in ((True, 1, "inline_module_child_escape_rejected"),
                                           (False, 0, "inline_module_sibling_path_accepted")):
            with self.named_case(case_name):
                for base, callers in self.inline_depth_bases():
                    self.check_rows([(relative, self.inline_chain(supers + delta, name))
                                     for relative, supers, name in callers], rejected=rejected, base=base)
                extra = "super::" if rejected else ""
                extra_rows = [
                    ("../app/task/probe.rs", f"mod outer {{ mod inner {{ use {extra}super::super::super::super::app::run::Probe; }} }}\n"),
                    ("../app/task/body.rs", f"mod inner {{ fn probe() {{ {extra}super::super::super::app::run::step(); }} }}\n"),
                    ("../app/run/grouped.rs", f"mod inner {{ use super::{{{extra}super::super::{{unit::pull_drain::Probe}}}}; }}\n"),
                ]
                if rejected:
                    extra_rows.append(("../app/task/grouped.rs",
                                       "mod inner { use super::super::super::super::{app::automation::Probe}; }\n"))
                self.check_rows(extra_rows, rejected=rejected)
                exact = {relative: self.inline_chain(supers + delta, name) for relative, supers, name in single_files}
                if rejected:
                    result = self.assert_guard_rejected(files=exact)
                    for relative in exact:
                        with self.subTest(file=relative):
                            self.assertIn(f"{self.root / relative}:2:", result.stdout)
                else:
                    self.check_files(exact, rejected=False, base=self.root)

    def test_inline_module_and_macro_super_depth(self):
        # Lexical depth across inline modules, unicode names, function-local
        # mods, and macro forms [ORB-26522, ORB-26562, ORB-26563, ORB-26580,
        # ORB-26589, ORB-26595, ORB-26602].
        check_fn = "pub fn check() { let _ = __SUPERS__::adapter::Probe; }"

        def pair(name, template, ok_supers, escape_supers):
            return ((f"{name}_ok.rs", template.replace("__SUPERS__", ok_supers)),
                    (f"{name}_escape.rs", template.replace("__SUPERS__", escape_supers)))

        def keep_macro(opening, closing, semi):
            return (f"pub fn probe() {{\n    macro_rules! keep {{ ($item:item) => {{ $item }}; }}\n"
                    f"    keep!{opening}mod inner {{ {check_fn} }}{closing}{semi}\n    inner::check();\n}}\n")

        def forward_macro(opening, closing, semi):
            return (f"pub fn probe() {{\n    macro_rules! forward {{ (mod $name:ident {{ $item:item }}) => {{ $item }}; }}\n"
                    f"    forward!{opening}mod envelope {{ use __SUPERS__::adapter::Probe; }}{closing}{semi}\n    let _ = Probe;\n}}\n")

        large_items = "".join(f"    pub const C{index}: usize = {index};\n" for index in range(260))
        paired = [
            pair("inline_use", "mod nested { use __SUPERS__::adapter::Probe; }\n", "super::super", "super::super::super"),
            pair("inline_body", "mod nested { fn probe() { __SUPERS__::adapter::Probe; } }\n", "super::super", "super::super::super"),
            pair("unicode_mod", "mod détours { use __SUPERS__::adapter::Probe; fn probe() { let _ = Probe; } }\n",
                 "super::super", "super::super::super"),
            pair("fn_local_mod",
                 "mod outer { fn local() { mod inner { use __SUPERS__::adapter::Probe; fn probe() { let _ = Probe; } } } }\n",
                 "super::super::super", "super::super::super::super"),
            pair("fn_local_fn", "mod outer { fn local() { fn inner() { use __SUPERS__::adapter::Probe; } } }\n",
                 "super::super", "super::super::super"),
            pair("never_local_mod", f"pub fn probe() -> ! {{ mod inner {{ {check_fn} }} loop {{}} }}\n",
                 "super::super", "super::super::super"),
            pair("forward_parens", forward_macro("(", ")", ";"), "super", "super::super"),
            pair("keep_braces", keep_macro(" { ", " }", ""), "super::super", "super::super::super"),
            pair("keep_parens", keep_macro("(", ")", ";"), "super::super", "super::super::super"),
            pair("keep_brackets", keep_macro("[", "]", ";"), "super::super", "super::super::super"),
            pair("rewrap", f"macro_rules! rewrap {{ (mod $name:ident {{ $item:item }}) => {{ pub mod $name {{ $item }} }}; }}\n"
                           f"rewrap!(mod inner {{ {check_fn} }});\n", "super::super", "super::super::super"),
            pair("named_wrap", f"macro_rules! named {{ ($n:ident, $i:item) => {{ mod $n {{ $i }} }}; }}\n"
                               f"named!(outer, mod inner {{ {check_fn} }});\n",
                 "super::super::super", "super::super::super::super"),
            pair("dual_wrap", f"macro_rules! dual {{ (mod $n:ident {{ $i:item }}) => {{ mod $n {{ $i }} mod other {{ $i }} }}; }}\n"
                              f"dual!(mod inner {{ {check_fn} }});\n", "super::super", "super::super::super"),
            pair("mix_wrap", f"macro_rules! mix {{ ($n:ident, $i:item) => {{ mod $n {{ $i }} mod other {{ $i }} }}; }}\n"
                             f"mix!(outer, {check_fn});\n", "super::super", "super::super::super"),
            pair("keep_tt_large", f"macro_rules! keep_tt {{ ($($t:tt)*) => {{ $($t)* }}; }}\nkeep_tt! {{\n{large_items}"
                                  f"    mod inner {{ {check_fn} }}\n}}\n", "super::super", "super::super::super"),
        ]
        either_def = "macro_rules! either { (mod $name:ident { $item:item }) => { $item }; ($item:item) => { $item }; }\n"
        ok_fn = check_fn.replace("__SUPERS__", "super::super")
        accepted = [ok for ok, _ in paired] + [
            ("paren_block_local_mod.rs", f"pub fn probe() {{ let _ = ({{ mod inner {{ {ok_fn} }} 1 }}); }}\n"),
            ("keep_tt_ok.rs", f"macro_rules! keep_tt {{ ($($t:tt)*) => {{ $($t)* }}; }}\nkeep_tt! {{ mod inner {{ {ok_fn} }} }}\n"),
            ("keep_many_ok.rs", f"macro_rules! keep_many {{ ($($item:item)*) => {{ $($item)* }}; }}\n"
                                f"keep_many! {{ const N: usize = {{ 1 }}; mod inner {{ {ok_fn} }} }}\n"),
            ("keep_gated_ok.rs", f"macro_rules! gate {{ ($meta:meta, $item:item) => {{ #[cfg($meta)] $item }}; }}\n"
                                 f"gate!(all(), mod inner {{ {ok_fn} }});\n"),
            ("wrap_outer_ok.rs", "macro_rules! wrap_outer { ($item:item) => { mod outer { $item } }; }\n"
                                 f"wrap_outer!(mod inner {{ {check_fn.replace('__SUPERS__', 'super::super::super')} }});\n"),
            ("either_item_arm_ok.rs", f"{either_def}either!(pub fn check() {{ mod inner {{ {ok_fn} }} }});\n"),
            ("external_cfg_if_ok.rs", f"external_macros::cfg_if! {{ if #[cfg(all())] {{ mod inner {{ {ok_fn} }} }} }}\n"),
        ]
        rejected = [escape for _, escape in paired] + [
            ("forward_braces_escape.rs", forward_macro(" { ", " }", "").replace("__SUPERS__", "super::super")),
            ("forward_brackets_escape.rs", forward_macro("[", "]", ";").replace("__SUPERS__", "super::super")),
            ("discard_mod_escape.rs", "pub fn probe() { macro_rules! discard { ($($t:tt)*) => {}; } discard!(mod fake { use super::super::adapter::Probe; }); }\n"),
            ("stringify_wrapper_escape.rs", "pub fn probe() { macro_rules! to_str { ($item:item) => { const S: &str = stringify!($item); }; } to_str!(mod fake { use super::super::adapter::Probe; }); }\n"),
            ("stringify_builtin_escape.rs", "pub fn probe() { let _ = stringify!(mod fake { use super::super::adapter::Probe; }); }\n"),
            ("either_strip_arm_escape.rs", f"{either_def}either!(mod envelope {{ use super::super::adapter::Probe; }});\n"),
            ("forwarded_strip_escape.rs",
             "pub fn probe() {\n    macro_rules! forward { (mod $name:ident { $item:item }) => { $item }; }\n"
             "    macro_rules! outer { ($($t:tt)*) => { forward!($($t)*); }; }\n"
             "    outer!(mod envelope { use super::super::adapter::Probe; });\n}\n"),
        ]
        self.check_edge_rule("inline_and_macro_super_depth", rejected=rejected, accepted=accepted)

    def test_orbit_tools_direction(self):
        # Builtin [ORB-26107], mcp/plugin registry, github_auth/gh_budget [ORB-38723],
        # context/plugin [ORB-39282], and plugin/mcp_result [ORB-32023].
        rules = (
            ("tools_builtin_grouped_imports", self.tools, self.rows_for("quota_probe.rs", (
                "use crate::{builtin as adapters};", "use crate::{r#builtin as adapters};",
                "use crate::{OrbitTool, r#builtin as adapters};",
                "use crate::{\n    OrbitTool,\n    r#builtin::{Probe},\n};",
            )), (), [("quota_probe.rs", "use crate::{r#builtins as adapters, r#builtin_probe::Probe};\n")], None, None),
            ("tools_mcp_and_plugin_registry", self.tools, [
                (f"{module}/nested/probe.rs", source + "\n")
                for module in ("mcp", "plugin")
                for source in ("use crate::ToolRegistry;", "use crate::registry as catalog;",
                               "use super::super::{r#ToolRegistry as Registry};",
                               "use crate::*; fn probe(_: &ToolRegistry) {}",
                               'fn probe() { super::super::registry::builtin_mcp_rules("example"); }')
            ], (), [
                ("mcp/probe.rs", '// use crate::registry;\nconst NOTE: &str = "crate::ToolRegistry";\n'),
                ("plugin/tests/probe.rs", "use crate::ToolRegistry;\n"),
            ], None, None),
            ("tools_github_auth_and_budget_leaf", self.tools, [
                (f"github_auth/{name}.rs", source + "\n")
                for name in ("app", "nested/probe")
                for source in ("fn probe() { crate::github_quota::store::budget_spent(d); }",
                               "use crate::github_quota::gh_request_deadline;",
                               "use crate::{github_quota::store::monotonic_now};",
                               "fn probe() { super::super::github_quota::store::budget_spent(d); }")
            ], (), [
                ("github_auth/app.rs", "fn probe() { crate::gh_budget::budget_spent(d); }\n"),
                ("github_auth/mod.rs", '// crate::github_quota::store::budget_spent\nconst NOTE: &str = "crate::github_quota::store";\n'),
                ("github_auth/tests/mod.rs", "use crate::github_quota::with_fixed_clock;\n"),
            ], None, {"gh_budget.rs": "use std::time::Instant;\n"}),
            ("tools_gh_budget_leaf_exact", self.tools, (), self.exact_for("gh_budget.rs", (
                "use crate::github_quota::store::budget_spent;", "use crate::github_auth::bind_gh_environment;",
                "use crate::{github_quota::store};",
            )), (), {"gh_budget.rs": 'use orbit_exec::ExecRequest;\n// use crate::github_quota::store;\nconst NOTE: &str = "crate::github_auth";\n'}, None),
            ("tools_context_cannot_name_plugin", self.tools, (), self.exact_for("context.rs", (
                "pub struct Probe { pub caller: Option<crate::plugin::BrokeredCaller> }",
                "use super::plugin::BrokerCall;", "use crate::{host, plugin::PluginProgramGrants};",
            )), (), {"context.rs": 'pub struct Probe { pub caller: Option<BrokeredCaller> }\n// crate::plugin::BrokeredCaller\nconst NOTE: &str = "crate::plugin";\n'}, None),
            ("tools_plugin_mcp_result_cannot_name_mcp_backend", self.tools / "plugin", (), self.exact_for("mcp_result.rs", (
                "use super::mcp::McpBackend;", "use super::{mcp::McpBackend};",
                "use super::McpBackend;", "use super::{McpBackend};", "use crate::plugin::McpBackend;",
                "fn probe() { super::mcp::read(); }", "fn probe() { super::McpBackend; }",
            )), (), {"mcp_result.rs": 'use super::envelope::plugin_error;\nuse orbit_common::OrbitError;\n// use super::McpBackend;\nconst NOTE: &str = "super::mcp::McpBackend";\n'}, None),
        )
        for name, base, rejected, rejected_exact, accepted, accepted_files, shared in rules:
            self.check_edge_rule(name, base=base, rejected=rejected, rejected_exact=rejected_exact,
                                 accepted=accepted, accepted_files=accepted_files, shared=shared)

    def test_orbit_common_direction(self):
        self.check_edge_rule(
            "common_error_cannot_name_fs", base=self.common,
            rejected=self.rows_for("error/probe.rs", (
                "use crate::fs::io::FileLockTimeout;", "pub use crate::fs::file_lock::FileLockHolderInfo;",
                "use crate::{env::Env, fs::{io::is_readonly_or_access_error}};",
                "use crate::fs as filesystem;", "fn probe() { crate::fs::io::is_readonly_or_access_error; }",
            )) + [("error/kind/probe.rs", "use super::super::super::fs::io::FileLockTimeout;\n")],
            accepted=self.rows_for("error/probe.rs", (
                "use crate::error::FileLockTimeout;", "use std::fs;", "// use crate::fs::io::FileLockTimeout;",
            )),
        )
        self.check_edge_rule(
            "common_security_cannot_name_test_env", base=self.common,
            rejected=self.rows_for("security/probe.rs", (
                "fn probe() { crate::test_env::scoped_env_active(); }",
                "pub(crate) use crate::test_env::scoped_env_active;",
                "use crate::{env::Env, test_env::{scoped}};",
            )) + [("security/redaction/probe.rs", "use super::super::super::test_env::scoped;\n")],
            accepted=self.rows_for("security/probe.rs", (
                "fn probe() { crate::env::scoped_env_active(); }", "// crate::test_env was the old owner.",
            )),
        )
        with self.named_case("common_root_cannot_reexport_fs_or_test_env"):
            for source in (
                "pub use fs::io::FileLockTimeout;\n", "pub(crate) use crate::test_env::scoped;\n",
                "pub use {\n    env::Env,\n    fs::io::FileLockTimeout,\n};\n",
                "pub use crate::fs as filesystem;\n", "pub use self::test_env::*;\n",
                "pub use std::fs as std_fs;\npub use fs::io::FileLockTimeout;\n",
            ):
                with self.subTest(source=source):
                    self.check_files({"lib.rs": source}, rejected=True, base=self.common)
            for accepted_lib in (
                "pub mod fs;\npub mod test_env;\npub use env::Env;\n",
                "pub mod fs;\npub mod test_env;\nuse std::fs as std_fs;\npub(crate) use ::std::{fs as std_fs_group, io};\n",
            ):
                self.check_files({"lib.rs": accepted_lib}, rejected=False, base=self.common)

    def test_orbit_config_direction(self):
        # Registry, resolved, crew_defaults, domain modules, and document leaf [ORB-22452, ORB-22707].
        rules = (
            ("config_registry_cannot_name_resolved", False, self.rows_for("registry/settings/snapshot.rs", (
                "use crate::resolved::default_crews;", "use crate::{resolved::default_crews, raw::Probe};",
                "use super::super::super::resolved::Probe;", "use crate::ResolvedConfig;",
                "fn probe() { crate::resolved::default_crews(); }",
                "use crate::{CompatibilityConfigKey, CompatibilityConfigKeyDisposition, RETIRED_SYSTEM_CREW, "
                "RETIRED_SYSTEM_CREW_WARNING, compatibility_config_keys_at, compatibility_config_keys_present, "
                "disabled_crew_message, executor_host_os, names_retired_system_crew};",
                "use crate::executor_host_os;", "use crate::disabled_crew_message;",
                "fn probe() { crate::executor_host_os(); }", "fn probe() { crate::disabled_crew_message(); }",
            )), (), (), {"registry/settings/snapshot.rs": "use crate::crew_defaults::builtin_default_crews;\n"}),
            ("config_resolved_cannot_name_layering", False, [
                ("resolved/config.rs", "use crate::layering::load_layered_resolved;\n"),
                ("resolved/config.rs", "use crate::layering::{load_layered_resolved};\n"),
                ("resolved/config.rs", "use crate::{layering::{self, load_layered_resolved}, raw::Probe};\n"),
                ("resolved/crew.rs", "use crate::layering as layered;\n"),
                ("resolved/crew.rs", "use super::super::layering::load::Probe;\n"),
                ("resolved/execution_env.rs", "use crate::load_effective_config;\n"),
                ("resolved/compatibility.rs", "use crate::{EffectiveConfigValue, ConfigFallback};\n"),
                ("resolved/mod.rs", "fn probe() { let _ = crate::layering::load_layered_resolved; }\n"),
            ], (), [
                ("layering/load.rs", "use crate::resolved::{ResolvedConfig, warn_compatibility_keys};\n"),
                ("layering/load.rs", "impl ResolvedConfig { pub fn load() {} }\n"),
                ("resolved/config.rs", "use crate::config_document;\n"),
                ("resolved/config.rs", "// use crate::layering::load_layered_resolved;\n"),
                ("resolved/config.rs", 'const NOTE: &str = "crate::layering::load_layered_resolved";\n'),
            ], None),
            ("config_crew_defaults_leaf", True, (), self.exact_for("crew_defaults.rs", (
                "use crate::resolved::Probe;", "use super::registry::Probe;", "use crate::raw::Probe;",
                "use toml::Value;", "fn probe() -> toml::Value { toml::Value::Boolean(true) }",
                "fn probe() { let _ = serde_json::Value::Null; }",
                'fn probe() { let _ = serde::de::value::Error::custom(""); }',
            )), (), {"crew_defaults.rs":
                     "use std::collections::BTreeMap;\nuse orbit_common::model_defaults::{\n    A, B,\n};\n"
                     "use orbit_types::identity::{Crew, CrewAssignment};\n"}),
            ("config_domain_modules_cannot_name_registry", False, [
                ("crew/ladder.rs", "use crate::ConfigSnapshot;\n"),
                ("crew/performance.rs", "impl crate::ConfigSnapshot {}\n"),
                ("operation/policy.rs", "use crate::registry::ConfigSnapshot;\n"),
                ("operation/layer.rs", "use super::super::registry::read_optional;\n"),
                ("provider_limit/policy.rs", "use crate::{ConfigSnapshot, CrewPerformancePolicy};\n"),
                ("provider_limit/budget.rs", "fn probe() { let _ = &crate::CONFIG_KEY_REGISTRY; }\n"),
            ], [
                ("alias.rs", "use crate::registry::read_optional;\n", 1),
                ("seeding.rs", "use crate::{describe_config_key, raw::Probe};\n", 1),
            ], [
                ("crew/ladder.rs", "use crate::config_document;\n"),
                ("operation/policy.rs", "use super::crew::ReviewCrewPool;\n"),
                ("provider_limit/policy.rs", "use crate::CrewPerformancePolicy;\n"),
            ], {"alias.rs": "use crate::config_document;\n"}),
            ("config_document_leaf", True, (), self.exact_for("document/paths.rs", (
                "use crate::registry::Probe;", "use super::raw::Probe;",
                "fn probe() { crate::document::io::read(); }", "use serde_json::Value;",
            )), (), {"document/paths.rs":
                     "use std::path::Path;\nuse orbit_common::OrbitError;\n"
                     "use orbit_common::security::redaction::redact_home_dir;\nuse serde::de::DeserializeOwned;\n"}),
        )
        for name, single_file, rejected, rejected_exact, accepted, accepted_files in rules:
            self.check_edge_rule(name, base=self.config, rejected=rejected, rejected_exact=rejected_exact,
                                 accepted=accepted, accepted_files=accepted_files, rg_single_file=single_file)

    def check_crate_edge(self, dependency, kind, target, rejected):
        manifest = self.root / "crates/orbit-core/Cargo.toml"
        (self.root / "metadata.json").write_text(json.dumps({
            "workspace_members": ["orbit-core"],
            "packages": [{"id": "orbit-core", "name": "orbit-core", "manifest_path": str(manifest),
                          "dependencies": [{"name": dependency, "kind": kind, "target": target}]}],
        }))
        if rejected:
            self.assert_guard_rejected()
        else:
            self.assert_guard_ok()

    def test_core_policy_edge_is_dev_only(self):
        # [ORB-22418] orbit-core -> orbit-policy is dev-only.
        for kind, target, rejected in (
            (None, None, True), ("build", None, True), (None, "cfg(unix)", True),
            ("dev", None, False), ("dev", "cfg(unix)", False),
        ):
            with self.subTest(kind=kind, target=target, rejected=rejected):
                self.check_crate_edge("orbit-policy", kind, target, rejected=rejected)

    def test_orbit_web_direction(self):
        # Lower modules [ORB-25492], host_tunnels/host_api_error [ORB-38722],
        # and api/helpers + api/workspaces [ORB-40291].
        self.check_edge_rule(
            "orbit_web_lower_modules", base=self.web,
            rejected=self.rows_for("state/up.rs", (
                "use crate::api::host_error_code;",
                "use crate::{state::DashboardState, api::host_error_code};",
                "fn probe() { crate::serve::build_state(); }",
            )),
            rejected_exact=[
                ("projections.rs", "use crate::api::tasks::reads;\n", 1),
                ("connect.rs", "use crate::serve::open_browser;\n", 1),
                ("host_tunnels.rs", "use crate::{serve::DEFAULT_DASHBOARD_PORT};\n", 1),
                ("health.rs", "fn probe() { crate::api::router(); }\n", 1),
                ("assets.rs", "use crate::serve::build_app;\n", 1),
                ("shutdown.rs", "use crate::serve::run_server;\n", 1),
                ("runtime_memo.rs", "use crate::api::routines::RoutineMemoKey;\n", 1),
                ("runtime_memo.rs", "use crate::serve::shutdown_signal;\n", 1),
            ],
            accepted=self.rows_for("state/down.rs", (
                "use crate::runtime_memo::RoutineMemoKey;",
                "// crate::api::host_error_code stays a comment",
                'const NOTE: &str = "crate::serve::build_state";',
            )),
            accepted_files={
                "connect.rs": "pub(crate) const DEFAULT_DASHBOARD_PORT: u16 = 7878;\n",
                "shutdown.rs": "use orbit_core::OrbitError;\n",
                "assets.rs": "use crate::state::DashboardState;\n",
                "host_tunnels.rs": "use crate::connect::DEFAULT_DASHBOARD_PORT;\n// api::forward is the HTTP side.\n",
                "projections.rs": "use crate::runtime_memo::TASK_RISKINESS_TTL;\n"
                                  '// use crate::api::tasks::reads;\nconst NOTE: &str = "crate::serve::shutdown_signal";\n',
                "health.rs": "fn probe() {}\n", "runtime_memo.rs": "use orbit_core::OrbitError;\n",
            },
        )
        self.check_edge_rule(
            "orbit_web_host_tunnels_and_host_api_error", base=self.web,
            rejected_exact=self.exact_for("host_tunnels.rs", (
                "use crate::state::HostApiErrorCode;",
                "use crate::{connect::DEFAULT_DASHBOARD_PORT, state::HostApiErrorCode};",
                "fn probe() { let _ = crate::state::HostApiErrorCode::InternalError; }",
            )) + self.exact_for("host_api_error.rs", (
                "use crate::state::HostTarget;", "use crate::api::host;", "use crate::serve::ServeArgs;",
                "use crate::host_tunnels::HostTunnels;", "fn probe() { crate::state::DashboardState::single; }",
            )),
            accepted_files={
                "host_tunnels.rs":
                    "use crate::host_api_error::HostApiErrorCode;\n// use crate::state::HostApiErrorCode;\n"
                    'const NOTE: &str = "crate::state::HostApiErrorCode";\nfn lock_state(state: u8) -> u8 { state }\n',
                "host_api_error.rs":
                    "use axum::http::StatusCode;\nuse orbit_common::OrbitError;\nuse serde::Serialize;\n"
                    '// crate::state::HostApiErrorCode moved here\nconst NOTE: &str = "crate::api::host";\n',
            },
        )
        self.check_edge_rule(
            "orbit_web_api_helpers_and_workspaces", base=self.web,
            rejected_exact=self.exact_for("api/helpers.rs", (
                "fn probe() { super::routines::authorization_denied(); }", "use super::{routines};",
            )) + self.exact_for("api/workspaces/list.rs", (
                "fn probe() { crate::api::tasks::create::binding_token(); }",
                "use crate::{api::{tasks::create}};", "use super::super::tasks::create;",
            )),
            accepted_files={
                "api/helpers.rs": "// super::routines is the handler side.\n",
                "api/workspaces/list.rs":
                    "use crate::api::blocking;\n// crate::api::tasks reads workspace identity from here.\n"
                    'const NOTE: &str = "crate::api::tasks";\n',
            },
        )
        for relative in ("runtime_memo.rs", "shutdown.rs", "host_api_error.rs", "api/helpers.rs", "api/workspaces"):
            with self.subTest(missing_web_path=relative):
                self.assert_missing_path_fails_closed(
                    self.web / relative, expect_missing_diag=True, missing_name=relative,
                )


class RunnerReportingTests(unittest.TestCase):
    """Runner checks that run serially after the concurrent cases.

    Cases here run one at a time in this process, so process-wide patches
    (`os`, `subprocess`, `threading`, `time`, module constants) belong here,
    never in `RelativeImportTests`, whose cases share one process on a
    `ThreadPoolExecutor`.
    """

    @contextmanager
    def _without_os_attrs(self, *names):
        with mock.patch.dict(os.__dict__):
            for name in names:
                os.__dict__.pop(name, None)
            yield

    def _make_case(self, method_name=DEFERRED_CASE, *, setup=False):
        case = RelativeImportTests(method_name)
        if setup:
            case.setUp()
            self.addCleanup(case.doCleanups)
        return case

    def test_unreaped_process_test_skips_without_waitid_or_wnowait(self):
        case = self._make_case("test_fixture_process_that_exited_unreaped_cannot_execute")
        for missing in ("waitid", "WNOWAIT"):
            with self.subTest(missing=missing), self._without_os_attrs(missing):
                with self.assertRaises(unittest.SkipTest):
                    RelativeImportTests.test_fixture_process_that_exited_unreaped_cannot_execute(case)

    def test_collector_alone_refuses_to_pass_without_batches(self):
        case = self._make_case()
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
        for expected in ("SKIP:", "/bin/bash is not installed", "skipped=1"):
            self.assertIn(expected, output.getvalue())

    def test_architecture_ratchet_uses_same_cfg_rules(self):
        spec = importlib.util.spec_from_file_location("architecture_ratchet", SCRIPTS / "check-architecture-ratchet.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        with tempfile.TemporaryDirectory(dir=SCRATCH_ROOT) as temp:
            root = Path(temp)
            path = root / "crates/example/src/lib.rs"
            path.parent.mkdir(parents=True)
            for condition, visible in (("all(test,)", False), ("all(test)", False),
                                       ("any(test, unix,)", True), ("any(test, unix)", True)):
                with self.subTest(condition=condition):
                    path.write_text(f"#[cfg({condition})]\nuse crate::edge::Probe;\n")
                    self.assertEqual("crate::edge::Probe" in module.rust_sources(root)[0].masked, visible)

    def test_fixture_launchers_without_exit_observation_primitive(self):
        case = self._make_case(setup=True)
        compiler = case.root / "rustc"
        compiler.write_text("#!/bin/bash\nprintf 'compiler out\\n'\nprintf 'compiler err\\n' >&2\n")
        compiler.chmod(0o755)
        case.guard = case.root / "guard.sh"
        case.guard.write_text("printf 'guard out\\n'\nprintf 'guard err\\n' >&2\n")
        env = dict(os.environ, PATH=f"{case.root}:{os.environ.get('PATH', '')}")
        for missing in ("waitid", "WNOWAIT"):
            with self.subTest(missing=missing), self._without_os_attrs(missing):
                with mock.patch.dict(os.environ, env), mock.patch(
                    __name__ + ".RUSTC_COMPILE_TIMEOUT_SECONDS", 2
                ), mock.patch(__name__ + ".GUARD_TIMEOUT_SECONDS", 2):
                    compiled, guard = case.compile_rustc_fixture([]), case.run_guard()
                self.assertEqual((compiled.returncode, compiled.stdout, compiled.stderr),
                                 (0, "compiler out\n", "compiler err\n"))
                self.assertEqual((guard.returncode, guard.stdout, guard.stderr),
                                 (0, "guard out\n", "guard err\n"))

    def test_fixture_timeout_keeps_group_owned_until_final_signal(self):
        case = self._make_case(setup=True)
        case.guard = case.root / "guard.sh"
        case.guard.write_text("exec /bin/sleep 10\n")
        signal_group = _signal_owned_group
        for fallback in (False, True):
            if not fallback and not (hasattr(os, "waitid") and hasattr(os, "WNOWAIT")):
                continue
            signals, reader_threads, joined_reader_threads = [], [], []
            thread_class, thread_join = threading.Thread, threading.Thread.join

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

            attrs = ("waitid",) if fallback else ()
            with self.subTest(fallback=fallback), self._without_os_attrs(*attrs):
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
                self.assertEqual((len(reader_threads), joined_reader_threads), (1, reader_threads))

    def test_fallback_exit_without_status_is_swept_and_reaped(self):
        case = self._make_case()
        scenarios = (
            ("killed leader",
             [sys.executable, "-c",
              "import os, signal, time; os.close(1); os.close(2); "
              "os.kill(os.getppid(), signal.SIGKILL); time.sleep(10)"],
             dict(os.environ), -signal.SIGKILL),
            ("startup failure", ["true"], dict(os.environ, PYTHONHOME="/nonexistent-orbit-probe"), None),
        )
        with self._without_os_attrs("waitid", "WNOWAIT"), mock.patch(__name__ + ".TERMINATION_GRACE_SECONDS", 0.03):
            for label, command, env, expected_returncode in scenarios:
                with self.subTest(scenario=label):
                    with _fixture_process(command, env=env) as process:
                        result = case._supervise_group(
                            process, command, timeout_seconds=1.5, timeout_message="fallback leader timed out",
                        )
                    if expected_returncode is None:
                        self.assertNotEqual(result.returncode, 0)
                    else:
                        self.assertEqual(result.returncode, expected_returncode)

    def test_fallback_exit_observes_finished_status_reader(self):
        thread = mock.Mock()
        thread.is_alive.return_value = False
        with self._without_os_attrs("waitid", "WNOWAIT"):
            for status in ([], [""], ["0"]):
                with self.subTest(status=status):
                    self.assertTrue(_leader_exited_without_reaping(mock.Mock(_fixture_status=(thread, status))))

    def test_supervisor_sweeps_group_before_reap_on_eof_and_clean_exit(self):
        for scenario in ("eof_after_term", "unknown_probe", "clean_exit"):
            with self.subTest(scenario=scenario):
                events, clock = [], {"now": 0.0}
                state = {"leader_exited": scenario == "clean_exit", "reaped": False}
                case = self._make_case("compile_rustc_fixture")

                class FakeProcess:
                    pid, returncode = 987654, None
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

                def fake_monotonic():
                    if scenario != "clean_exit" and ("killpg", int(signal.SIGTERM)) not in events:
                        clock["now"] += 0.05
                    return clock["now"]

                with (
                    mock.patch("os.killpg", side_effect=fake_killpg),
                    mock.patch("os.waitid", side_effect=fake_waitid, create=True),
                    mock.patch("os.P_PID", 1, create=True),
                    mock.patch("os.WNOWAIT", 0x1000000, create=True),
                    mock.patch("time.sleep", side_effect=lambda seconds: clock.__setitem__("now", clock["now"] + seconds)),
                    mock.patch("time.monotonic", side_effect=fake_monotonic),
                ):
                    if scenario == "clean_exit":
                        result = case._supervise_group(
                            FakeProcess(), ["rustc"], timeout_seconds=5, timeout_message="timed out",
                        )
                        self.assertEqual((result.returncode, result.stdout), (0, "ok\n"))
                        self.assertEqual(events, [("killpg", 0), ("killpg", int(signal.SIGKILL)), "wait"])
                    else:
                        with self.assertRaises(AssertionError) as raised:
                            case._supervise_group(
                                FakeProcess(), ["rustc"], timeout_seconds=0.05, timeout_message="rustc timed out",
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
            "import os, subprocess, sys\npid_path = sys.argv[1]\n"
            "sleeper = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])\n"
            "open(pid_path, 'w').write(str(sleeper.pid))\nos.write(2, b'warning: example\\xff\\n')\n"
        )
        real_popen = subprocess.Popen
        case = self._make_case("compile_rustc_fixture")
        case.guard, case.env = Path("guard.sh"), dict(os.environ)
        temporary = tempfile.TemporaryDirectory(prefix="capture-failure-", dir=SCRATCH_ROOT)
        self.addCleanup(temporary.cleanup)
        for name, launch in (("compiler", lambda: case.compile_rustc_fixture(["--version"])),
                             ("guard", lambda: case.run_guard())):
            with self.subTest(launcher=name):
                pid_path = Path(temporary.name) / f"{name}-grandchild.pid"
                with mock.patch.object(
                    subprocess, "Popen",
                    side_effect=lambda command, *args, **kwargs: real_popen([sys.executable, "-c", child, str(pid_path)], *args, **kwargs),
                ):
                    with self.assertRaises(AssertionError) as raised:
                        launch()
                self.assertIn("output capture failed", str(raised.exception))
                self.assertIn("stderr: UnicodeDecodeError", str(raised.exception))
                grandchild = int(pid_path.read_text())
                deadline, alive = time.monotonic() + GROUP_REAP_TIMEOUT_SECONDS, True
                while alive and time.monotonic() < deadline:
                    try:
                        os.kill(grandchild, 0)
                        time.sleep(0.02)
                    except ProcessLookupError:
                        alive = False
                self.assertFalse(alive, "capture failure left the process group running")

    def test_launchers_bound_cleanup_when_the_child_cannot_be_reaped(self):
        # Both launchers must fail within bounded waits once the second reap
        # times out and keep the ordinary timeout diagnostic (STD-03 §R17/R22).
        temporary = tempfile.TemporaryDirectory(prefix="reap-exhaustion-", dir=SCRATCH_ROOT)
        self.addCleanup(temporary.cleanup)
        fake = Path(temporary.name) / "rustc"
        fake.write_text("#!/bin/sh\nexec sleep 30\n")
        fake.chmod(0o755)
        owner, real_popen = threading.get_ident(), subprocess.Popen
        supervisors = [("native", False), ("fallback", True)] if (hasattr(os, "waitid") and hasattr(os, "WNOWAIT")) else [("fallback", True)]
        launchers = {
            "compile_rustc_fixture": lambda case: case.compile_rustc_fixture(["--version"], label="fixture", env=case.env),
            "run_guard": lambda case: case.run_guard(shell="sleep"),
        }
        for supervisor, fallback in supervisors:
            for stubborn in (True, False):
                for name, launch in launchers.items():
                    with self.subTest(supervisor=supervisor, launcher=name, stubborn=stubborn):
                        waits, spawned = [], []

                        class WatchedPopen(real_popen):
                            def __init__(self, args, *rest, **kwargs):
                                self.mine = threading.get_ident() == owner
                                super().__init__(args, *rest, **kwargs)
                                if self.mine:
                                    spawned.append(self)

                            def poll(self):
                                return None if (stubborn and self.mine) else super().poll()

                            def wait(self, timeout=None):
                                if not (stubborn and self.mine):
                                    return super().wait(timeout=timeout)
                                waits.append(timeout)
                                if timeout is None:
                                    raise AssertionError("unbounded wait on an unreapable child")
                                raise subprocess.TimeoutExpired(self.args, timeout)

                        case = self._make_case(name)
                        case.guard = "30"
                        case.env = dict(os.environ, PATH=os.pathsep.join((temporary.name, os.environ.get("PATH", ""))))
                        case.rustc_deadline_seconds = case.guard_deadline_seconds = 1
                        attrs = ("waitid", "WNOWAIT") if fallback else ()
                        try:
                            with self._without_os_attrs(*attrs), mock.patch.object(subprocess, "Popen", WatchedPopen):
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

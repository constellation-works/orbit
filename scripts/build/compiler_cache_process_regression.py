"""Deterministic identity-lifetime checks for embedded and shell process owners.

Run the actual embedded programs, and the port allocator's shell release and
cleanup, with intercepted signals. A reap makes the numeric PID a foreign
owner. No foreign process is signaled. The public compiler-cache test
entrypoint invokes these regression fixtures.
"""

from contextlib import redirect_stderr
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
import ctypes
import errno
import io
import json
import os
import shlex
import signal
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from guard_scratch import SCRATCH_ROOT


def group_lifetime_regression(root, namespace_source=None, watchdog_source=None,
                              anchor_failures=("eagain", "preexec")):
    namespace = (namespace_source or root / "scripts/build/test-compiler-cache-namespaces.sh").read_text()
    watchdog = (watchdog_source or root / "scripts/build/test-compiler-cache.sh").read_text()
    programs = [
        ("supervisor", namespace.split("<<'PYSUPERVISOR'\n", 1)[1].split("\nPYSUPERVISOR", 1)[0]),
        ("watchdog", watchdog.split("<<'PYTIMEOUT'\n", 1)[1].split("\nPYTIMEOUT", 1)[0]),
    ]
    for name, program in programs:
        cases = [(delayed, None) for delayed in (False, True)]
        if name == "supervisor":
            cases += [(delayed, failure) for failure in anchor_failures
                      for delayed in (False, True)]
        for delayed, anchor_failure in cases:
            with tempfile.TemporaryDirectory(prefix="group-lifetime-", dir=SCRATCH_ROOT) as tmp:
                state = dict(reserved=True, child=True, killed=False, clock=0, signals=0,
                             reaped=0, child_reaped=False)
                processes = []
                errors = io.StringIO()
                exited = False
                real_path = Path

                read_text = Path.read_text

                def model_read_text(path, *args, **kwargs):
                    if str(path).startswith("/proc/"):
                        if str(path) != "/proc/100/task/100/children":
                            return ""
                        return "101" + (" 103" if name == "supervisor" and len(processes) == 2 else "") + (" 102" if state["child"] and state["listed"] else "")
                    return read_text(path, *args, **kwargs)

                class Process:
                    pid = 101
                    returncode = None

                    def __init__(self, argv, **kwargs):
                        self.anchor = "stdin" in kwargs
                        if self.anchor:
                            if anchor_failure == "eagain":
                                raise OSError(errno.EAGAIN, "fixture anchor fork unavailable")
                            if anchor_failure == "preexec":
                                raise subprocess.SubprocessError("Exception occurred in preexec_fn.")
                            self.pid = 103
                        else:
                            assert not processes or not state["reserved"], "previous leader was not reaped"
                            # A delayed watchdog's adopted descendants are listed only after its leader exits.
                            state.update(reserved=True, child=True, killed=False, pending=False,
                                         listed=name != "watchdog" or not delayed, exited=not delayed,
                                         child_reaped=False)
                        self.code = 0
                        if name == "watchdog":
                            env = kwargs["env"]
                            scenario = env["NS_SCENARIO"]
                            self.code = 0 if scenario == "success" else 1
                            fixture = real_path(env["TMPDIR"]).parent
                            (fixture / "out").write_text("test-compiler-cache-namespaces: ok\n")
                            stages = {
                                "owner-timeout": ("server-side-shared-tcp", "C"),
                                "peer-timeout": ("server-side-shared-tcp", "D"),
                                "failure-cleanup": ("server-side-shared-tcp", "C"),
                                "warm-identical-source": ("warm-identical-source", "E"),
                            }
                            stage, participants = stages.get(scenario, (scenario, "CD"))
                            status = 143 if scenario == "failure-cleanup" else 124
                            server = ""
                            if stage in ("client-side-shared-tcp", "server-side-shared-tcp"):
                                server = (f"stage={stage} sccache_server_log=/fixture/server.log\n"
                                          f"sccache-server-log bytes=1 limit=4096\n"
                                          f"sccache-server-{stage}-end\n")
                            (fixture / "err").write_text("stubborn transport ready\n" + "".join(
                                f"stage={stage} participant={p} exit_status={status}\n" for p in participants) + server)
                            (fixture / "events").write_text("")
                        processes.append(self)

                    def poll(self):
                        if delayed and not state["killed"]:
                            return None
                        if self.returncode is None:
                            return self.wait()
                        return self.returncode

                    def wait(self, **kwargs):
                        if anchor_failure:
                            assert state["killed"], "unanchored leader reaped before the final group signal"
                        if self.anchor or len(processes) == 1 or name == "watchdog":
                            state["reserved"] = False
                        if self.returncode is None:
                            state["reaped"] += 1
                        self.returncode = self.code
                        if name == "watchdog":
                            # Reaping the leader ends its exit, so any adopted descendant must already be dead.
                            state.update(exited=True, listed=True, pending=False)
                            assert not state["child"], "watchdog reaped its leader while an adopted descendant was alive"
                        return self.code

                def monotonic():
                    state["clock"] += 0.05
                    return state["clock"]

                def waitid(kind, pid, options):
                    assert kind == os.P_PID and pid == 101
                    assert options & os.WNOWAIT, "exit observation must preserve the leader"
                    assert state["reserved"], "leader observed after losing its reservation"
                    if not state["exited"]:
                        return None
                    return SimpleNamespace(si_code=os.CLD_EXITED, si_status=processes[-1].code)

                def killpg(pid, sig):
                    assert pid == 101
                    assert state["reserved"], f"{name}: killpg reached a reused foreign process group"
                    state["signals"] += 1
                    if sig == signal.SIGKILL:
                        # The group signal does not reach adopted descendants, which live in their own groups.
                        state.update(killed=True, pending=True)

                def model_sleep(_seconds):
                    # A signaled leader exits at the next scheduling point; its descendants reparent then.
                    if state["pending"]:
                        state.update(pending=False, exited=True, listed=True)

                def kill(pid, sig):
                    assert pid in (101, 102)
                    if pid == 102 and sig == signal.SIGKILL:
                        state["child"] = False

                def waitpid(pid, options):
                    assert pid != -1, "generic reap can release the leader before the last signal"
                    assert pid == 102, "leader must be reaped only after group cleanup"
                    if not state["child"]:
                        state["child_reaped"] = True
                    return (102, 0) if not state["child"] else (0, 0)

                argv = ([name, "1", str(Path(tmp) / "cancel"), "transport"] if name == "supervisor" else
                        [name, "namespace-script", tmp, "home", "bin", "sccache"])
                with patch.multiple(os, create=True, **{
                        key: getattr(os, key, fallback) for key, fallback in
                        [("P_PID", 1), ("WEXITED", 4), ("WNOWAIT", 0x1000000), ("CLD_EXITED", 1)]}), \
                        patch("subprocess.Popen", Process), patch("os.waitid", waitid, create=True), \
                        patch("os.waitpid", waitpid), patch("os.killpg", killpg), patch("os.kill", kill), \
                        patch("os.getpid", return_value=100), patch("pathlib.Path.read_text", model_read_text), \
                        patch("ctypes.CDLL", return_value=SimpleNamespace(prctl=lambda *_: 0)), \
                        patch("time.monotonic", monotonic), patch("time.sleep", model_sleep), \
                        patch.dict(os.environ, {"NS_REAL_CARGO": "cargo", "NS_REAL_HOME": "home"}), \
                        patch.object(sys, "platform", "linux"), patch.object(sys, "argv", argv), \
                        redirect_stderr(errors):
                    try:
                        exec(compile(program, name, "exec"), {})
                    except SystemExit as error:
                        exited = True
                        expected = 125 if anchor_failure else (124 if delayed else 0)
                        assert name == "supervisor" and error.code == expected, error
                    except subprocess.TimeoutExpired:
                        assert name == "watchdog" and delayed
                    except (OSError, subprocess.SubprocessError) as error:
                        raise AssertionError(f"{anchor_failure}: startup failure escaped cleanup: {state}") from error
                if anchor_failure:
                    assert exited, "anchor startup failure did not exit nonzero"
                    diagnostic = "fixture anchor fork unavailable" if anchor_failure == "eagain" else "preexec_fn"
                    assert diagnostic in errors.getvalue(), "anchor startup failure was not reported"
                assert state["signals"] > 0 and state["reaped"] == len(processes)
                assert not state["reserved"] and not state["child"] and state["child_reaped"], state
                print(f"group-lifetime: {name} delayed={delayed} anchor_failure={anchor_failure} passed")


def _extract_shell_function(source, name):
    header = f"{name}() {{"
    start = source.index(header)
    end = source.index("\n}\n", start)
    return source[start:end + 2]


def _allocator_shell_functions(source):
    """Release and cleanup, plus the shared reaper once the fix adds one."""
    chunks = []
    if "\nreap_port_allocator() {" in source or source.startswith("reap_port_allocator() {"):
        chunks.append(_extract_shell_function(source, "reap_port_allocator"))
    chunks.append(_extract_shell_function(source, "release_port"))
    chunks.append(_extract_shell_function(source, "cleanup"))
    return "\n".join(chunks)


def _signal_lines(trace):
    return [line for line in trace.splitlines() if line.startswith("SIGNAL ")]


def _line_mentions_pid(line, pid):
    return pid in line.replace("=", " ").split()


def _run_allocator_shell(functions, body, timeout):
    """Run extracted allocator functions. Every kill is intercepted."""
    with tempfile.TemporaryDirectory(prefix="allocator-identity-", dir=SCRATCH_ROOT) as tmp:
        directory = Path(tmp)
        guard = directory / "bin"
        guard.mkdir()
        kill = guard / "kill"
        kill.write_text("#!/bin/sh\nprintf 'KILLCALL %s\\n' \"$*\" >>\"${TRACE:?}\"\nexit 0\n")
        kill.chmod(0o755)
        trace = directory / "trace"
        script = directory / "run.sh"
        # Shell braces must not go through an f-string. Only the exported paths
        # are interpolated, then concatenated with the extracted functions.
        header = (
            "set -euo pipefail\n"
            + f"export TRACE={shlex.quote(str(trace))}\n"
            + f"export CASE_DIR={shlex.quote(str(directory))}\n"
            + f"export PATH={shlex.quote(str(guard))}:$PATH\n"
            + "cd \"$CASE_DIR\"\n"
            + "enable -n kill\n"
            + "wait() {\n"
            + "  printf 'wait %s\\n' \"$*\" >>\"$TRACE\"\n"
            + "  builtin wait \"$@\"\n"
            + "}\n"
            + "kill() {\n"
            + "  printf 'KILLCALL %s\\n' \"$*\" >>\"$TRACE\"\n"
            + "  if [[ \"${1:-}\" == \"-0\" ]]; then\n"
            + "    return 1\n"
            + "  fi\n"
            + "  printf 'SIGNAL %s\\n' \"$*\" >>\"$TRACE\"\n"
            + "  return 0\n"
            + "}\n"
        )
        script.write_text(header + functions + "\n" + body)
        completed = subprocess.run(
            ["bash", str(script)],
            check=False,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
        logged = trace.read_text() if trace.exists() else ""
        if completed.returncode != 0:
            raise AssertionError(
                f"allocator shell exited {completed.returncode}\n"
                f"{completed.stdout}\n{completed.stderr}\n{logged}"
            )
        return completed.stdout, logged


def _assert_no_delivered_signal(trace, message):
    delivered = _signal_lines(trace)
    assert not delivered, f"{message}\n" + "\n".join(delivered)


def participant_identity_regression(root, scratch, home, fixture_bin, sccache):
    """EXIT after a completed/reused participant must never signal its number.

    Drive the public namespace script with the same transport fixtures as its
    diagnostic controls. Bash's environment hook models reuse immediately
    after waiting for the first real participant. Every shell signal is
    intercepted; no PID churn or foreign process is involved.
    """
    fixture = scratch / "participant-identity"
    (fixture / "scratch").mkdir(parents=True)
    hook = fixture / "bash-env"
    # Bash 3.2 reads BASH_ENV before $0 names the script, so each stand-in
    # checks $0 when it is called and is the builtin in any other shell.
    hook.write_text(r'''
in_namespace_script() { [[ "$0" == */test-compiler-cache-namespaces.sh ]]; }
kill() {
  in_namespace_script || { builtin kill "$@"; return; }
  printf 'SIGNAL %s\n' "$*" >>"$NS_IDENTITY_TRACE"
  return 0
}
wait() {
  in_namespace_script || { builtin wait "$@"; return; }
  if [[ "${1:-}" == 424242 ]]; then
    printf 'wait foreign-number marker=%s\n' "$(test -f "${LOGFILES[0]}.cancel" && echo present)" >>"$NS_IDENTITY_TRACE"
    return 127
  fi
  local status=0
  builtin wait "$@" || status=$?
  if [[ -z "${identity_reused:-}" ]]; then
    identity_reused=1
    PIDS[0]=424242
    printf 'completed participant reaped; number now foreign\n' >>"$NS_IDENTITY_TRACE"
    exit 1
  fi
  return "$status"
}
''')
    env = dict(HOME=str(home), PATH=f"{fixture_bin}:/usr/bin:/bin",
               TMPDIR=str(fixture / "scratch"), ORBIT_COMPILER_CACHE_BIN=str(sccache),
               ORBIT_COMPILER_CACHE_REQUIRE_NS="1", NS_REAL_CARGO=os.environ["NS_REAL_CARGO"],
               NS_REAL_HOME=os.environ["NS_REAL_HOME"], NS_DIAGNOSTIC_EVENTS=str(fixture / "events"),
               BASH_ENV=str(hook), NS_IDENTITY_TRACE=str(fixture / "trace"),
               ORBIT_COMPILER_CACHE_NS_WAIT_SECONDS="2")
    child = subprocess.run([str(root / "scripts/build/test-compiler-cache-namespaces.sh")],
                           env=env, capture_output=True, text=True, timeout=10)
    trace = (fixture / "trace").read_text()
    assert child.returncode == 1, (child.returncode, child.stdout, child.stderr)
    assert "completed participant reaped; number now foreign" in trace, trace
    _assert_no_delivered_signal(trace, "namespace EXIT cleanup signaled a reused participant number")
    assert "wait foreign-number marker=present" in trace, trace
    assert "stage=isolated-daemon participant=C exit_status=127" in child.stderr, child.stderr
    assert "participant=D exit_status=" in child.stderr, child.stderr
    assert not list((fixture / "scratch").iterdir()), "namespace scratch survived cleanup"
    print("participant-identity: public namespace EXIT after completed/reused participant passed")


def allocator_identity_regression(root):
    """Exited or reused allocator PIDs are never signaled.

    The intercepted kill admits numeric reuse. Release still publishes the
    marker and reaps the owned child. Participant cleanup uses markers too.
    A live allocator must close its socket and exit within a finite bound.
    """
    source_path = root / "scripts/build/test-compiler-cache-namespaces.sh"
    source = source_path.read_text()
    functions = _allocator_shell_functions(source)
    foreign = "424242"
    participant = "424243"

    # The liveness probe observes the owned allocator has exited and admits
    # reuse of its number. A later delivered signal would hit that foreign owner.
    exited = f"""
owner=exited
kill() {{
  if [[ "${{1:-}}" == "-0" ]]; then
    printf 'probe pid=%s owner=%s -> ESRCH; reuse admitted\\n' "$2" "$owner" >>"$TRACE"
    owner=foreign
    return 1
  fi
  printf 'SIGNAL args=%s owner=%s\\n' "$*" "$owner" >>"$TRACE"
  return 0
}}
HOLD_RELEASE="$CASE_DIR/release-marker"
HOLD_PID={foreign}
release_port
if [[ -f "$CASE_DIR/release-marker" ]]; then
  printf 'marker=present\\n'
else
  printf 'marker=missing\\n'
fi
printf 'cleared_pid=%s cleared_release=%s\\n' "$HOLD_PID" "$HOLD_RELEASE"
"""
    stdout, trace = _run_allocator_shell(functions, exited, timeout=10)
    assert "marker=present" in stdout, stdout
    assert "cleared_pid= cleared_release=" in stdout, stdout
    assert any(line == f"wait {foreign}" for line in trace.splitlines()), trace
    _assert_no_delivered_signal(trace, "release_port signaled a PID after reuse was admitted")
    print("allocator-identity: release exited-reused passed")

    # A successful liveness probe does not reserve the PID. Replacing the
    # unconditional kill with check-then-signal still delivers to a foreign owner.
    probed = f"""
owner=owned
sleep() {{ :; }}
kill() {{
  if [[ "${{1:-}}" == "-0" ]]; then
    printf 'probe pid=%s owner=%s\\n' "$2" "$owner" >>"$TRACE"
    owner=foreign
    return 0
  fi
  printf 'SIGNAL args=%s owner=%s\\n' "$*" "$owner" >>"$TRACE"
  return 0
}}
HOLD_RELEASE="$CASE_DIR/release-marker"
HOLD_PID={foreign}
release_port
if [[ -f "$CASE_DIR/release-marker" ]]; then
  printf 'marker=present\\n'
else
  printf 'marker=missing\\n'
fi
printf 'cleared_pid=%s cleared_release=%s\\n' "$HOLD_PID" "$HOLD_RELEASE"
"""
    stdout, trace = _run_allocator_shell(functions, probed, timeout=10)
    assert "marker=present" in stdout, stdout
    assert "cleared_pid= cleared_release=" in stdout, stdout
    _assert_no_delivered_signal(
        trace, "release_port signaled a PID after a liveness probe relinquished it")
    print("allocator-identity: release check-then-signal passed")

    # EXIT cleanup of an already reaped allocator must not signal its number.
    # Participant teardown and failure diagnostics stay in place.
    cleanup_model = f"""
report_participants() {{ printf 'report-participants\\n' >>"$TRACE"; }}
rm() {{ printf 'rm %s\\n' "$*" >>"$TRACE"; }}
kill() {{
  printf 'SIGNAL args=%s owner=foreign-after-reap\\n' "$*" >>"$TRACE"
  return 0
}}
HOLD_RELEASE="$CASE_DIR/release-marker"
HOLD_PID={foreign}
PIDS=({participant})
LOGFILES=("$CASE_DIR/participant")
STATUSES=()
WORKDIR="$CASE_DIR/owned-scratch"
mkdir -p "$WORKDIR"
set +e
false
cleanup
if [[ -f "$CASE_DIR/release-marker" ]]; then
  printf 'marker=present\\n'
else
  printf 'marker=missing\\n'
fi
"""
    stdout, trace = _run_allocator_shell(functions, cleanup_model, timeout=10)
    assert "marker=present" in stdout, stdout + trace
    _assert_no_delivered_signal(trace, "cleanup must cancel participants without numeric signals")
    assert not any(line.startswith("SIGNAL ") and _line_mentions_pid(line, foreign) for line in trace.splitlines()), trace
    assert "report-participants" in trace, trace
    assert any(line.startswith("rm ") and "owned-scratch" in line for line in trace.splitlines()), trace
    print("allocator-identity: cleanup foreign-allocator passed")

    live_functions = "\n".join((
        _extract_shell_function(source, "alloc_port"),
        functions,
    ))
    live = r"""
fail() { printf 'fail %s\n' "$*" >&2; exit 1; }
release_one() {
  local label="$1"
  alloc_port
  local port="$ALLOC_PORT" marker="$HOLD_RELEASE"
  release_port
  python3 -c 'import socket,sys
s=socket.socket()
s.bind(("127.0.0.1", int(sys.argv[1])))
print(s.getsockname()[1])' "$port" >/dev/null
  printf 'released %s port=%s marker=%s\n' "$label" "$port" "$marker"
}
WORKDIR="$CASE_DIR/work"
mkdir -p "$WORKDIR"
release_one client-side-shared-tcp
release_one server-side-shared-tcp
alloc_port
saved="$HOLD_PID"
port="$ALLOC_PORT"
PIDS=(424243)
LOGFILES=("$CASE_DIR/participant")
STATUSES=()
cleanup
python3 -c 'import socket,sys
s=socket.socket()
s.bind(("127.0.0.1", int(sys.argv[1])))
print(s.getsockname()[1])' "$port" >/dev/null
if [[ -d "$WORKDIR" ]]; then
  printf 'workdir-survived\n' >&2
  exit 1
fi
printf 'cleanup-reaped pid=%s port=%s\n' "$saved" "$port"
"""
    started = time.monotonic()
    stdout, trace = _run_allocator_shell(live_functions, live, timeout=15)
    elapsed = time.monotonic() - started
    assert elapsed < 8, f"allocator release exceeded the finite bound: {elapsed:.3f}s"
    assert "released client-side-shared-tcp " in stdout, stdout
    assert "released server-side-shared-tcp " in stdout, stdout
    assert "cleanup-reaped " in stdout, stdout
    allocator_pids = []
    for line in stdout.splitlines():
        if line.startswith("cleanup-reaped "):
            allocator_pids.append(line.split("pid=", 1)[1].split()[0])
    assert allocator_pids and allocator_pids[0].isdigit(), stdout
    owned = allocator_pids[0]
    assert not any(line.startswith("SIGNAL ") and _line_mentions_pid(line, owned) for line in trace.splitlines()), trace
    _assert_no_delivered_signal(trace, "live allocator cleanup must not signal participant numbers")
    print(f"allocator-identity: shared-tcp release and cleanup passed elapsed={elapsed:.3f}s")


def _extract_hold_wait_python(source):
    """Extract the embedded Python waiter script from run_ns_hold."""
    fn = _extract_shell_function(source, "run_ns_hold")
    marker = 'python3 -c "'
    start = fn.index(marker) + len(marker)
    end = fn.index('\n" "$DONE_FILE"', start)
    return fn[start:end]


def _direct_children(pid, exclude=()):
    if sys.platform != "linux":
        return []
    excluded = set(exclude)
    task_root = Path(f"/proc/{pid}/task")
    try:
        task_children = [task / "children" for task in task_root.iterdir()]
    except OSError:
        task_children = [task_root / str(pid) / "children"]
    if not task_children:
        task_children = [task_root / str(pid) / "children"]
    children = []
    seen = set()
    for children_path in task_children:
        try:
            for token in children_path.read_text().split():
                child = int(token)
                if child not in seen and child not in excluded:
                    seen.add(child)
                    children.append(child)
        except (FileNotFoundError, ProcessLookupError, PermissionError, ValueError):
            continue
    return children


def _enable_subreaper():
    if sys.platform != "linux":
        return None
    libc = ctypes.CDLL(None, use_errno=True)
    prev = ctypes.c_int(0)
    if libc.prctl(37, ctypes.byref(prev), 0, 0, 0) != 0:  # PR_GET_CHILD_SUBREAPER
        raise OSError(ctypes.get_errno(), "cannot read child subreaper state")
    if prev.value == 0 and libc.prctl(36, 1, 0, 0, 0) != 0:  # PR_SET_CHILD_SUBREAPER
        raise OSError(ctypes.get_errno(), "cannot enable child subreaper")
    return (libc, prev.value)


def _restore_subreaper(state):
    if state is None:
        return
    libc, prev = state
    if prev == 0:
        libc.prctl(36, 0, 0, 0, 0)  # PR_SET_CHILD_SUBREAPER


def _leader_exit_status(process, use_waitid):
    if use_waitid:
        info = os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT)
        if info is None:
            return None
        return info.si_status if info.si_code == os.CLD_EXITED else -info.si_status
    return process.poll()


def _read_bounded_text(path, limit=1024 * 1024):
    if not path.exists():
        return ""
    with open(path, "rb") as fh:
        data = fh.read(limit + 1)
    if len(data) > limit:
        data = data[:limit]
        return data.decode("utf-8", errors="replace") + "\n[truncated]"
    return data.decode("utf-8", errors="replace")


def _run_hold_entrypoint(cmd, env, stdout_path, stderr_path, timeout,
                         grace_seconds=1.0, reap_seconds=3.0,
                         before_terminate=None, ready=None,
                         startup_seconds=60.0, clock=time.monotonic):
    """Run the namespace entrypoint in its own session and reap its full tree.

    On timeout or error, terminate the process group (SIGTERM -> grace ->
    SIGKILL) and adopt/reap any reparented descendants (such as payload shells,
    waiters, and group anchors that supervisors started in separate groups)
    before returning or raising TimeoutExpired (STD-03 §R11, §R12, §R13, §R18).

    With ``ready``, ``timeout`` starts when ``ready()`` first returns true.
    Until then ``startup_seconds`` bounds the wait, and an entrypoint that exits
    or overruns it raises AssertionError after the same cleanup (STD-03 §R17).
    ``clock`` drives these two deadlines only; cleanup uses real time.
    """
    subreaper = _enable_subreaper()
    preexisting = set(_direct_children(os.getpid()))
    use_waitid = hasattr(os, "waitid") and hasattr(os, "WNOWAIT") and hasattr(os, "CLD_EXITED")
    timed_out = False
    setup_failure = None
    returncode = None
    reaped_clean = False

    try:
        with open(stdout_path, "w") as out_f, open(stderr_path, "w") as err_f:
            process = subprocess.Popen(
                cmd, env=env, stdout=out_f, stderr=err_f, start_new_session=True)
            try:
                deadline = None if ready is not None else clock() + timeout
                startup_deadline = clock() + startup_seconds
                while True:
                    returncode = _leader_exit_status(process, use_waitid)
                    if returncode is not None:
                        if deadline is None:
                            setup_failure = f"entrypoint exited with status {returncode}"
                        break
                    if deadline is None:
                        if ready():
                            deadline = clock() + timeout
                        elif clock() >= startup_deadline:
                            setup_failure = f"not ready within {startup_seconds:g}s"
                            break
                    elif clock() >= deadline:
                        timed_out = True
                        if before_terminate is not None:
                            before_terminate(process.pid)
                        break
                    time.sleep(0.02)
            finally:
                if process.returncode is None:
                    grace_end = time.monotonic() + grace_seconds
                    reap_end = grace_end + reap_seconds
                    terminated = set()
                    group_termed = False
                    group_killed = False
                    while True:
                        children = _direct_children(
                            os.getpid(), exclude=preexisting | {process.pid})
                        leader_status = _leader_exit_status(process, use_waitid)
                        if not timed_out and leader_status is not None and not children:
                            if returncode is None:
                                returncode = leader_status
                            break
                        if time.monotonic() >= grace_end:
                            if not group_killed:
                                try:
                                    os.killpg(process.pid, signal.SIGKILL)
                                except ProcessLookupError:
                                    pass
                                group_killed = True
                            for pid in children:
                                try:
                                    os.kill(pid, signal.SIGKILL)
                                except ProcessLookupError:
                                    pass
                        else:
                            if not group_termed:
                                try:
                                    os.killpg(process.pid, signal.SIGTERM)
                                except ProcessLookupError:
                                    pass
                                group_termed = True
                            for pid in children:
                                if pid in terminated:
                                    continue
                                try:
                                    os.kill(pid, signal.SIGTERM)
                                    terminated.add(pid)
                                except ProcessLookupError:
                                    pass
                        for pid in children:
                            try:
                                os.waitpid(pid, os.WNOHANG)
                            except ChildProcessError:
                                pass
                        leader_status = _leader_exit_status(process, use_waitid)
                        remaining = _direct_children(
                            os.getpid(), exclude=preexisting | {process.pid})
                        if leader_status is not None and not remaining:
                            if returncode is None:
                                returncode = leader_status
                            break
                        if time.monotonic() >= reap_end:
                            raise AssertionError(
                                f"hold-payload fixture could not reap descendants: {remaining}")
                        time.sleep(0.01)
                    # Sweep the group while the leader still reserves its pgid.
                    if not group_killed:
                        try:
                            os.killpg(process.pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                    leader_rc = process.wait(timeout=1)
                    if returncode is None:
                        returncode = leader_rc
                else:
                    if returncode is None:
                        returncode = process.returncode
                if sys.platform == "linux":
                    stragglers = _direct_children(os.getpid(), exclude=preexisting)
                    assert not stragglers, (
                        f"hold-payload fixture left live or zombie children: {stragglers}")
                reaped_clean = True
    finally:
        if reaped_clean:
            _restore_subreaper(subreaper)

    stdout = _read_bounded_text(stdout_path)
    stderr = _read_bounded_text(stderr_path)
    if setup_failure:
        raise AssertionError(
            f"hold-payload fixture setup was not reached: {setup_failure}\n"
            f"stdout:\n{stdout}\nstderr:\n{stderr}")
    if timed_out:
        raise subprocess.TimeoutExpired(cmd, timeout, output=stdout, stderr=stderr)
    return subprocess.CompletedProcess(cmd, returncode, stdout=stdout, stderr=stderr)


def hold_payload_regression(root, scratch, home):
    """Execute the real run_ns_hold payload through the public namespace entrypoint.

    Verifies:
    - Marker polling starts no child sleep process on each poll (STD-03 §R17).
    - A raised WAIT_TIMEOUT (> 300s) is forwarded to bwrap and bounds the
      waiter without releasing early at 300s.
    - Both client-side shared-TCP participants still signal completion, hold
      until their peer's build finishes, and retain their build status on error.
    - A server-side owner failure with a nonzero compile-request count reports
      the owner failure without launching D, while a successful owner still
      launches D and checks its expected missing-artifact failure.
    - When the entrypoint outlives the fixture timeout (for example when a
      peer marker never appears), TimeoutExpired is still raised and every
      supervisor, payload shell, waiter, and anchor is terminated and reaped
      before the fixture returns (STD-03 §R11, §R12, §R18). That timeout starts
      once both hold waiters are ready, and setup that never gets there fails
      as a setup failure (STD-03 §R17).
    """
    source_path = root / "scripts/build/test-compiler-cache-namespaces.sh"
    source = source_path.read_text()
    wait_py = _extract_hold_wait_python(source)

    # 1. Verify the extracted Python waiter respects a raised deadline (> 300s)
    #    rather than expiring early at the default 300s limit.
    for release_at in (350.0, None):
        clock = {"now": 0.0}
        seen = {"exists": False}

        def fake_monotonic():
            return clock["now"]

        def fake_sleep(dt):
            clock["now"] += dt
            if release_at is not None and clock["now"] >= release_at:
                seen["exists"] = True

        def fake_isfile(_path):
            return seen["exists"]

        timed_out = False
        with patch("time.monotonic", fake_monotonic), \
                patch("time.sleep", fake_sleep), \
                patch("os.path.isfile", fake_isfile), \
                patch.object(sys, "argv", ["wait", "/fixture/done", "600"]):
            try:
                exec(compile(wait_py, "run_ns_hold_wait", "exec"), {})
            except SystemExit as err:
                assert err.code == 124, f"unexpected waiter exit {err.code}"
                timed_out = True

        if release_at is not None:
            assert not timed_out, f"waiter timed out early at {clock['now']:.2f}s (before 350s)"
            assert 350.0 <= clock["now"] < 351.0, clock["now"]
        else:
            assert timed_out, "waiter did not exit 124 when marker never arrived"
            assert clock["now"] >= 600.0, f"waiter expired early at {clock['now']:.2f}s"
    print("hold-payload: raised WAIT_TIMEOUT (600s) waiter bounds passed")

    # 2. Drive the public namespace entrypoint with a stub bwrap that executes
    #    the real /bin/bash -c payload with stub cargo, sccache, and sleep.
    def write_exec(path, text):
        path.write_text(text)
        path.chmod(0o755)

    def append_line_helper():
        return (
            "def log_line(path, line):\n"
            "    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)\n"
            "    try:\n"
            "        os.write(fd, (line + '\\n').encode())\n"
            "    finally:\n"
            "        os.close(fd)\n"
        )

    def run_entrypoint(label, wait_seconds, fail_stage="", fail_participant="",
                       fail_exit="0", peer_delay="0", timeout=20,
                       break_waiter_marker=False, **hold_options):
        case_dir = scratch / f"hold-payload-{label}"
        outer_bin = case_dir / "outer-bin"
        payload_bin = case_dir / "payload-bin"
        case_scratch = case_dir / "scratch"
        outer_bin.mkdir(parents=True)
        payload_bin.mkdir(parents=True)
        case_scratch.mkdir(parents=True)
        events_path = case_dir / "events.jsonl"
        trace_path = case_dir / "trace.log"
        sleep_path = case_dir / "sleep.log"
        pids_path = case_dir / "pids.log"
        stdout_path = case_dir / "stdout.log"
        stderr_path = case_dir / "stderr.log"
        sccache_stub = case_dir / "sccache-stub"

        # Outer python3 symlink ensures the entrypoint finds the real interpreter.
        (outer_bin / "python3").symlink_to(sys.executable)

        if break_waiter_marker:
            # Intercept only the run_ns_hold waiter script so it polls a marker
            # that never appears, without mutating the repository script.
            write_exec(payload_bin / "python3", f"#!{sys.executable}\n"
                       "import os, sys\n"
                       + append_line_helper() +
                       "args = sys.argv[1:]\n"
                       "if len(args) >= 2 and args[0] == '-c' and 'while not os.path.isfile(path):' in args[1]:\n"
                       "    needle = 'path = sys.argv[1]\\n'\n"
                       "    assert needle in args[1], 'run_ns_hold waiter shape changed'\n"
                       "    args[1] = args[1].replace(needle, 'path = sys.argv[1] + str(1)\\n', 1)\n"
                       "    cs = os.environ.get('SCCACHE_CLIENT_SIDE', '')\n"
                       "    stage = ('server-side-shared-tcp' if cs == '0'\n"
                       "             else 'client-side-shared-tcp' if cs == '1'\n"
                       "             else 'other')\n"
                       "    log_line(os.environ['NS_HOLD_PIDS'], f'waiter {stage} {os.getpid()}')\n"
                       "real_python = os.environ['NS_HOLD_REAL_PYTHON']\n"
                       "os.execv(real_python, [real_python, *args])\n"
                       )

        write_exec(sccache_stub, "#!/usr/bin/env python3\n"
                   "import os, sys\n"
                   + append_line_helper() +
                   "target = os.environ.get('CARGO_TARGET_DIR', '')\n"
                   "participant = target[-1].upper() if target else '?'\n"
                   "cs = os.environ.get('SCCACHE_CLIENT_SIDE', '')\n"
                   "stage = ('server-side-shared-tcp' if cs == '0'\n"
                   "         else 'client-side-shared-tcp' if cs == '1'\n"
                   "         else 'warm-identical-source' if participant == 'E'\n"
                   "         else 'isolated-daemon')\n"
                   "if len(sys.argv) > 1 and sys.argv[1] == '--show-stats':\n"
                   "    print('Cache hits (Rust) 1')\n"
                   "    print('Compile requests 1', flush=True)\n"
                   "elif len(sys.argv) > 1 and sys.argv[1] == '--stop-server':\n"
                   "    log_line(os.environ['NS_HOLD_TRACE'], f'stop-server {stage} {participant}')\n"
                   )

        cargo_stub = (
            "#!/usr/bin/env python3\n"
            "import os, pathlib, sys, time\n"
            + append_line_helper() +
            "if len(sys.argv) > 1 and sys.argv[1] == 'generate-lockfile':\n"
            "    env = dict(os.environ, HOME=os.environ['NS_REAL_HOME'])\n"
            "    os.execve(os.environ['NS_REAL_CARGO'],\n"
            "              [os.environ['NS_REAL_CARGO'], 'generate-lockfile', '--offline'], env)\n"
            "target = pathlib.Path(os.environ['CARGO_TARGET_DIR'])\n"
            "participant = target.name[-1].upper()\n"
            "cs = os.environ.get('SCCACHE_CLIENT_SIDE', '')\n"
            "stage = ('server-side-shared-tcp' if cs == '0'\n"
            "         else 'client-side-shared-tcp' if cs == '1'\n"
            "         else 'warm-identical-source' if participant == 'E'\n"
            "         else 'isolated-daemon')\n"
            "fail_stage = os.environ.get('NS_HOLD_FAIL_STAGE', '')\n"
            "fail_participant = os.environ.get('NS_HOLD_FAIL_PARTICIPANT', '')\n"
            "fail_exit = int(os.environ.get('NS_HOLD_FAIL_EXIT', '0'))\n"
            "peer_delay = float(os.environ.get('NS_HOLD_PEER_DELAY', '0'))\n"
            "if stage == fail_stage and participant != fail_participant and peer_delay > 0:\n"
            "    time.sleep(peer_delay)\n"
            "if stage == fail_stage and participant == fail_participant:\n"
            "    log_line(os.environ['NS_HOLD_TRACE'], f'cargo-done {stage} {participant} exit={fail_exit}')\n"
            "    sys.exit(fail_exit)\n"
            "if stage == 'server-side-shared-tcp' and participant == 'D':\n"
            "    log_line(os.environ['NS_HOLD_TRACE'], f'cargo-done {stage} {participant} exit=42')\n"
            "    print('extern location does not exist', file=sys.stderr, flush=True)\n"
            "    sys.exit(42)\n"
            "(target / 'debug/deps').mkdir(parents=True, exist_ok=True)\n"
            "binary = target / 'debug/orbit_cache_probe'\n"
            "binary.touch()\n"
            "binary.chmod(0o700)\n"
            "(target / 'debug/deps/liborbit_cache_probe-fixture.rlib').touch()\n"
            "print('6' if participant == 'D' else '3', end='', flush=True)\n"
            "log_line(os.environ['NS_HOLD_TRACE'], f'cargo-done {stage} {participant} exit=0')\n"
        )
        write_exec(outer_bin / "cargo", cargo_stub)
        write_exec(payload_bin / "cargo", cargo_stub)

        # Any sleep invocation inside the hold payload logs its PID.
        write_exec(payload_bin / "sleep", "#!/usr/bin/env python3\n"
                   "import os, sys\n"
                   + append_line_helper() +
                   "log_line(os.environ['NS_HOLD_SLEEP_LOG'], f'{os.getpid()} ' + ' '.join(sys.argv[1:]))\n"
                   )

        write_exec(outer_bin / "bwrap", "#!/usr/bin/env python3\n"
                   "import json, os, sys\n"
                   + append_line_helper() +
                   "args = sys.argv[1:]\n"
                   "if args[-1] == '/bin/true':\n"
                   "    sys.exit(0)\n"
                   "env = {}\n"
                   "i = 0\n"
                   "sep = args.index('--')\n"
                   "while i < sep:\n"
                   "    if args[i] == '--setenv':\n"
                   "        env[args[i + 1]] = args[i + 2]\n"
                   "        i += 3\n"
                   "    else:\n"
                   "        i += 1\n"
                   "cmd = args[sep + 1:]\n"
                   "target = env.get('CARGO_TARGET_DIR', '')\n"
                   "participant = target[-1].upper() if target else '?'\n"
                   "cs = env.get('SCCACHE_CLIENT_SIDE', '')\n"
                   "stage = ('server-side-shared-tcp' if cs == '0'\n"
                   "         else 'client-side-shared-tcp' if cs == '1'\n"
                   "         else 'warm-identical-source' if participant == 'E'\n"
                   "         else 'isolated-daemon')\n"
                   "log_line(os.environ['NS_HOLD_EVENTS'], json.dumps({\n"
                   "    'stage': stage,\n"
                   "    'participant': participant,\n"
                   "    'wait_timeout': env.get('WAIT_TIMEOUT'),\n"
                   "    'hold_on_failure': env.get('HOLD_ON_FAILURE'),\n"
                   "}))\n"
                   "pids_log = os.environ.get('NS_HOLD_PIDS')\n"
                   "if pids_log:\n"
                   "    log_line(pids_log, f'supervisor {stage} {os.getppid()}')\n"
                   "    log_line(pids_log, f'payload {stage} {os.getpid()}')\n"
                   "payload_env = dict(os.environ)\n"
                   "payload_env.update(env)\n"
                   "payload_env['ORBIT_COMPILER_CACHE_BIN'] = os.environ['NS_HOLD_SCCACHE']\n"
                   "payload_env['PATH'] = os.environ['NS_HOLD_PAYLOAD_PATH']\n"
                   "os.execvpe(cmd[0], cmd, payload_env)\n"
                   )

        env = {
            "HOME": str(home),
            "PATH": f"{outer_bin}:/usr/bin:/bin",
            "TMPDIR": str(case_scratch),
            "ORBIT_COMPILER_CACHE_BIN": str(sccache_stub),
            "ORBIT_COMPILER_CACHE_REQUIRE_NS": "1",
            "ORBIT_COMPILER_CACHE_NS_WAIT_SECONDS": str(wait_seconds),
            "NS_REAL_CARGO": os.environ["NS_REAL_CARGO"],
            "NS_REAL_HOME": os.environ["NS_REAL_HOME"],
            "NS_HOLD_REAL_PYTHON": sys.executable,
            "NS_HOLD_SCCACHE": str(sccache_stub),
            "NS_HOLD_PAYLOAD_PATH": f"{payload_bin}:/usr/bin:/bin",
            "NS_HOLD_EVENTS": str(events_path),
            "NS_HOLD_TRACE": str(trace_path),
            "NS_HOLD_SLEEP_LOG": str(sleep_path),
            "NS_HOLD_PIDS": str(pids_path),
            "NS_HOLD_FAIL_STAGE": fail_stage,
            "NS_HOLD_FAIL_PARTICIPANT": fail_participant,
            "NS_HOLD_FAIL_EXIT": str(fail_exit),
            "NS_HOLD_PEER_DELAY": str(peer_delay),
        }
        completed = _run_hold_entrypoint(
            [str(source_path)],
            env=env,
            stdout_path=stdout_path,
            stderr_path=stderr_path,
            timeout=timeout,
            **hold_options,
        )
        events = [json.loads(line) for line in events_path.read_text().splitlines()] if events_path.exists() else []
        trace = trace_path.read_text().splitlines() if trace_path.exists() else []
        sleeps = sleep_path.read_text().splitlines() if sleep_path.exists() else []
        assert not sleeps, f"{label}: hold loop forked sleep child process(es): {sleeps}"
        assert not list(case_scratch.iterdir()), f"{label}: namespace scratch leaked"
        return completed, events, trace

    # Case A: successful owner with raised timeout (600s) launches D and checks
    #         its expected missing-artifact failure; zero sleep forks.
    ok, events, trace = run_entrypoint("server-owner-ok", wait_seconds=600)
    assert ok.returncode == 0, (ok.returncode, ok.stdout, ok.stderr)
    assert "test-compiler-cache-namespaces: ok" in ok.stdout, ok.stdout
    pairs = [(e["stage"], e["participant"]) for e in events]
    assert ("server-side-shared-tcp", "C") in pairs, pairs
    assert ("server-side-shared-tcp", "D") in pairs, pairs
    cs_events = [e for e in events if e["stage"] == "client-side-shared-tcp"]
    assert len(cs_events) == 2, cs_events
    assert all(e["wait_timeout"] == "600" and e["hold_on_failure"] == "1" for e in cs_events), cs_events
    owner_events = [e for e in events if (e["stage"], e["participant"]) == ("server-side-shared-tcp", "C")]
    assert len(owner_events) == 1 and owner_events[0]["wait_timeout"] == "600", owner_events
    assert owner_events[0]["hold_on_failure"] == "0", owner_events
    assert "cargo-done server-side-shared-tcp D exit=42" in trace, trace
    print("hold-payload: server-owner-ok (WAIT_TIMEOUT=600) passed")

    # Case B: server-side owner fails with status 37 after Compile requests 1.
    #         Must report owner failure without launching D.
    bad_owner, events, trace = run_entrypoint(
        "server-owner-fail", wait_seconds=10,
        fail_stage="server-side-shared-tcp", fail_participant="C", fail_exit=37)
    assert bad_owner.returncode == 1, (bad_owner.returncode, bad_owner.stdout, bad_owner.stderr)
    pairs = [(e["stage"], e["participant"]) for e in events]
    assert ("server-side-shared-tcp", "C") in pairs, pairs
    assert ("server-side-shared-tcp", "D") not in pairs, f"D launched after failed owner: {pairs}"
    assert "owner namespace exited before readiness" in bad_owner.stderr, bad_owner.stderr
    assert "stage=server-side-shared-tcp participant=C exit_status=37" in bad_owner.stderr, bad_owner.stderr
    assert "Compile requests 1" in bad_owner.stderr, bad_owner.stderr
    print("hold-payload: server-owner-fail (no D launch) passed")

    # Case C & D: each client-side participant failing while its peer is still
    #             building must signal completion, hold until the peer finishes,
    #             retain its exact build status, and fork no sleep children.
    for failing, peer, status in [("C", "D", 37), ("D", "C", 41)]:
        res, events, trace = run_entrypoint(
            f"client-side-fail-{failing}", wait_seconds=10,
            fail_stage="client-side-shared-tcp", fail_participant=failing,
            fail_exit=status, peer_delay=0.15)
        assert res.returncode == 1, (failing, res.returncode, res.stdout, res.stderr)
        assert f"stage=client-side-shared-tcp participant={failing} exit_status={status}" in res.stderr, res.stderr
        assert f"stage=client-side-shared-tcp participant={peer} exit_status=0" in res.stderr, res.stderr
        assert f"namespace build ended with status {status}; holding its daemon" in res.stderr, res.stderr
        peer_done = trace.index(f"cargo-done client-side-shared-tcp {peer} exit=0")
        fail_stop = trace.index(f"stop-server client-side-shared-tcp {failing}")
        assert fail_stop > peer_done, f"{failing} released its daemon before {peer} finished: {trace}"
        print(f"hold-payload: client-side-fail-{failing} (exit={status}, held for {peer}) passed")

    # Setup that is never reached is reported as such, not as the fixture timeout.
    for label, script, startup_seconds, reason in (
            ("exit", "exit 7", 60, "entrypoint exited with status 7"),
            ("deadline", "exec sleep 30", 0, "not ready within 0s")):
        try:
            _run_hold_entrypoint(
                ["/bin/sh", "-c", script], env={"PATH": "/usr/bin:/bin"},
                stdout_path=scratch / f"hold-setup-{label}.out",
                stderr_path=scratch / f"hold-setup-{label}.err",
                timeout=5, ready=lambda: False, startup_seconds=startup_seconds)
        except AssertionError as error:
            assert f"setup was not reached: {reason}" in str(error), error
        else:
            raise AssertionError(f"{label}: unreached fixture setup did not fail")
        print(f"hold-payload: setup-{label} failure reported")

    # Case E: when a peer marker never appears and the entrypoint outlives the
    #         fixture timeout, TimeoutExpired must still be raised and every
    #         supervisor, payload shell, waiter, and anchor must be terminated
    #         and reaped before returning.
    timeout_pids_path = scratch / "hold-payload-peer-marker-timeout" / "pids.log"
    snapshot = {"records": [], "anchors": [], "live_at_timeout": []}

    def read_records():
        records = []
        if timeout_pids_path.exists():
            for line in timeout_pids_path.read_text().splitlines(keepends=True):
                if line.endswith("\n"):  # A participant may still be appending.
                    role, stage, pid_str = line.split()
                    records.append((role, stage, int(pid_str)))
        return records

    # Control startup on the fixture's clock: the first poll moves it past the
    # whole timeout, so readiness always arrives after a launch-relative cut-off.
    timeout_seconds = 5
    startup = {"skew": 0.0, "ready_at": None}

    def fixture_clock():
        return time.monotonic() + startup["skew"]

    def hold_waiters_ready():
        if not startup["skew"]:
            startup["skew"] = timeout_seconds + 1.0
            return False
        waiters = [pid for role, stage, pid in read_records()
                   if role == "waiter" and stage == "client-side-shared-tcp"]
        if len(waiters) < 2:
            return False
        startup["ready_at"] = time.monotonic()
        return True

    def record_live_tree(_leader_pid):
        records = read_records()
        snapshot["records"] = records
        payload_pids = {pid for role, _stage, pid in records if role == "payload"}
        anchors = []
        if sys.platform == "linux":
            for role, stage, pid in records:
                if role == "supervisor" and stage == "client-side-shared-tcp":
                    for child in _direct_children(pid, exclude=payload_pids):
                        anchors.append(("anchor", stage, child))
        snapshot["anchors"] = anchors
        all_records = records + anchors
        snapshot["live_at_timeout"] = [
            (role, stage, pid) for role, stage, pid in all_records
            if stage == "client-side-shared-tcp"
            and sys.platform == "linux"
            and Path(f"/proc/{pid}").exists()
        ]

    timed_out = False
    try:
        run_entrypoint("peer-marker-timeout", wait_seconds=600,
                       timeout=timeout_seconds, break_waiter_marker=True,
                       before_terminate=record_live_tree,
                       ready=hold_waiters_ready, clock=fixture_clock)
    except subprocess.TimeoutExpired:
        timed_out = True
    assert timed_out, "never-arriving peer marker did not raise TimeoutExpired"
    finished = time.monotonic()

    cs_records = [r for r in snapshot["records"] if r[1] == "client-side-shared-tcp"]
    for expected_role in ("supervisor", "payload", "waiter"):
        role_pids = [pid for role, _stage, pid in cs_records if role == expected_role]
        assert len(role_pids) == 2, (
            f"expected 2 client-side {expected_role} processes before timeout, got {role_pids}: {cs_records}")
    elapsed = finished - startup["ready_at"]
    assert elapsed >= timeout_seconds, f"timeout did not start at readiness: {elapsed:.3f}s"
    assert elapsed < 12, f"timeout cleanup exceeded finite bound: {elapsed:.3f}s"
    if sys.platform == "linux":
        assert len(snapshot["anchors"]) == 2, (
            f"expected 2 client-side anchor processes before timeout, got {snapshot['anchors']}")
        assert len(snapshot["live_at_timeout"]) == 8, (
            f"expected 8 live client-side processes at timeout, got {snapshot['live_at_timeout']}")
        all_pids = [pid for _role, _stage, pid in snapshot["records"] + snapshot["anchors"]]
        survivors = [pid for pid in all_pids if Path(f"/proc/{pid}").exists()]
        assert not survivors, f"processes survived or remained zombie after timeout: {survivors}"
    print(f"hold-payload: peer-marker-timeout (elapsed={elapsed:.3f}s, reaped={len(snapshot['live_at_timeout'])}) passed")

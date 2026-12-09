#!/usr/bin/env python3
"""Exercise build-budget benchmark path admission with command shims."""

import json
import importlib.util
import os
from pathlib import Path
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from unittest import mock


TRANSPORT = r'''#!/usr/bin/env python3
import json
import os
from pathlib import Path
import subprocess
import sys

tool = Path(sys.argv[0]).name
args = sys.argv[1:]
event = {"tool": tool, "args": args}
events = Path(os.environ["BENCH_EVENTS"])
work = Path(os.environ["BENCH_WORK"]).resolve()


def record():
    with events.open("a", encoding="utf-8") as output:
        output.write(json.dumps(event) + "\n")


if tool == "git" and args == ["-C", os.environ["BENCH_REPO"], "rev-parse", "HEAD"]:
    record()
    print("fixture-head")
    raise SystemExit(0)
if tool == "git" and len(args) == 4 and args[2] == "archive":
    record()
    if os.environ.get("BENCH_ARCHIVE_FAIL") == "1":
        raise SystemExit(19)
    if sentinel := os.environ.get("BENCH_PEAK_LINK_TARGET"):
        (work / "current.peak").symlink_to(sentinel)
    raise SystemExit(subprocess.call([
        os.environ["REAL_TAR"], "-cf", "-", "-C", os.environ["BENCH_SOURCE"], "."
    ]))
if tool == "rustc" and args == ["--version"]:
    record()
    print("rustc fixture")
    raise SystemExit(0)
if tool == "cargo" and args == ["--version"]:
    record()
    print("cargo fixture")
    raise SystemExit(0)
if tool == "cargo" and args[:2] == ["check", "-p"]:
    event.update(
        target=os.environ.get("CARGO_TARGET_DIR"),
        build_jobs=os.environ.get("CARGO_BUILD_JOBS"),
        orbit_jobs=os.environ.get("ORBIT_CARGO_JOBS"),
        lock_dir=os.environ.get("ORBIT_BUILD_BUDGET_DIR"),
        slots=os.environ.get("ORBIT_BUILD_SLOTS"),
        held=os.environ.get("ORBIT_BUILD_BUDGET_HELD"),
        admitted_locks=sorted(os.listdir(os.environ["ORBIT_BUILD_BUDGET_DIR"]))
        if os.environ.get("ORBIT_BUILD_BUDGET_DIR") and os.path.isdir(os.environ["ORBIT_BUILD_BUDGET_DIR"])
        else None,
    )
    record()
    block = os.environ.get("BENCH_BLOCK")
    if block:
        # Cancellation fixture: start a descendant, publish readiness, then
        # block on a FIFO that only the harness can release.
        child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(600)"])
        ready = Path(block) / "ready.json"
        pending = ready.with_suffix(".tmp")
        pending.write_text(json.dumps({"pids": [os.getpid(), child.pid]}), encoding="utf-8")
        pending.rename(ready)
        with open(Path(block) / "release", "rb") as release:
            release.read()
        child.wait()
        raise SystemExit(0)
    target = Path(event["target"])
    if not target.is_dir() or target.is_symlink():
        raise SystemExit("target was not an owned directory")
    if target.resolve() == work or work not in target.resolve().parents:
        raise SystemExit("target escaped the benchmark workdir")
    if event["build_jobs"] != "1" or os.environ.get("CARGO_INCREMENTAL") != "0":
        raise SystemExit("current arm was not bounded")
    if event["orbit_jobs"] is not None and (event["orbit_jobs"] != "1" or event["slots"] != "1"):
        raise SystemExit("budgeted arm was not bounded")
    if event["lock_dir"] is not None and Path(event["lock_dir"]) != work / "locks":
        raise SystemExit("lock directory escaped the benchmark workdir")
    raise SystemExit(0)
if tool == "rm":
    event["owned_paths"] = []
    event["unsafe"] = False
    for arg in args:
        if arg.startswith("-"):
            continue
        path = Path(arg)
        try:
            resolved = path.resolve(strict=False)
        except OSError:
            resolved = path
        if resolved == work or work not in resolved.parents:
            event["unsafe"] = True
        else:
            event["owned_paths"].append(str(resolved))
    ready = os.environ.get("BENCH_BLOCK")
    if ready and (Path(ready) / "ready.json").exists():
        def pid_is_live(pid):
            try:
                stat = Path("/proc", str(pid), "stat").read_text(encoding="utf-8")
            except OSError:
                return False
            parts = stat.rsplit(")", 1)
            return len(parts) == 2 and parts[1].split()[0] != "Z"

        try:
            recorded_pids = json.loads((Path(ready) / "ready.json").read_text(encoding="utf-8"))["pids"]
        except (OSError, ValueError, KeyError):
            recorded_pids = []
        event["live_pids"] = [pid for pid in recorded_pids if pid_is_live(pid)]
    record()
    if event["unsafe"]:
        raise SystemExit("cleanup escaped the benchmark workdir")
    if os.environ.get("BENCH_ALLOW_RM") == "1":
        raise SystemExit(subprocess.call([os.environ["REAL_RM"], *args]))
    raise SystemExit(0)
raise SystemExit("unexpected command shim: " + tool + " " + repr(args))
'''


def read_events(path):
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


def make_fixture(root, script, name, *, archive_fail=False, allow_rm=False):
    case = root / name
    case.mkdir()
    work = case / "work"
    events = case / "events.jsonl"
    tools = case / "bin"
    source = case / "source"
    tools.mkdir()
    source.mkdir()
    (source / "fixture.txt").write_text("archived fixture\n", encoding="utf-8")
    transport = tools / "transport"
    transport.write_text(TRANSPORT, encoding="utf-8")
    transport.chmod(0o755)
    for name in ("git", "cargo", "rustc", "rm"):
        (tools / name).symlink_to(transport)
    env = dict(os.environ)
    env.update(
        PATH=str(tools) + os.pathsep + env["PATH"],
        BENCH_EVENTS=str(events),
        BENCH_WORK=str(work),
        BENCH_REPO=str(script.parents[2]),
        BENCH_SOURCE=str(source),
        BENCH_ARCHIVE_FAIL="1" if archive_fail else "0",
        BENCH_ALLOW_RM="1" if allow_rm else "0",
        REAL_TAR=shutil.which("tar") or "/bin/tar",
        REAL_RM=shutil.which("rm") or "/bin/rm",
        ORBIT_BUILD_BUDGET_BENCH_DIR=str(work),
        ORBIT_BUILD_BUDGET_BENCH_PROCESSES="1",
        ORBIT_BUILD_BUDGET_BENCH_SLOTS="1",
        ORBIT_BUILD_BUDGET_BENCH_JOBS="1",
    )
    env.pop("ORBIT_BUILD_BUDGET_BENCH_RESULT", None)
    env.pop("ORBIT_BUILD_BUDGET_BENCH_OWNER", None)
    env.pop("ORBIT_BUILD_BUDGET_DIR", None)
    env.pop("ORBIT_CARGO_JOBS", None)
    env.pop("ORBIT_BUILD_SLOTS", None)
    env.pop("ORBIT_BUILD_BUDGET_HELD", None)
    return case, work, events, env


def run(script, env, *args):
    return subprocess.run(
        ["bash", str(script), *args], env=env, text=True,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=30,
    )


def scenario_supervisor_startup(root, script):
    errors = []
    for mode in ("exit", "cancel", "timeout"):
        case, work, events, env = make_fixture(root, script, "startup-" + mode, allow_rm=True)
        marker = case / "supervisor-entered"
        python = case / "bin" / "python3"
        python.write_text(
            "#!" + sys.executable + "\n"
            "import os, sys, time\n"
            "from pathlib import Path\n"
            "if len(sys.argv) > 1 and sys.argv[1].endswith('bench-arm-supervisor.py'):\n"
            "    Path(os.environ['STARTUP_MARKER']).touch()\n"
            "    if os.environ['STARTUP_MODE'] == 'exit': sys.exit(42)\n"
            "    time.sleep(60)\n"
            "    sys.exit(43)\n"
            "os.execv(sys.executable, [sys.executable, *sys.argv[1:]])\n",
            encoding="utf-8",
        )
        python.chmod(0o755)
        hook = case / "signal-hook.sh"
        hook.write_text(
            "kill() { printf '%s\\n' \"$*\" >> \"$SIGNAL_LOG\"; builtin kill \"$@\"; }\n",
            encoding="utf-8",
        )
        env.update(STARTUP_MARKER=str(marker), STARTUP_MODE=mode,
                   BASH_ENV=str(hook), SIGNAL_LOG=str(case / "signals"))
        process = subprocess.Popen(["bash", str(script)], env=env, text=True,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            if mode == "cancel":
                deadline = time.monotonic() + 15
                while not marker.exists() and process.poll() is None and time.monotonic() < deadline:
                    time.sleep(0.01)
                if not marker.exists():
                    errors.append("supervisor did not enter startup")
                else:
                    process.send_signal(signal.SIGTERM)
            try:
                _, stderr = process.communicate(timeout=30 if mode == "timeout" else 15)
            except subprocess.TimeoutExpired:
                errors.append(mode + ": parent did not settle promptly")
                process.kill()
                process.communicate()
                continue
            if mode == "exit" and (process.returncode == 0 or "supervisor failed to start" not in stderr):
                errors.append(f"exit: missing startup failure diagnostic: {process.returncode} {stderr!r}")
            if mode == "timeout" and (process.returncode == 0 or "supervisor failed to start" not in stderr):
                errors.append(f"timeout: missing startup failure diagnostic: {process.returncode} {stderr!r}")
            if (case / "signals").exists():
                errors.append(mode + ": shell signaled a supervisor PID")
            if mode == "cancel" and process.returncode != 143:
                errors.append(f"cancel: expected 143, got {process.returncode}: {stderr!r}")
            if any((work / name).exists() for name in ("trees", "targets", "locks")):
                errors.append(mode + ": owned directories survived")
            if any(event["tool"] == "cargo" and event["args"][:1] == ["check"]
                   for event in read_events(events)):
                errors.append(mode + ": arm unexpectedly started")
        finally:
            if process.poll() is None:
                process.kill()
                process.communicate()
    return errors


def scenario_existing_root(root, script):
    case, work, events, env = make_fixture(root, script, "existing-root", archive_fail=True)
    for relative in ("trees/1", "targets", "locks"):
        path = work / relative
        path.mkdir(parents=True, exist_ok=True)
        (path / "sentinel").write_text(relative + "\n", encoding="utf-8")
    result_sentinel = work / "results.tsv"
    result_sentinel.write_text("operator result\n", encoding="utf-8")
    result = run(script, env)
    errors = []
    if result.returncode == 0:
        errors.append("existing workdir was accepted")
    if read_events(events):
        errors.append("a command or cleanup ran before rejecting the existing workdir")
    for relative in ("trees/1", "targets", "locks"):
        if (work / relative / "sentinel").read_text(encoding="utf-8") != relative + "\n":
            errors.append("pre-existing sentinel changed: " + relative)
    if result_sentinel.read_text(encoding="utf-8") != "operator result\n":
        errors.append("pre-existing result changed")
    # An existing empty directory is refused too. The result sentinel above is
    # refused by its own check, so only this case isolates the workdir refusal.
    case, work, events, env = make_fixture(root, script, "existing-empty-root")
    work.mkdir()
    result = run(script, env)
    if result.returncode == 0:
        errors.append("existing empty workdir was accepted")
    if read_events(events):
        errors.append("a command or cleanup ran before rejecting the empty workdir")
    return errors


def scenario_invalid_process_count(root, script):
    errors = []
    for index, value in enumerate(("0", "00", "abc", "-1", "1.5", "+1")):
        case, work, events, env = make_fixture(root, script, f"processes-{index}")
        env["ORBIT_BUILD_BUDGET_BENCH_PROCESSES"] = value
        result = run(script, env)
        if result.returncode == 0:
            errors.append(f"process count {value!r} was accepted")
        if "positive integer" not in result.stderr:
            errors.append(f"process count {value!r} was not named in the refusal")
        if read_events(events) or work.exists():
            errors.append(f"process count {value!r} ran work before refusing")
    return errors


def scenario_root_symlink(root, script):
    case, work, events, env = make_fixture(root, script, "root-symlink")
    target = case / "operator-data"
    target.mkdir()
    sentinel = target / "sentinel"
    sentinel.write_text("keep\n", encoding="utf-8")
    work.symlink_to(target, target_is_directory=True)
    result = run(script, env)
    errors = []
    if result.returncode == 0:
        errors.append("symlinked workdir was accepted")
    if read_events(events):
        errors.append("a command or cleanup ran before rejecting the workdir symlink")
    if sentinel.read_text(encoding="utf-8") != "keep\n":
        errors.append("symlink target sentinel changed")
    # A dangling symlink is refused too. Without the symlink check, the workdir
    # resolves to the missing target and the claim creates it.
    case, work, events, env = make_fixture(root, script, "root-dangling-symlink")
    missing = case / "missing-target"
    work.symlink_to(missing, target_is_directory=True)
    result = run(script, env)
    if result.returncode == 0:
        errors.append("dangling workdir symlink was accepted")
    if read_events(events):
        errors.append("a command or cleanup ran before rejecting the dangling workdir symlink")
    if missing.exists():
        errors.append("dangling symlink target was created")
    return errors


def scenario_internal_symlink(root, script, destination):
    case, work, events, env = make_fixture(root, script, "internal-" + destination)
    work.mkdir()
    token = "fixture-owner-token"
    (work / ".orbit-build-budget-owner").write_text(token + "\n", encoding="utf-8")
    for name in ("trees", "targets", "locks"):
        (work / name).mkdir()
    outside = case / "operator-data"
    outside.mkdir()
    sentinel = outside / "sentinel"
    sentinel.write_text("keep\n", encoding="utf-8")
    processes = 2 if destination == "target" else 1
    if destination == "tree":
        (work / "trees" / "1").symlink_to(outside, target_is_directory=True)
    else:
        for index in range(1, processes + 1):
            (work / "trees" / str(index)).mkdir()
        (work / "targets" / "current-2").symlink_to(outside, target_is_directory=True)
    result_path = work / "results.tsv"
    result_path.write_text("header\n", encoding="utf-8")
    env.update(
        ORBIT_BUILD_BUDGET_BENCH_DIR=str(work),
        ORBIT_BUILD_BUDGET_BENCH_RESULT=str(result_path),
        ORBIT_BUILD_BUDGET_BENCH_OWNER=token,
        ORBIT_BUILD_BUDGET_BENCH_PROCESSES=str(processes),
    )
    result = run(script, env, "__arm", "current")
    errors = []
    if result.returncode == 0:
        errors.append("internal arm accepted a symlinked " + destination + " destination")
    if any(event["tool"] == "cargo" for event in read_events(events)):
        errors.append("Cargo ran before rejecting the symlinked " + destination)
    if read_events(events):
        errors.append("an external command ran before rejecting the symlinked " + destination)
    if destination == "target" and (work / "targets" / "current-1").exists():
        errors.append("a target directory was created before all destinations were checked")
    if sentinel.read_text(encoding="utf-8") != "keep\n":
        errors.append("internal-arm sentinel changed")
    return errors


def scenario_result_escape(root, script):
    case, work, events, env = make_fixture(root, script, "result-escape")
    outside = case / "operator-result.tsv"
    outside.write_text("keep\n", encoding="utf-8")
    env["ORBIT_BUILD_BUDGET_BENCH_RESULT"] = str(outside)
    result = run(script, env)
    errors = []
    if result.returncode == 0:
        errors.append("result override outside the workdir was accepted")
    if work.exists():
        errors.append("invalid result override acquired a workdir")
    if read_events(events):
        errors.append("a command ran before rejecting the result override")
    if outside.read_text(encoding="utf-8") != "keep\n":
        errors.append("external result sentinel changed")
    return errors


def scenario_peak_paths(root, script):
    errors = []
    for name in ("current.peak", "budgeted.peak"):
        _case, work, events, env = make_fixture(root, script, "result-" + name)
        env["ORBIT_BUILD_BUDGET_BENCH_RESULT"] = name
        result = run(script, env)
        if result.returncode != 2 or "reserved benchmark path" not in result.stderr:
            errors.append(f"benchmark did not reserve {name}: {result.stderr}")
        if work.exists() or read_events(events):
            errors.append(f"benchmark started with {name} as its result")

    case, _work, events, env = make_fixture(root, script, "peak-symlink")
    sentinel = case / "operator-file"
    sentinel.write_text("keep\n")
    env["BENCH_PEAK_LINK_TARGET"] = str(sentinel)
    result = run(script, env)
    if result.returncode == 0 or "current.peak" not in result.stderr:
        errors.append(f"benchmark did not refuse symlink at peak path: {result.stderr}")
    if sentinel.read_text() != "keep\n":
        errors.append("peak write changed the operator file")
    if any(event["tool"] == "cargo" and event["args"] != ["--version"] for event in read_events(events)):
        errors.append("build ran with a symlinked peak path")
    return errors


def scenario_startup_owner_eof(root, script):
    hooks = root / "startup-eof"
    hooks.mkdir()
    # Force only the first liveness observation to see a running child. Any
    # subsequent poll is a failure, so the regression never spins the host.
    (hooks / "sitecustomize.py").write_text("""
import os

def waitid(*args):
    def unexpected(*args):
        raise AssertionError("polled again after control EOF")
    os.waitid = unexpected
    return None

os.waitid = waitid
""")
    done = hooks / "done"
    result = subprocess.run(
        ["bash", "-c", 'exec 8</dev/null; exec "$@"', "bash", sys.executable,
         str(script.with_name("bench-startup-owner.py")), str(done), "sh", "-c", "exit 17"],
        env=dict(os.environ, PYTHONPATH=str(hooks)), capture_output=True, text=True, timeout=10,
    )
    if result.returncode != 17 or not done.is_file():
        return [f"startup owner did not wait directly after control EOF: {result.stderr}"]
    return []


def scenario_archive_failure(root, script):
    case, work, events, env = make_fixture(root, script, "archive-failure", archive_fail=True, allow_rm=True)
    outside = case / "operator-data"
    outside.mkdir()
    sentinel = outside / "sentinel"
    sentinel.write_text("keep\n", encoding="utf-8")
    result = run(script, env)
    recorded = read_events(events)
    cleanup = [event for event in recorded if event["tool"] == "rm"]
    errors = []
    if result.returncode == 0:
        errors.append("injected archive failure succeeded")
    if not any(event["tool"] == "git" and len(event["args"]) == 4 for event in recorded):
        errors.append("archive failure was not reached")
    if any(event["tool"] == "cargo" for event in recorded):
        errors.append("Cargo ran after archive failure")
    if not cleanup:
        errors.append("owned setup directories were not cleaned after archive failure")
    if any(event.get("unsafe") for event in cleanup):
        errors.append("archive-failure cleanup escaped the owned workdir")
    expected = {str((work / name).resolve()) for name in ("trees", "targets", "locks")}
    removed = {path for event in cleanup for path in event["owned_paths"]}
    if removed != expected:
        errors.append("cleanup did not target only the three owned benchmark directories")
    if any((work / name).exists() for name in ("trees", "targets", "locks")):
        errors.append("owned setup directories survived archive-failure cleanup")
    if (work / "results.tsv").exists():
        errors.append("result output was created before archive setup succeeded")
    if sentinel.read_text(encoding="utf-8") != "keep\n":
        errors.append("external sentinel changed during archive-failure cleanup")
    return errors


def scenario_fresh_run(root, script, processes="1", inherited=None):
    name = "fresh-run-" + processes + ("-nested-" + "-".join(sorted(inherited)).lower() if inherited else "")
    case, work, events, env = make_fixture(root, script, name, allow_rm=True)
    env.update(inherited or {})
    env["ORBIT_BUILD_BUDGET_BENCH_RESULT"] = "comparison.tsv"
    env["ORBIT_BUILD_BUDGET_BENCH_PROCESSES"] = processes
    result = run(script, env)
    recorded = read_events(events)
    cargo = [event for event in recorded if event["tool"] == "cargo" and event["args"][:2] == ["check", "-p"]]
    errors = []
    if result.returncode != 0:
        logs = "".join(
            "\n" + name + ":\n" + (work / name).read_text(encoding="utf-8")[-1500:]
            for name in ("current.log", "budgeted.log") if (work / name).exists()
        )
        errors.append(
            f"fresh benchmark failed (exit {result.returncode}): "
            + result.stderr[-1000:] + result.stdout[-1000:] + logs
        )
    if len(cargo) != 2:
        errors.append("fresh benchmark did not execute both bounded fake arms")
    if inherited:
        # A caller's HELD=1 or BUDGET=0 must not turn the budgeted arm into an unbudgeted one.
        budgeted = [event for event in cargo if event.get("orbit_jobs") is not None]
        # The lock directory also holds the arm's control files, so only a slot lock
        # shows the wrapper admitted the build.
        admitted = [name for name in (budgeted[0].get("admitted_locks") or [])
                    if name.startswith("slot-") and name.endswith(".lock")] if len(budgeted) == 1 else []
        if len(budgeted) != 1 or budgeted[0].get("held") != "1" or not admitted:
            errors.append("budgeted arm skipped admission under an inherited budget variable: "
                          + repr(budgeted))
    if len({event.get("target") for event in cargo}) != 2:
        errors.append("benchmark arms did not use separate private targets")
    if any(event.get("unsafe") for event in recorded if event["tool"] == "rm"):
        errors.append("fresh cleanup escaped the owned workdir")
    if not (work / "comparison.tsv").is_file():
        errors.append("result override was not written inside the owned workdir")
    if any((work / name).exists() for name in ("trees", "targets", "locks")):
        errors.append("owned benchmark directories were not cleaned")
    if not (work / ".orbit-build-budget-owner").is_file():
        errors.append("workdir ownership marker was not retained")
    return errors


def read_arm_proc_identity(pid):
    """Return (process group, start time) for one live or zombie pid."""
    text = Path("/proc", str(pid), "stat").read_text(encoding="utf-8")
    fields = text.rsplit(")", 1)[1].split()
    return int(fields[2]), int(fields[19])


def arm_group_members(pgid):
    members = []
    try:
        entries = list(Path("/proc").iterdir())
    except OSError:
        return members
    for entry in entries:
        if not entry.name.isdigit():
            continue
        try:
            pgrp, _start = read_arm_proc_identity(int(entry.name))
        except (OSError, ValueError, IndexError):
            continue
        if pgrp == pgid:
            members.append(int(entry.name))
    return members


def pidfd_is_alive(fd):
    """A pidfd becomes readable when that incarnation has exited."""
    readable, _, _ = select.select([fd], [], [], 0)
    return not readable


def pin_arm_pid(pid, pgid, expected_start=None):
    """Open a pidfd only when `pid` is stably the owned arm incarnation.

    `expected_start` is the start time published while the handshake still
    held that incarnation. Two agreeing reads of whichever process currently
    owns the number are not ownership: a replacement is stable on its own.
    Spawn-window capture omits it; that hook has not returned, and
    cancellation has not run.
    """
    try:
        pgrp, start = read_arm_proc_identity(pid)
    except (OSError, ValueError, IndexError):
        return None
    if pgrp != pgid:
        return None
    if expected_start is not None and start != expected_start:
        return None
    try:
        fd = os.pidfd_open(pid)
    except OSError:
        return None
    try:
        try:
            again = read_arm_proc_identity(pid)
        except (OSError, ValueError, IndexError):
            os.close(fd)
            return None
        wanted = (pgrp, start if expected_start is None else expected_start)
        if again != wanted or not pidfd_is_alive(fd):
            os.close(fd)
            return None
        return fd
    except BaseException:
        os.close(fd)
        raise


def read_published_arm_ownership(path):
    """Return `(pgid, {pid: starttime})` from the hook's ownership proof.

    The first line is the group leader. Every line is `pid starttime`,
    captured while the hook still held that incarnation.
    """
    parsed = []
    for raw in path.read_text(encoding="utf-8").splitlines():
        if not raw.strip():
            continue
        fields = raw.split()
        if len(fields) != 2:
            raise ValueError("arm ownership proof is incomplete")
        pid = int(fields[0])
        start = int(fields[1])
        if pid <= 0 or start < 0:
            raise ValueError("arm ownership proof is incomplete")
        parsed.append((pid, start))
    if not parsed:
        raise ValueError("arm ownership proof is incomplete")
    starts = {}
    for pid, start in parsed:
        if pid in starts:
            raise ValueError("arm ownership proof is incomplete")
        starts[pid] = start
    return parsed[0][0], starts


def ownership_still_published(path, pgid, starts):
    try:
        current_pgid, current = read_published_arm_ownership(path)
    except (OSError, ValueError):
        return False
    return current_pgid == pgid and current == starts


class OwnedArmIdentity:
    """Reservations for an arm group this fixture cannot join.

    `setsid` puts the arm in another session, so an unreaped anchor cannot
    enter that group. Each pidfd pins one incarnation observed while the arm
    was blocked. Later signals go through those fds and only while the
    incarnation is still alive; the fds are then closed. A saved numeric
    PID or PGID is never signaled.
    """

    def __init__(self):
        self.fds = []
        self.pid_fds = []
        self.retired = False

    def pin(self, pgid, extra_pids, expected_starts=None):
        """Reserve the arm. A proof limits capture to its published pids."""
        seen = []
        for pid in (pgid, *extra_pids, *arm_group_members(pgid)):
            if pid in seen or not isinstance(pid, int) or isinstance(pid, bool) or pid <= 0:
                continue
            seen.append(pid)
            expected_start = None
            if expected_starts is not None:
                if pid not in expected_starts:
                    continue
                expected_start = expected_starts[pid]
            fd = pin_arm_pid(pid, pgid, expected_start)
            if fd is not None:
                self.fds.append(fd)
                self.pid_fds.append((pid, fd))

    def live_pids(self, subset=None):
        """Return pinned PIDs whose reserved incarnation is still alive."""
        allowed = None if subset is None else set(subset)
        live = []
        for pid, fd in self.pid_fds:
            if allowed is not None and pid not in allowed:
                continue
            try:
                if pidfd_is_alive(fd):
                    live.append(pid)
            except OSError:
                continue
        return live

    def release_unsignaled(self):
        """Close captured pidfds without signalling them."""
        fds = self.fds
        self.fds = []
        self.pid_fds = []
        for fd in fds:
            try:
                os.close(fd)
            except OSError:
                pass

    def signal_and_retire(self):
        if self.retired:
            return
        self.retired = True
        try:
            for fd in self.fds:
                try:
                    alive = pidfd_is_alive(fd)
                except OSError:
                    continue
                if not alive:
                    continue
                try:
                    signal.pidfd_send_signal(fd, signal.SIGKILL)
                except OSError:
                    pass
        finally:
            for fd in self.fds:
                try:
                    os.close(fd)
                except OSError:
                    pass
            self.fds = []
            self.pid_fds = []


def retire_cancellation_processes(reservation, process):
    """Signal only identities still reserved, then the unreaped benchmark."""
    try:
        reservation.signal_and_retire()
    finally:
        if process.poll() is None:
            process.kill()
            try:
                process.communicate(timeout=5)
            except subprocess.TimeoutExpired:
                pass


def scenario_cancellation(root, script):
    case, work, events, env = make_fixture(root, script, "cancellation", allow_rm=True)
    block = case / "block"
    block.mkdir()
    os.mkfifo(block / "release")
    env["BENCH_BLOCK"] = str(block)
    process = subprocess.Popen(
        ["bash", str(script)], env=env, text=True,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    errors = []
    pids = []
    reservation = OwnedArmIdentity()
    try:
        deadline = time.monotonic() + 20
        while not (block / "ready.json").exists():
            if process.poll() is not None or time.monotonic() > deadline:
                errors.append("benchmark did not reach the blocked fake Cargo arm")
                return errors
            time.sleep(0.02)
        pids = json.loads((block / "ready.json").read_text(encoding="utf-8"))["pids"]
        # Reserve the blocked arm's incarnations before signalling the
        # benchmark: after it reaps the arm, these numeric PIDs may be
        # reused, so the finally block must signal only these pidfds.
        try:
            pgid = read_arm_proc_identity(pids[0])[0]
            reservation.pin(pgid, pids)
        except (OSError, ValueError, IndexError, TypeError):
            errors.append("cancellation arm identity was not recorded")
            return errors
        if process.poll() is None and not reservation.fds:
            errors.append("cancellation arm identity was not reserved")
            return errors
        process.send_signal(signal.SIGTERM)
        try:
            process.communicate(timeout=20)
        except subprocess.TimeoutExpired:
            errors.append("benchmark did not exit after SIGTERM")
            return errors
        if process.returncode != 143:
            errors.append(f"cancellation did not report SIGTERM failure (exit {process.returncode})")
        survivors = reservation.live_pids(pids)
        if survivors:
            errors.append(f"arm processes survived the benchmark command: {survivors}")
        cleanup = [event for event in read_events(events) if event["tool"] == "rm"]
        if not cleanup:
            errors.append("owned directories were not cleaned after cancellation")
        if any(event.get("live_pids") for event in cleanup):
            errors.append("cleanup removed owned directories while the arm was still running")
        if any((work / name).exists() for name in ("trees", "targets", "locks")):
            errors.append("owned directories survived cancellation cleanup")
    finally:
        retire_cancellation_processes(reservation, process)
    return errors


def scenario_cancellation_spawn_window(root, script):
    case, work, events, env = make_fixture(root, script, "cancellation-spawn-window", allow_rm=True)
    block = case / "block"
    block.mkdir()
    os.mkfifo(block / "release")
    os.mkfifo(block / "parent-release")
    env["BENCH_BLOCK"] = str(block)
    env["RACE_ROOT"] = str(block)
    env["HOOK_PYTHON"] = sys.executable
    hook = case / "bash-env"
    hook.write_text(
        "set -T\n"
        "race_hook() {\n"
        "  if [[ \"$BASH_COMMAND\" == 'ARM_SPAWNING=0' && \"$BASHPID\" == \"$$\" && -n \"${ARM_SUPERVISOR:-}\" ]]; then\n"
        "    trap - DEBUG\n"
        "    touch \"$RACE_ROOT/arm-ready\"\n"
        "    exec 8<> \"$RACE_ROOT/parent-release\"\n"
        "    IFS= read -r -t 5 unused <&8 || true\n"
        "  fi\n"
        "}\n"
        "trap race_hook DEBUG\n",
        encoding="utf-8",
    )
    env["BASH_ENV"] = str(hook)
    process = subprocess.Popen(
        ["bash", str(script)], env=env, text=True,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    errors = []
    pids = []
    reservation = OwnedArmIdentity()
    try:
        deadline = time.monotonic() + 20
        while not ((block / "ready.json").exists() and (block / "arm-ready").exists()):
            if process.poll() is not None or time.monotonic() > deadline:
                errors.append("benchmark did not reach the spawn-window (ready + arm identity)")
                return errors
            time.sleep(0.02)
        try:
            pids = json.loads((block / "ready.json").read_text(encoding="utf-8"))["pids"]
            pgid = read_arm_proc_identity(pids[0])[0]
        except (OSError, ValueError, KeyError):
            errors.append("spawn-window arm identity was not recorded")
            return errors
        # The DEBUG hook is still blocked, so stop_arm has not reaped this group.
        if process.poll() is None:
            reservation.pin(pgid, pids)
            if process.poll() is None and not reservation.fds:
                errors.append("spawn-window arm identity was not reserved")
        process.send_signal(signal.SIGTERM)
        try:
            process.communicate(timeout=20)
        except subprocess.TimeoutExpired:
            errors.append("benchmark did not exit after SIGTERM in the spawn window")
            return errors
        if process.returncode != 143:
            errors.append(f"spawn-window cancellation did not report SIGTERM failure (exit {process.returncode})")
        survivors = reservation.live_pids(pids)
        if survivors:
            errors.append(f"arm processes survived the spawn-window cancellation: {survivors}")
        cleanup = [event for event in read_events(events) if event["tool"] == "rm"]
        if not cleanup:
            errors.append("owned directories were not cleaned after spawn-window cancellation")
        if any(event.get("live_pids") for event in cleanup):
            errors.append("cleanup removed owned directories while the arm was still running")
        if any((work / name).exists() for name in ("trees", "targets", "locks")):
            errors.append("owned directories survived spawn-window cancellation cleanup")
    finally:
        retire_cancellation_processes(reservation, process)
    return errors


def scenario_cancellation_flag_clear(root, script):
    case, work, events, env = make_fixture(root, script, "cancellation-flag-clear", allow_rm=True)
    block = case / "block"
    block.mkdir()
    os.mkfifo(block / "release")
    os.mkfifo(block / "parent-release")
    env["BENCH_BLOCK"] = str(block)
    env["RACE_ROOT"] = str(block)
    env["HOOK_PYTHON"] = sys.executable
    hook = case / "bash-env"
    # The hook publishes arm-owned only while it still holds the arm. Pending
    # cancel runs stop_arm as soon as record_arm returns, so an expired wait
    # withdraws that proof before the numeric group can be reused.
    hook.write_text("\n".join([
        "set -T",
        "flag_hold() {",
        "  if [[ \"$BASH_COMMAND\" == printf* && \"${ARM_SPAWNING:-0}\" == 1 && -e \"${ready:-/nonexistent}\" && \"$BASHPID\" == \"$$\" ]]; then",
        "    trap - DEBUG",
        "    printf '%s\\n' held > \"$RACE_ROOT/flag-held\"",
        "    exec 8<> \"$RACE_ROOT/parent-release\"",
        "    IFS= read -r -t 5 unused <&8 || true",
        "    trap record_arm DEBUG",
        "  fi",
        "}",
        "proc_pgrp_start() {",
        "  local pid=\"$1\" stat rest prefix",
        "  [[ \"$pid\" =~ ^[0-9]+$ ]] || return 1",
        "  IFS= read -r stat <\"/proc/${pid}/stat\" || return 1",
        "  prefix=\"${stat%)*}\"",
        "  rest=\"${stat#\"$prefix\"}\"",
        "  rest=\"${rest#)}\"",
        "  local IFS=$' \\t\\n'",
        "  set -- $rest",
        "  [[ $# -ge 20 ]] || return 1",
        "  printf '%s %s\\n' \"${3}\" \"${20}\"",
        "}",
        "publish_owned_arm() {",
        "  local pgid=\"$1\" json inner pid line pgrp start tmp=\"$RACE_ROOT/arm-owned.tmp\" pattern",
        "  json=\"$(<\"$RACE_ROOT/ready.json\")\" || return 1",
        "  inner=\"${json#*[}\"",
        "  inner=\"${inner%%]*}\"",
        "  inner=\"${inner//[[:space:]]/}\"",
        "  pattern='^[0-9]+(,[0-9]+)*$'",
        "  [[ \"$inner\" =~ $pattern ]] || return 1",
        "  line=\"$(proc_pgrp_start \"$pgid\")\" || return 1",
        "  pgrp=\"${line%% *}\"",
        "  start=\"${line#* }\"",
        "  [[ \"$pgrp\" == \"$pgid\" && \"$start\" =~ ^[0-9]+$ ]] || return 1",
        "  printf '%s %s\\n' \"$pgid\" \"$start\" >\"$tmp\" || return 1",
        "  local IFS=','",
        "  for pid in $inner; do",
        "    [[ \"$pid\" == \"$pgid\" ]] && continue",
        "    line=\"$(proc_pgrp_start \"$pid\")\" || return 1",
        "    pgrp=\"${line%% *}\"",
        "    start=\"${line#* }\"",
        "    [[ \"$pgrp\" == \"$pgid\" && \"$start\" =~ ^[0-9]+$ ]] || return 1",
        "    printf '%s %s\\n' \"$pid\" \"$start\" >>\"$tmp\" || return 1",
        "  done",
        "  mv -f -- \"$tmp\" \"$RACE_ROOT/arm-owned\"",
        "}",
        "abandon_flag_clear_handshake() {",
        "  # PATH's rm is the fixture shim and refuses paths outside the workdir.",
        "  # A refusal here aborts the benchmark under set -e before stop_arm runs.",
        "  \"${REAL_RM:-/bin/rm}\" -f -- \"$RACE_ROOT/arm-owned\" \"$RACE_ROOT/arm-owned.tmp\"",
        "  printf '%s\\n' expired > \"$RACE_ROOT/handshake-expired\"",
        "}",
        "wait_for_path() {",
        "  local mode=\"$1\" target=\"$2\"",
        "  \"${HOOK_PYTHON:-python3}\" -c '",
        "import os, sys, time",
        "mode, target = sys.argv[1], sys.argv[2]",
        "deadline = time.monotonic() + 5.0",
        "while time.monotonic() < deadline:",
        "    if mode == \"nonempty\":",
        "        try:",
        "            if os.path.getsize(target) > 0:",
        "                sys.exit(0)",
        "        except OSError:",
        "            pass",
        "    elif os.path.isfile(target):",
        "        sys.exit(0)",
        "    time.sleep(0.02)",
        "sys.exit(1)",
        "' \"$mode\" \"$target\"",
        "}",
        "record_arm() {",
        "  if [[ \"$BASH_COMMAND\" == 'ARM_SPAWNING=0' && \"$BASHPID\" == \"$$\" ]]; then",
        "    trap - DEBUG",
        "    if ! wait_for_path nonempty \"$RACE_ROOT/ready.json\"; then",
        "      abandon_flag_clear_handshake",
        "      return 0",
        "    fi",
        "    group_pid=${group_pid:-$(\"${HOOK_PYTHON:-python3}\" -c 'import json,os,sys; print(os.getpgid(json.load(open(sys.argv[1]))[\"pids\"][0]))' \"$RACE_ROOT/ready.json\")}",
        "    printf '%s\\n' \"$group_pid\" > \"$RACE_ROOT/arm-pgid\"",
        "    if ! publish_owned_arm \"$group_pid\"; then",
        "      abandon_flag_clear_handshake",
        "      return 0",
        "    fi",
        "    if wait_for_path file \"$RACE_ROOT/identity-pinned\"; then",
        "      return 0",
        "    fi",
        "    abandon_flag_clear_handshake",
        "  fi",
        "}",
        "trap flag_hold DEBUG",
        "",
    ]), encoding="utf-8")
    env["BASH_ENV"] = str(hook)
    process = subprocess.Popen(
        ["bash", str(script)], env=env, text=True,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    errors = []
    pids = []
    reservation = OwnedArmIdentity()
    try:
        deadline = time.monotonic() + 20
        while not (block / "flag-held").exists():
            if process.poll() is not None or time.monotonic() > deadline:
                errors.append("benchmark did not reach the flag-clear boundary (spawn flag raised)")
                return errors
            time.sleep(0.02)
        process.send_signal(signal.SIGTERM)
        # Parent liveness is not ownership. Pin only the incarnation the hook
        # still publishes. After the handshake expires, stop_arm can join the
        # original arm while this parent is alive and the numeric group can
        # be reused.
        def reserve_published_arm():
            if (block / "handshake-expired").is_file():
                errors.append("flag-clear handshake expired before the arm was reserved")
                return True
            owned_path = block / "arm-owned"
            if not (
                (block / "arm-pgid").is_file()
                and (block / "ready.json").is_file()
                and owned_path.is_file()
            ):
                return False
            try:
                pgid = int((block / "arm-pgid").read_text(encoding="utf-8").strip())
                ready_pids = json.loads((block / "ready.json").read_text(encoding="utf-8"))["pids"]
                owned_pgid, starts = read_published_arm_ownership(owned_path)
            except (OSError, ValueError, KeyError, TypeError):
                errors.append("flag-clear arm identity was not recorded")
                return True
            if (
                (block / "handshake-expired").is_file()
                or not ownership_still_published(owned_path, owned_pgid, starts)
            ):
                errors.append("flag-clear handshake expired before the arm was reserved")
                return True
            if (
                owned_pgid != pgid
                or not isinstance(ready_pids, list)
                or any(
                    not isinstance(pid, int) or isinstance(pid, bool) or pid not in starts
                    for pid in ready_pids
                )
            ):
                errors.append("flag-clear arm identity was not recorded")
                return True
            if process.poll() is not None:
                return True
            reservation.pin(pgid, ready_pids, starts)
            proof_held = (
                process.poll() is None
                and not (block / "handshake-expired").is_file()
                and ownership_still_published(owned_path, owned_pgid, starts)
            )
            if not proof_held:
                reservation.release_unsignaled()
                errors.append("flag-clear handshake expired before the arm was reserved")
                return True
            if not reservation.fds:
                errors.append("flag-clear arm identity was not reserved")
                return True
            (block / "identity-pinned").write_text("pinned\n", encoding="utf-8")
            return True

        while process.poll() is None and time.monotonic() < deadline:
            if reserve_published_arm():
                break
            time.sleep(0.02)
        remaining = max(0.1, deadline - time.monotonic())
        try:
            process.communicate(timeout=remaining)
        except subprocess.TimeoutExpired:
            errors.append("benchmark did not exit after SIGTERM at the flag-clear boundary")
            return errors
        if process.returncode != 143:
            errors.append(f"flag-clear cancellation did not report SIGTERM failure (exit {process.returncode})")
        if (block / "ready.json").exists():
            try:
                pids = json.loads((block / "ready.json").read_text(encoding="utf-8"))["pids"]
            except (OSError, ValueError, KeyError):
                errors.append("flag-clear arm identity was not recorded")
                pids = []
        survivors = reservation.live_pids(pids)
        if survivors:
            errors.append(f"arm processes survived the flag-clear cancellation: {survivors}")
        cleanup = [event for event in read_events(events) if event["tool"] == "rm"]
        if not cleanup:
            errors.append("owned directories were not cleaned after flag-clear cancellation")
        if any(event.get("live_pids") for event in cleanup):
            errors.append("cleanup removed owned directories while the arm was still running")
        if any((work / name).exists() for name in ("trees", "targets", "locks")):
            errors.append("owned directories survived flag-clear cancellation cleanup")
    finally:
        retire_cancellation_processes(reservation, process)
    return errors


def probe_expired_flag_clear_hook(hook_text, root):
    """Exhaust the generated record_arm once and require the proof to be withdrawn.

    wait_for_path is stubbed, so the ack wait ends without elapsed time. The
    publish helper is stubbed to advertise an arm, and no acknowledgement
    appears. Returning from the hook must not leave that advertisement behind.
    """
    start = hook_text.find("abandon_flag_clear_handshake() {")
    end = hook_text.find("\ntrap flag_hold DEBUG")
    if start < 0 or end <= start:
        return "could not isolate the flag-clear handshake"
    probe_root = root / "hook-expiry"
    probe_root.mkdir()
    (probe_root / "ready.json").write_text(
        json.dumps({"pids": [424243, 424244]}), encoding="utf-8")
    script = probe_root / "probe.sh"
    script.write_text("\n".join([
        "publish_owned_arm() {",
        "  printf '%s\\n' '424242 100' '424243 101' '424244 102' > \"$RACE_ROOT/arm-owned\"",
        "}",
        hook_text[start:end].rstrip("\n"),
        "wait_for_path() { [[ \"$1\" == nonempty && -s \"$2\" ]]; }",
        "trap record_arm DEBUG",
        "group_pid=424242",
        "ARM_SPAWNING=0",
        "printf '%s\\n' returned_without_ack=1",
        "",
    ]), encoding="utf-8")
    env = dict(os.environ)
    env["RACE_ROOT"] = str(probe_root)
    completed = subprocess.run(
        ["bash", str(script)], env=env, text=True,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=5,
    )
    if completed.returncode != 0:
        return f"probe exit {completed.returncode}: {completed.stderr}"
    if "returned_without_ack=1" not in completed.stdout:
        return f"probe did not return: {completed.stdout!r} {completed.stderr!r}"
    if not (probe_root / "handshake-expired").is_file():
        return "handshake expiry was not recorded"
    if (probe_root / "arm-owned").exists() or (probe_root / "arm-owned.tmp").exists():
        return "ownership proof survived the expired handshake"
    if (probe_root / "identity-pinned").exists():
        return "expired handshake wrote an acknowledgement"
    return None


def scenario_cancellation_identity(root, script):
    """Harness self-check of this file's cancellation teardown helpers.

    This scenario does not execute bench-build-budget.sh. subprocess.Popen is
    replaced by an in-process benchmark, so a regression in the real script
    cannot fail it. The script is covered by scenario_cancellation,
    scenario_cancellation_spawn_window, and scenario_cancellation_flag_clear.
    `script` is checked only so this harness still receives that path.

    Reaping retires the arm group and permits a replacement in this model.
    A signal is unsafe when it targets a numeric PID/PGID or a pidfd whose
    incarnation is already gone or was opened after that reuse.

    Flag-clear also runs retired-live: the benchmark parent is still alive,
    the original arm retired before capture, and replacement pidfds are live.
    Parent liveness alone must not adopt that group.
    """
    if Path(script).name != "bench-build-budget.sh":
        return [f"harness self-check expected bench-build-budget.sh, not {script}"]
    import errno
    from unittest import mock

    leader = 424242
    shim = 424243
    child = 424244
    members = (leader, shim, child)
    cases = (
        (scenario_cancellation, "cancellation"),
        (scenario_cancellation_spawn_window, "spawn-window"),
        (scenario_cancellation_flag_clear, "flag-clear"),
    )
    failures = []
    for scenario, label in cases:
        modes = ("success", "timeout", "assertion", "early-exit")
        if label == "flag-clear":
            modes = (*modes, "retired-live")
        for mode in modes:
            case_root = root / f"identity-{label}-{mode}"
            case_root.mkdir()
            retired_before_capture = mode in ("early-exit", "retired-live")
            model = {
                "next_fd": 10_000_000,
                "fds": {},
                "events": [],
                "unsafe": [],
                "retired": mode == "early-exit",
                "replacement_pidfd_live": mode == "retired-live",
                "hook": "",
                "procs": {},
            }
            for pid in members:
                model["procs"][pid] = {
                    "pgrp": leader,
                    "start": (2000 if mode == "retired-live" else 1000) + pid,
                    "generation": 2 if retired_before_capture else 1,
                    "alive": True,
                    "replacement": retired_before_capture,
                }

            class FakeBenchmark:
                def __init__(self, argv, env=None, **kwargs):
                    self.returncode = None
                    self.env = env or {}
                    block = Path(self.env["BENCH_BLOCK"])
                    hook_path = self.env.get("BASH_ENV")
                    if hook_path:
                        model["hook"] = Path(hook_path).read_text(encoding="utf-8")
                    if mode == "early-exit":
                        self.returncode = 1
                        (block / "arm-pgid").write_text(f"{leader}\n", encoding="utf-8")
                        return
                    (block / "flag-held").write_text("held\n", encoding="utf-8")
                    (block / "arm-pgid").write_text(f"{leader}\n", encoding="utf-8")
                    (block / "ready.json").write_text(
                        json.dumps({"pids": [shim, child]}), encoding="utf-8")
                    if label == "spawn-window":
                        (block / "arm-ready").touch()
                    if mode == "retired-live":
                        (block / "handshake-expired").write_text("expired\n", encoding="utf-8")
                        return
                    owned = "\n".join(
                        f"{pid} {model['procs'][pid]['start']}"
                        for pid in (leader, shim, child)
                    )
                    (block / "arm-owned").write_text(owned + "\n", encoding="utf-8")

                def poll(self):
                    return self.returncode

                def send_signal(self, sig):
                    if self.returncode is not None:
                        return
                    model["events"].append(("benchmark_signal", int(sig)))

                def kill(self):
                    if self.returncode is not None:
                        return
                    model["events"].append(("owned_benchmark_kill",))
                    self.returncode = -9

                def communicate(self, timeout=None):
                    if mode == "timeout" and self.returncode is None:
                        raise subprocess.TimeoutExpired("benchmark", timeout)
                    if self.returncode is None:
                        self.returncode = 143
                        self._finish(retire=(mode == "success"))
                    return "", ""

                def _finish(self, retire):
                    events_path = Path(self.env["BENCH_EVENTS"])
                    with events_path.open("a", encoding="utf-8") as output:
                        output.write(json.dumps({
                            "tool": "rm", "owned_paths": [], "live_pids": [],
                        }) + "\n")
                    if not retire:
                        model["events"].append(("communicate",))
                        return
                    model["events"].append(("retire",))
                    model["retired"] = True
                    for info in model["fds"].values():
                        info["original_alive"] = False
                    for pid in members:
                        proc = model["procs"][pid]
                        proc["generation"] += 1
                        proc["start"] += 1
                        proc["replacement"] = True
                        proc["alive"] = True

            real_close = os.close

            def fake_read(pid):
                proc = model["procs"].get(pid)
                if proc is None:
                    raise OSError(errno.ENOENT, "no such process")
                return proc["pgrp"], proc["start"]

            def fake_pidfd_open(pid, flags=0):
                proc = model["procs"].get(pid)
                if proc is None or not proc["alive"]:
                    raise OSError(errno.ESRCH, "gone")
                if model["retired"] or proc["replacement"]:
                    model["unsafe"].append(("pidfd_open", pid))
                fd = model["next_fd"]
                model["next_fd"] += 1
                model["fds"][fd] = {
                    "pid": pid,
                    "generation": proc["generation"],
                    "original_alive": proc["alive"] and not proc["replacement"],
                    "replacement_live": bool(
                        model["replacement_pidfd_live"] and proc["replacement"] and proc["alive"]
                    ),
                }
                model["events"].append(("pidfd_open", pid, proc["generation"]))
                return fd

            def fake_select(rlist, wlist, xlist, timeout=None):
                info = model["fds"][rlist[0]]
                if info["original_alive"] or info.get("replacement_live"):
                    return [], [], []
                return [rlist[0]], [], []

            def fake_send(fd, sig, siginfo=None, flags=0):
                info = model["fds"][fd]
                proc = model["procs"][info["pid"]]
                replacement = (
                    proc["generation"] != info["generation"] or proc["replacement"]
                )
                stale = not info["original_alive"] or replacement
                model["events"].append(("pidfd_send_signal", info["pid"], int(sig)))
                if stale:
                    model["unsafe"].append(("pidfd_send_signal", info["pid"]))
                    raise OSError(errno.ESRCH, "reservation gone")
                info["original_alive"] = False
                proc["alive"] = False
                return None

            def fake_kill(pid, sig):
                model["events"].append(("kill", pid, int(sig)))
                model["unsafe"].append(("kill", pid))

            def fake_killpg(pgid, sig):
                model["events"].append(("killpg", pgid, int(sig)))
                model["unsafe"].append(("killpg", pgid))

            def fake_close(fd):
                if fd in model["fds"]:
                    model["events"].append(("close", fd))
                    return None
                return real_close(fd)

            with mock.patch("os.pidfd_open", fake_pidfd_open), \
                    mock.patch("os.kill", fake_kill), \
                    mock.patch("os.killpg", fake_killpg), \
                    mock.patch("os.close", fake_close), \
                    mock.patch("signal.pidfd_send_signal", fake_send), \
                    mock.patch("select.select", fake_select), \
                    mock.patch("subprocess.Popen", FakeBenchmark), \
                    mock.patch(f"{__name__}.read_arm_proc_identity", fake_read):
                try:
                    scenario_errors = scenario(case_root, script)
                except Exception as exc:
                    scenario_errors = [f"raised {exc!r}"]
            opened = [event[1] for event in model["events"] if event[0] == "pidfd_open"]
            signaled = [event[1] for event in model["events"] if event[0] == "pidfd_send_signal"]
            numeric = [event for event in model["events"] if event[0] in ("kill", "killpg")]
            owned_kills = [event for event in model["events"] if event[0] == "owned_benchmark_kill"]
            problems = list(model["unsafe"])
            if numeric:
                problems.append(("numeric", numeric))
            if mode == "early-exit":
                if not any("did not reach" in item for item in scenario_errors):
                    problems.append(("scenario", scenario_errors))
                if opened or signaled or owned_kills:
                    problems.append(("signaled_without_reservation", opened, signaled, owned_kills))
            elif mode == "success":
                if scenario_errors:
                    problems.append(("scenario", scenario_errors))
                if opened != [leader, shim, child]:
                    problems.append(("pinned", opened))
                if signaled or owned_kills:
                    problems.append(("signaled_after_retire", signaled, owned_kills))
                retire_at = [
                    index for index, event in enumerate(model["events"]) if event[0] == "retire"
                ]
                if not retire_at:
                    problems.append(("missing_retire", model["events"]))
                elif any(
                    event[0] == "pidfd_open" and index > retire_at[0]
                    for index, event in enumerate(model["events"])
                ):
                    problems.append(("opened_after_retire", model["events"]))
            elif mode == "timeout":
                timeout_messages = {
                    "cancellation": "benchmark did not exit after SIGTERM",
                    "spawn-window": "benchmark did not exit after SIGTERM in the spawn window",
                    "flag-clear": "benchmark did not exit after SIGTERM at the flag-clear boundary",
                }
                if scenario_errors != [timeout_messages[label]]:
                    problems.append(("scenario", scenario_errors))
                if opened != [leader, shim, child] or signaled != [leader, shim, child]:
                    problems.append(("signals", opened, signaled))
                if len(owned_kills) != 1:
                    problems.append(("benchmark_kill", owned_kills))
            elif mode == "retired-live":
                if scenario_errors != [
                    "flag-clear handshake expired before the arm was reserved"
                ]:
                    problems.append(("scenario", scenario_errors))
                if opened or signaled or owned_kills:
                    problems.append(("adopted_replacement", opened, signaled, owned_kills))
                if ("benchmark_signal", int(signal.SIGTERM)) not in model["events"]:
                    problems.append(("parent_signal", model["events"]))
                if not model["replacement_pidfd_live"] or not all(
                    proc["alive"] and proc["replacement"] for proc in model["procs"].values()
                ):
                    problems.append(("retired_arm", "replacement arm was not live"))
                model["fds"][-1] = {"original_alive": False, "replacement_live": True}
                readable, _, _ = fake_select([-1], [], [], 0)
                if readable:
                    problems.append(("replacement_pidfd", "select reported the replacement dead"))
                probe_error = probe_expired_flag_clear_hook(model.get("hook", ""), case_root)
                if probe_error:
                    problems.append(("hook", probe_error))
            else:
                if not any("survived" in item for item in scenario_errors):
                    problems.append(("scenario", scenario_errors))
                if any("not cleaned" in item or "while the arm" in item or "did not report" in item
                       for item in scenario_errors):
                    problems.append(("lost_checks", scenario_errors))
                if opened != [leader, shim, child] or signaled != [leader, shim, child]:
                    problems.append(("signals", opened, signaled))
                if owned_kills:
                    problems.append(("benchmark_kill", owned_kills))
            if problems:
                failures.append(f"{label} {mode}: {problems}")
    return failures


def scenario_startup_owner_identities(root, script):
    """Model exit and cancellation without recycling any real PID."""
    spec = importlib.util.spec_from_file_location("bench_startup_owner", script.with_name("bench-startup-owner.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    errors = []
    for mode in ("exited", "cancel"):
        events = []
        child = mock.Mock(pid=1234)
        child.wait.side_effect = lambda: events.append("wait") or 0
        with mock.patch.object(module.os, "waitid", return_value=object() if mode == "exited" else None), \
                mock.patch.object(module.select, "select", return_value=([8], [], [])), \
                mock.patch.object(module.os, "read", return_value=b"x"), \
                mock.patch.object(module.os, "kill", side_effect=lambda pid, sig: events.append((pid, sig))):
            module.settle(child, 8)
        expected = ["wait"] if mode == "exited" else [(1234, signal.SIGKILL), "wait"]
        if events != expected:
            errors.append(f"{mode}: {events!r} != {expected!r}")
    return errors


def scenario_supervisor_identities(root, script):
    """Intercept child ownership and signals without PID reuse or host load."""
    spec = importlib.util.spec_from_file_location("bench_arm_supervisor", script.with_name("bench-arm-supervisor.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    errors = []
    for mode in ("exited", "cancel", "group_absent"):
        events = []
        child = mock.Mock(pid=1234)
        child.wait.side_effect = lambda: events.append("wait") or 0
        control = mock.MagicMock()
        control.__enter__.return_value = control
        control.read.side_effect = [b"s", b""]
        def send(pid, sig):
            events.append((pid, sig))
            if mode == "group_absent":
                raise ProcessLookupError
        peak = root / f"{mode}.peak"
        real_open = open
        def opened(path, *args, **kwargs):
            return control if path == "control" else real_open(path, *args, **kwargs)
        with mock.patch("builtins.open", opened), mock.patch.object(module.sys, "argv", ["bench", "control", str(peak), str(root / "ready"), "cmd"]), \
                mock.patch.object(module.subprocess, "Popen", return_value=child), \
                mock.patch.object(module.os, "waitid", return_value=object() if mode == "exited" else None), \
                mock.patch.object(module.os, "killpg", side_effect=send), \
                mock.patch.object(module.select, "select", return_value=([control], [], [])), \
                mock.patch.object(module.time, "sleep"):
            module.main()
        expected = (["wait"] if mode == "exited" else
                    [(1234, signal.SIGTERM), "wait"] if mode == "group_absent" else
                    [(1234, signal.SIGTERM), (1234, signal.SIGKILL), "wait"])
        if events != expected:
            errors.append(f"{mode}: {events!r} != {expected!r}")
    return errors


def main():
    script = Path(__file__).with_name("bench-build-budget.sh").resolve()
    scratch = Path(__file__).resolve().parents[2] / ".orbit" / "tmp"
    scratch.mkdir(parents=True, exist_ok=True)
    scenarios = (
        ("startup-owner-identities", scenario_startup_owner_identities),
        ("supervisor-identities", scenario_supervisor_identities),
        ("supervisor-startup", scenario_supervisor_startup),
        ("existing-root", scenario_existing_root),
        ("invalid-process-count", scenario_invalid_process_count),
        ("root-symlink", scenario_root_symlink),
        ("internal-tree-symlink", lambda root, path: scenario_internal_symlink(root, path, "tree")),
        ("internal-target-symlink", lambda root, path: scenario_internal_symlink(root, path, "target")),
        ("result-escape", scenario_result_escape),
        ("peak-paths", scenario_peak_paths),
        ("startup-owner-eof", scenario_startup_owner_eof),
        ("archive-failure", scenario_archive_failure),
        ("fresh-run", scenario_fresh_run),
        # A zero-padded count is its decimal value, one job per arm [ORB-25854].
        ("fresh-run-zero-padded", lambda root, path: scenario_fresh_run(root, path, "01")),
        ("fresh-run-budget-disabled", lambda root, path: scenario_fresh_run(
            root, path, "1", {"ORBIT_BUILD_BUDGET": "0"})),
        ("fresh-run-budget-held", lambda root, path: scenario_fresh_run(
            root, path, "1", {"ORBIT_BUILD_BUDGET_HELD": "1"})),
        ("cancellation", scenario_cancellation),
        ("cancellation-spawn-window", scenario_cancellation_spawn_window),
        ("cancellation-flag-clear", scenario_cancellation_flag_clear),
        # Harness self-check of the teardown helpers. It does not run the script.
        ("cancellation-identity-harness-self-check", scenario_cancellation_identity),
    )
    failures = 0
    with tempfile.TemporaryDirectory(prefix="bench-build-budget-", dir=scratch) as directory:
        root = Path(directory)
        for name, scenario in scenarios:
            errors = scenario(root, script)
            print(name + ": " + ("; ".join(errors) if errors else "passed"))
            failures += bool(errors)
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())

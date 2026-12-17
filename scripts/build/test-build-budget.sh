#!/usr/bin/env bash
# Deterministic process tests for the cross-worktree build budget [ORB-11754] [ORB-11760].
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
WRAPPER="$ROOT/scripts/build-budget.py"
if ! REAL_PYTHON3="$(command -v python3)"; then
  printf 'test-build-budget: FAIL: python3 is required\n' >&2
  exit 1
fi
export REAL_PYTHON3
TMP="$(mktemp -d)"
# Without procfs, read process identity through libproc: the macOS worker sandbox
# refuses to exec the setuid /bin/ps, so `ps` fallbacks see nothing there.
cat >"$TMP/procinfo.py" <<'PY'
import ctypes
import struct

_PROC_PIDTBSDINFO = 3
_BSDINFO_SIZE = 136
_SZOMB = 5


def _libproc():
    try:
        return ctypes.CDLL("/usr/lib/libproc.dylib")
    except OSError:
        return None


def darwin_state(pid):
    """Return (stat, ppid, identity) for a live PID from proc_pidinfo, or None."""
    lib = _libproc()
    if lib is None or pid <= 1:
        return None
    buf = ctypes.create_string_buffer(_BSDINFO_SIZE)
    if lib.proc_pidinfo(pid, _PROC_PIDTBSDINFO, 0, buf, _BSDINFO_SIZE) != _BSDINFO_SIZE:
        return None
    (status,) = struct.unpack_from("I", buf.raw, 4)
    (ppid,) = struct.unpack_from("I", buf.raw, 16)
    sec, usec = struct.unpack_from("qq", buf.raw, 120)
    return ("Z" if status == _SZOMB else "S", ppid, f"bsd:{sec}.{usec:06d}")


def darwin_pids():
    """Return every PID above 1 from proc_listallpids, or None."""
    lib = _libproc()
    if lib is None:
        return None
    count = lib.proc_listallpids(None, 0)
    if count <= 0:
        return None
    pids = (ctypes.c_int * (count + 64))()
    count = lib.proc_listallpids(pids, ctypes.sizeof(pids))
    if count <= 0:
        return None
    return [pid for pid in pids[:count] if pid > 1]
PY
export PYTHONPATH="$TMP${PYTHONPATH:+:$PYTHONPATH}"
ISOLATED_HOME="$TMP/default-home"
mkdir -p "$ISOLATED_HOME"
export HOME="$ISOLATED_HOME"
BACKGROUND_PIDS=()
TEST_COMPLETE=0
# Admission and interpreter startup can take seconds on a contended host.
# Bypass/re-entry commands also need startup headroom, even without a slot wait.
COMMAND_TIMEOUT=30

run_with_timeout() {
  local secs="$1"
  shift
  if command -v timeout >/dev/null 2>&1; then
    timeout "$secs" "$@"
  elif command -v gtimeout >/dev/null 2>&1; then
    gtimeout "$secs" "$@"
  else
    "$REAL_PYTHON3" -c '
import os, signal, subprocess, sys
limit = float(sys.argv[1])
proc = subprocess.Popen(sys.argv[2:], start_new_session=True)
def forward(signum, _frame):
    try:
        os.killpg(proc.pid, signum)
    except ProcessLookupError:
        pass
for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
    signal.signal(sig, forward)
try:
    rc = proc.wait(timeout=limit)
except subprocess.TimeoutExpired:
    try:
        os.killpg(proc.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass
    try:
        proc.wait(timeout=2)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        proc.wait()
    sys.exit(124)
sys.exit(128 - rc if rc < 0 else rc)
' "$secs" "$@"
  fi
}

# Clear any build-budget environment inherited from an outer wrapper (e.g. `make ci`).
# Fixtures manage their own slots, lock directory, and admission hermetically [ORB-12350].
unset ORBIT_BUILD_BUDGET ORBIT_BUILD_BUDGET_DIR ORBIT_BUILD_BUDGET_HELD \
  ORBIT_BUILD_BUDGET_SLOT ORBIT_BUILD_SLOTS ORBIT_CARGO_JOBS CARGO_BUILD_JOBS \
  ORBIT_TEST_THREADS NEXTEST_TEST_THREADS RUST_TEST_THREADS \
  _ORBIT_BUILD_BUDGET_TEST_WAIT_INTERVAL_SECONDS
unset ORBIT_ACTIVITY_BUILD_BUDGET_DIR
for var in $(compgen -v ORBIT_BUILD_ 2>/dev/null || true); do
  unset "$var"
done

cleanup() {
  local status=$?
  local pid
  local extra_pids=()
  local pid_file

  # Bash 3.2 can report success after a nounset error inside a function.
  # Cleanup must not turn an incomplete assertion run into a passing gate.
  if [[ "$status" == 0 && "$TEST_COMPLETE" != 1 ]]; then
    status=1
  fi

  if [[ -d "$TMP" ]]; then
    while IFS= read -r -d '' pid_file; do
      if [[ -s "$pid_file" ]]; then
        extra_pids+=("$(cat "$pid_file" 2>/dev/null || true)")
      fi
    done < <(find "$TMP" -maxdepth 3 \( -name 'detached-pid' -o -name 'helper-pid-*' -o -name 'watch-pid' \) -print0 2>/dev/null || true)
  fi

  local all_pids=()
  if ((${#BACKGROUND_PIDS[@]})); then
    all_pids+=("${BACKGROUND_PIDS[@]}")
  fi
  if ((${#extra_pids[@]})); then
    all_pids+=("${extra_pids[@]}")
  fi

  if ((${#all_pids[@]})); then
    "$REAL_PYTHON3" - "${all_pids[@]}" <<'CLEANUP_PY' 2>/dev/null || true
import os
import signal
import subprocess
import sys
import time

try:
    from procinfo import darwin_pids, darwin_state
except ImportError:
    def darwin_pids():
        return None

    def darwin_state(_pid):
        return None


def read_process_state(pid):
    try:
        with open(f"/proc/{pid}/stat", "rb") as handle:
            fields = handle.read().decode(errors="replace").rsplit(")", 1)[1].split()
        return fields[0], int(fields[1]), f"proc:{fields[19]}"
    except FileNotFoundError:
        # Without procfs (macOS) a missing stat file says nothing about the PID.
        if os.path.isdir("/proc/self"):
            return None
    except (OSError, IndexError, ValueError):
        pass
    if os.path.isdir("/proc/self"):
        return None
    state = darwin_state(pid)
    if state is not None:
        return state
    try:
        env = dict(os.environ, LC_ALL="C", TZ="UTC")
        done = subprocess.run(
            ["ps", "-o", "stat=,ppid=,lstart=", "-p", str(pid)],
            capture_output=True, text=True, env=env, timeout=5, check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if done.returncode != 0:
        return None
    parts = done.stdout.split()
    if len(parts) < 7 or not parts[1].isdigit():
        return None
    return parts[0], int(parts[1]), f"ps:{' '.join(parts[2:])}"


def snapshot_processes():
    if os.path.isdir("/proc/self"):
        entries = {}
        try:
            names = os.listdir("/proc")
        except OSError:
            names = []
        for name in names:
            if not name.isdigit():
                continue
            pid = int(name)
            if pid <= 1:
                continue
            state = read_process_state(pid)
            if state is not None:
                entries[pid] = state
        return entries

    pids = darwin_pids()
    if pids is not None:
        entries = {}
        for pid in pids:
            state = darwin_state(pid)
            if state is not None:
                entries[pid] = state
        return entries

    entries = {}
    try:
        env = dict(os.environ, LC_ALL="C", TZ="UTC")
        ps = subprocess.run(
            ["ps", "-eo", "pid=,ppid=,stat=,lstart="],
            capture_output=True, text=True, env=env, timeout=5, check=False,
        )
        if ps.returncode == 0:
            for line in ps.stdout.splitlines():
                parts = line.split()
                if len(parts) >= 8 and parts[0].isdigit() and parts[1].isdigit():
                    pid = int(parts[0])
                    if pid > 1:
                        entries[pid] = (parts[2], int(parts[1]), f"ps:{' '.join(parts[3:])}")
    except (OSError, subprocess.SubprocessError):
        pass
    return entries


def parse_record(raw):
    text = raw.strip()
    if not text:
        return None
    pid_part, _, ident_part = text.partition(" ")
    if not pid_part.isdigit():
        return None
    pid = int(pid_part)
    ident = ident_part.strip()
    if pid <= 1 or not ident:
        return None
    return pid, ident


def is_owned_alive(pid, expected_ident, state_fn):
    if pid <= 1 or not expected_ident:
        return False
    state = state_fn(pid)
    if state is None:
        return False
    stat, _ppid, current_ident = state
    if stat.startswith("Z"):
        return False
    return current_ident == expected_ident


def cleanup_records(
    raw_records,
    *,
    snapshot_fn=snapshot_processes,
    state_fn=read_process_state,
    kill_fn=os.kill,
    sleep_fn=time.sleep,
    monotonic_fn=time.monotonic,
    grace_seconds=2.0,
    poll_interval=0.02,
):
    roots = []
    for raw in raw_records:
        parsed = parse_record(raw)
        if parsed is not None:
            roots.append(parsed)
    if not roots:
        return

    # Snapshot parent->children and start identities before signalling so orphaned
    # grandchildren cannot hide behind PID 1 reparenting while reused PIDs stay excluded.
    snapshot = snapshot_fn()
    children = {}
    for pid, (stat, ppid, ident) in snapshot.items():
        if pid > 1 and ppid > 1:
            children.setdefault(ppid, []).append((pid, stat, ident))

    targets = []
    seen = set()
    stack = []
    for pid, expected_ident in roots:
        live = snapshot.get(pid)
        if live is None:
            continue
        stat, _ppid, live_ident = live
        if live_ident != expected_ident:
            continue
        stack.append((pid, live_ident, stat))

    while stack:
        pid, ident, stat = stack.pop()
        if pid in seen or pid <= 1 or not ident:
            continue
        seen.add(pid)
        if not stat.startswith("Z"):
            targets.append((pid, ident))
        for child_pid, child_stat, child_ident in children.get(pid, ()):
            if child_pid not in seen and child_ident:
                stack.append((child_pid, child_ident, child_stat))

    if not targets:
        return

    for pid, expected_ident in reversed(targets):
        if is_owned_alive(pid, expected_ident, state_fn):
            try:
                kill_fn(pid, signal.SIGTERM)
            except OSError:
                pass

    deadline = monotonic_fn() + grace_seconds
    remaining = [
        (pid, ident) for pid, ident in targets
        if is_owned_alive(pid, ident, state_fn)
    ]
    while remaining and monotonic_fn() < deadline:
        sleep_fn(poll_interval)
        remaining = [
            (pid, ident) for pid, ident in remaining
            if is_owned_alive(pid, ident, state_fn)
        ]

    for pid, expected_ident in reversed(remaining):
        if is_owned_alive(pid, expected_ident, state_fn):
            try:
                kill_fn(pid, signal.SIGKILL)
            except OSError:
                pass

    kill_deadline = monotonic_fn() + grace_seconds
    remaining = [
        (pid, ident) for pid, ident in remaining
        if is_owned_alive(pid, ident, state_fn)
    ]
    while remaining and monotonic_fn() < kill_deadline:
        sleep_fn(poll_interval)
        remaining = [
            (pid, ident) for pid, ident in remaining
            if is_owned_alive(pid, ident, state_fn)
        ]


if __name__ == "__main__":
    cleanup_records(sys.argv[1:])
CLEANUP_PY
    if ((${#BACKGROUND_PIDS[@]})); then
      local entry
      for entry in "${BACKGROUND_PIDS[@]}"; do
        wait "${entry%% *}" 2>/dev/null || true
      done
    fi
  fi
  rm -rf "$TMP"
  exit "$status"
}
trap cleanup EXIT

fail() {
  printf 'test-build-budget: FAIL: %s\n' "$*" >&2
  exit 1
}

process_identity() {
  local pid="$1"
  "$REAL_PYTHON3" -c '
import os, subprocess, sys
pid = int(sys.argv[1])
if pid <= 1:
    raise SystemExit(1)
try:
    with open(f"/proc/{pid}/stat", "rb") as handle:
        fields = handle.read().decode(errors="replace").rsplit(")", 1)[1].split()
    print(f"proc:{fields[19]}")
    raise SystemExit(0)
except (OSError, IndexError):
    pass
if os.path.isdir("/proc/self"):
    raise SystemExit(1)
from procinfo import darwin_state
state = darwin_state(pid)
if state is not None:
    print(state[2])
    raise SystemExit(0)
env = dict(os.environ, LC_ALL="C", TZ="UTC")
done = subprocess.run(
    ["ps", "-o", "lstart=", "-p", str(pid)],
    capture_output=True, text=True, env=env, timeout=5, check=False,
)
started = " ".join(done.stdout.split())
if done.returncode == 0 and started:
    print(f"ps:{started}")
    raise SystemExit(0)
raise SystemExit(1)
' "$pid" 2>/dev/null || true
}

track_pid() {
  local pid="$1"
  local identity="${2:-}"
  if [[ -z "$identity" ]]; then
    identity="$(process_identity "$pid")"
  fi
  if [[ -n "$identity" ]]; then
    BACKGROUND_PIDS+=("$pid $identity")
  else
    BACKGROUND_PIDS+=("$pid")
  fi
}

_verify_or_signal_pid() {
  local pid="$1" identity="$2" sig_name="${3:-}"
  [[ -n "$pid" && -n "$identity" ]] || return 1
  "$REAL_PYTHON3" -c '
import os, signal, subprocess, sys
pid = int(sys.argv[1])
expected = sys.argv[2]
sig_name = sys.argv[3]
if pid <= 1 or not expected:
    raise SystemExit(1)
state = None
try:
    with open(f"/proc/{pid}/stat", "rb") as handle:
        fields = handle.read().decode(errors="replace").rsplit(")", 1)[1].split()
    state = (fields[0], f"proc:{fields[19]}")
except FileNotFoundError:
    # Without procfs (macOS) a missing stat file says nothing about the PID.
    if os.path.isdir("/proc/self"):
        raise SystemExit(1)
except (OSError, IndexError):
    pass
if state is None and not os.path.isdir("/proc/self"):
    from procinfo import darwin_state
    found = darwin_state(pid)
    if found is not None:
        state = (found[0], found[2])
if state is None and not os.path.isdir("/proc/self"):
    env = dict(os.environ, LC_ALL="C", TZ="UTC")
    done = subprocess.run(
        ["ps", "-o", "stat=,lstart=", "-p", str(pid)],
        capture_output=True, text=True, env=env, timeout=5, check=False,
    )
    parts = done.stdout.split()
    if done.returncode == 0 and len(parts) >= 6:
        started = " ".join(parts[1:])
        state = (parts[0], f"ps:{started}")
if state is None or state[0].startswith("Z") or state[1] != expected:
    raise SystemExit(1)
if sig_name:
    try:
        os.kill(pid, getattr(signal, "SIG" + sig_name))
    except ProcessLookupError:
        raise SystemExit(1)
' "$pid" "$identity" "$sig_name" 2>/dev/null
}

is_owned_process_alive() {
  _verify_or_signal_pid "$1" "$2" ""
}

kill_verified_pid() {
  _verify_or_signal_pid "$1" "$2" "${3:-TERM}"
}

forget_pid() {
  local target="$1"
  local entry
  local remaining=()
  if ((${#BACKGROUND_PIDS[@]})); then
    for entry in "${BACKGROUND_PIDS[@]}"; do
      if [[ "${entry%% *}" != "$target" ]]; then
        remaining+=("$entry")
      fi
    done
  fi

  BACKGROUND_PIDS=()
  # Bash 3.2 treats an empty array expansion as unset under nounset.
  if ((${#remaining[@]})); then
    BACKGROUND_PIDS=("${remaining[@]}")
  fi
}

wait_for() {
  local path="$1"
  "$REAL_PYTHON3" -c '
import os, sys, time
path = sys.argv[1]
deadline = time.monotonic() + 20.0
while time.monotonic() < deadline:
    if os.path.exists(path):
        sys.exit(0)
    time.sleep(0.02)
sys.exit(1)
' "$path" || fail "timed out waiting for $path"
}

wait_for_match() {
  local pattern="$1" path="$2"
  "$REAL_PYTHON3" -c '
import re, sys, time
from pathlib import Path
regex = re.compile(sys.argv[1], re.M)
path = Path(sys.argv[2])
deadline = time.monotonic() + 30.0
while time.monotonic() < deadline:
    try:
        if regex.search(path.read_text(encoding="utf-8", errors="replace")):
            sys.exit(0)
    except OSError:
        pass
    time.sleep(0.02)
sys.exit(1)
' "$pattern" "$path" || fail "timed out waiting for a matching line in $path"
}

mkdir -p "$TMP/state" "$TMP/worktrees/a" "$TMP/worktrees/b" \
  "$TMP/worktrees/c" "$TMP/worktrees/d"

cat >"$TMP/helper.py" <<'PY'
#!/usr/bin/env python3
import fcntl
import os
from pathlib import Path
import signal
import subprocess
import sys
import time


def process_identity(pid):
    try:
        with open(f"/proc/{pid}/stat", "rb") as handle:
            fields = handle.read().decode(errors="replace").rsplit(")", 1)[1].split()
        return f"proc:{fields[19]}"
    except (OSError, IndexError):
        pass
    if os.path.isdir("/proc/self"):
        return None
    from procinfo import darwin_state
    found = darwin_state(pid)
    if found is not None:
        return found[2]
    try:
        env = dict(os.environ, LC_ALL="C", TZ="UTC")
        done = subprocess.run(
            ["ps", "-o", "lstart=", "-p", str(pid)],
            capture_output=True, text=True, env=env, timeout=5, check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    started = " ".join(done.stdout.split())
    return f"ps:{started}" if done.returncode == 0 and started else None

state = Path(sys.argv[1])
label = sys.argv[2]
mode = sys.argv[3]
duration = float(sys.argv[4]) if len(sys.argv) > 4 else 0.0
active = state / "active"
active.mkdir(parents=True, exist_ok=True)
lock_file = (state / "state.lock").open("a+")


def update(event):
    fcntl.flock(lock_file, fcntl.LOCK_EX)
    try:
        if event == "start":
            (active / label).touch()
            current = len(list(active.iterdir()))
            maximum_path = state / "max"
            previous = int(maximum_path.read_text()) if maximum_path.exists() else 0
            maximum_path.write_text(f"{max(previous, current)}\n")
        else:
            (active / label).unlink(missing_ok=True)
        with (state / "events").open("a") as events:
            events.write(
                f"{event} {label} cwd={Path.cwd()} jobs={os.environ.get('CARGO_BUILD_JOBS')} "
                f"slot={os.environ.get('ORBIT_BUILD_BUDGET_SLOT')} "
                f"target={os.environ.get('CARGO_TARGET_DIR')}\n"
            )
        # Publish the start marker only after its events line is written, so a
        # reader that waits on the marker can rely on the events file.
        if event == "start":
            (state / f"started-{label}").touch()
    finally:
        fcntl.flock(lock_file, fcntl.LOCK_UN)


def wait_for_release(wait_seconds):
    deadline = time.monotonic() + wait_seconds
    while (
        not (state / "release-owner").exists()
        and state.exists()
        and time.monotonic() < deadline
    ):
        time.sleep(0.02)


def terminate(_signal, _frame):
    signal.signal(signal.SIGTERM, signal.SIG_DFL)
    if mode == "term-delay":
        (state / "terminating").touch()
        wait_for_release(duration if duration > 0 else 30.0)
    raise SystemExit(143)


helper_pid_file = state / f"helper-pid-{label}"
helper_identity = process_identity(os.getpid())
pid_tmp = state / f"helper-pid-{label}.tmp"
pid_tmp.write_text(
    f"{os.getpid()} {helper_identity}\n" if helper_identity else f"{os.getpid()}\n"
)
os.replace(pid_tmp, helper_pid_file)

signal.signal(signal.SIGTERM, terminate)
block_deadline = time.monotonic() + 60.0
update("start")
try:
    if mode == "sleep":
        time.sleep(duration)
    elif mode == "block":
        while state.exists() and time.monotonic() < block_deadline:
            time.sleep(0.05)
        raise SystemExit("block owner abandoned or watchdog expired")
    elif mode == "term-delay":
        deadline = time.monotonic() + (duration if duration > 0 else 60.0)
        while state.exists() and time.monotonic() < deadline:
            time.sleep(0.05)
    elif mode in {"release-success", "release-fail"}:
        wait_for_release(60.0)
        if mode == "release-fail":
            raise SystemExit(23)
    elif mode == "barrier":
        # Hold the slot until the driver releases the wave. A removed state directory
        # means the driver has exited, and the deadline bounds any other abort.
        wait_for_release(duration)
    elif mode == "fail":
        time.sleep(duration)
        raise SystemExit(23)
    elif mode == "detached":
        if os.fork() == 0:
            os.setsid()
            signal.signal(signal.SIGTERM, signal.SIG_DFL)
            lock_file.close()
            # Publish atomically: the parent polls for this file and must never read it empty.
            detached_identity = process_identity(os.getpid())
            pid_tmp = state / "detached-pid.tmp"
            pid_tmp.write_text(
                f"{os.getpid()} {detached_identity}\n"
                if detached_identity
                else f"{os.getpid()}\n"
            )
            os.replace(pid_tmp, state / "detached-pid")
            deadline = time.monotonic() + 60.0
            while state.exists() and time.monotonic() < deadline:
                time.sleep(0.1)
            raise SystemExit(0)
        wait_for_release(60.0)
finally:
    helper_pid_file.unlink(missing_ok=True)
    update("end")
PY
chmod +x "$TMP/helper.py"

# Release only once every contender either entered or reported a failed admission.
hold_first_wave() {
  local state="$1" expected="$2" total="$3"
  "$REAL_PYTHON3" -c '
from pathlib import Path
import sys, time
state = Path(sys.argv[1])
expected, total = int(sys.argv[2]), int(sys.argv[3])
labels = "abcd"[:total]
deadline = time.monotonic() + 20
while True:
    arrived = [label for label in labels if (state / ("started-" + label)).exists()
               or "waiting for admission" in (state / ("wait-" + label)).read_text(errors="replace")]
    if len(arrived) == total:
        started = list(state.glob("started-*"))
        (state / "release-owner").touch()
        if len(started) != expected:
            print(f"admitted {len(started)} helpers, expected {expected}", file=sys.stderr)
            sys.exit(1)
        break
    if time.monotonic() >= deadline:
        (state / "release-owner").touch()
        print(f"only {len(arrived)} of {total} contenders reached admission", file=sys.stderr)
        sys.exit(1)
    time.sleep(0.02)
' "$state" "$expected" "$total"
}

# Agent subprocesses retain HOME and PATH but receive no ORBIT_* settings.
# The host files must still control admission, and an explicit slot override
# must beat the host file when one is present.
run_agent_environment_case() {
  local case_name="$1" expected_slots="$2" override_slots="${3:-}"
  local home="$TMP/agent-home-$case_name"
  local state="$TMP/agent-state-$case_name"
  local pids=()
  mkdir -p "$home" "$state"

  for label in a b c d; do
    : >"$state/wait-$label"
    if [[ -n "$override_slots" ]]; then
      (env -i HOME="$home" PATH="$PATH" ORBIT_BUILD_SLOTS="$override_slots" \
        "$WRAPPER" -- "$TMP/helper.py" "$state" "$label" barrier 60 2>"$state/wait-$label") &
    else
      (env -i HOME="$home" PATH="$PATH" \
        "$WRAPPER" -- "$TMP/helper.py" "$state" "$label" barrier 60 2>"$state/wait-$label") &
    fi
    pids+=("$!")
    track_pid "$!"
  done

  hold_first_wave "$state" "$expected_slots" 4 || fail "agent contenders failed admission barrier"

  local pid
  for pid in "${pids[@]}"; do
    wait "$pid"
    forget_pid "$pid"
  done
  [[ "$(cat "$state/max")" == "$expected_slots" ]] \
    || fail "$case_name agent environment admitted $(cat "$state/max") commands, expected $expected_slots"
}

# Forward cancellation, but keep admission until the command finishes handling it.
run_termination_delay_case() {
  local termination_state="$1" locks_dir="$2" abort_early="${3:-0}"
  mkdir -p "$termination_state"
  ORBIT_BUILD_BUDGET_DIR="$locks_dir" ORBIT_BUILD_SLOTS=1 \
    "$WRAPPER" -- "$TMP/helper.py" "$termination_state" owner term-delay &
  owner_pid=$!
  track_pid "$owner_pid"
  wait_for "$termination_state/started-owner"
  local helper_pid helper_identity
  read -r helper_pid helper_identity <"$termination_state/helper-pid-owner"
  [[ -n "$helper_pid" && -n "$helper_identity" ]] \
    || fail "termination helper did not record PID and start identity"
  kill -TERM "$owner_pid"
  wait_for "$termination_state/terminating"
  ORBIT_BUILD_BUDGET_DIR="$locks_dir" ORBIT_BUILD_SLOTS=1 \
    _ORBIT_BUILD_BUDGET_TEST_WAIT_INTERVAL_SECONDS=0.05 \
    run_with_timeout "$COMMAND_TIMEOUT" "$WRAPPER" -- "$TMP/helper.py" "$termination_state" queued sleep 0.01 \
    2>"$termination_state/queued.err" &
  queued_pid=$!
  track_pid "$queued_pid"
  wait_for_match '^build-budget: still waiting for admission \(elapsed [0-9]+\.[0-9]s\)$' \
    "$termination_state/queued.err"
  [[ ! -e "$termination_state/started-queued" ]] \
    || fail "cancellation released the slot before the command finished"
  if [[ "$abort_early" == "1" ]]; then
    if [[ -n "${TEST_ABORT_RECORD:-}" ]]; then
      printf '%s %s\n%s %s\n%s %s\n%s\n' \
        "$owner_pid" "$(process_identity "$owner_pid")" \
        "$helper_pid" "$helper_identity" \
        "$queued_pid" "$(process_identity "$queued_pid")" \
        "$TMP" >"$TEST_ABORT_RECORD"
    fi
    fail "simulated assertion failure before release-owner"
  fi
  touch "$termination_state/release-owner"
  set +e
  wait "$owner_pid"
  owner_status=$?
  set -e
  forget_pid "$owner_pid"
  [[ "$owner_status" == "143" ]] || fail "cancellation lost the command's exit status"
  wait "$queued_pid" || fail "cancellation did not release admission after the command exited"
  forget_pid "$queued_pid"
}

# Each `bash "$0"` sub-run below sets _TEST_BUILD_BUDGET_MODE. Dispatch it here,
# before the cases above and below, so a sub-run executes only its own mode
# inside its timeout instead of repeating every earlier case.
if [[ "${_TEST_BUILD_BUDGET_MODE:-}" == "cancellation-abort" ]]; then
  run_termination_delay_case "$TMP/termination-abort" "${_TEST_BUILD_BUDGET_LOCKS:?}" 1
  exit 1
fi

if [[ "${_TEST_BUILD_BUDGET_MODE:-}" == "completed-helper-reused-pid" ]]; then
  mkdir -p "$TMP/reused-state"
  read -r target_pid target_ident <<<"${_TEST_REUSED_TARGET:?}"
  # Simulate completed helper, detached, and watch records whose PIDs now match
  # an unrelated live process (via a different start identity), plus a bare PID.
  printf '%s %s\n' "$target_pid" "$target_ident" >"$TMP/reused-state/helper-pid-completed"
  printf '%s %s\n' "$target_pid" "$target_ident" >"$TMP/reused-state/detached-pid"
  printf '%s %s\n' "$target_pid" "$target_ident" >"$TMP/reused-state/watch-pid"
  printf '%s\n' "$target_pid" >"$TMP/reused-state/helper-pid-bare"
  TEST_COMPLETE=1
  exit 0
fi

# Mutation control: a wrapper that admits every contender must fail the barrier.
control_state="$TMP/over-admission"
mkdir -p "$control_state"
control_pids=()
for label in a b c d; do
  : >"$control_state/wait-$label"
  "$TMP/helper.py" "$control_state" "$label" barrier 60 &
  control_pids+=("$!")
  track_pid "$!"
done
if hold_first_wave "$control_state" 2 4; then
  fail "over-admission control was accepted"
fi
for pid in "${control_pids[@]}"; do
  wait "$pid"
  forget_pid "$pid"
done

run_agent_environment_case agent-default 2

agent_host_home="$TMP/agent-home-agent-host-file"
mkdir -p "$agent_host_home/.orbit/cache/build-budget"
printf '4\n' >"$agent_host_home/.orbit/cache/build-budget/slots"
printf '6\n' >"$agent_host_home/.orbit/cache/build-budget/cargo-jobs"
run_agent_environment_case agent-host-file 4
env -i HOME="$agent_host_home" PATH="$PATH" \
  "$WRAPPER" -- "$TMP/helper.py" "$TMP/agent-job-file" jobs-from-host-file sleep 0.01
grep -Fq 'jobs=6' "$TMP/agent-job-file/events" || fail "host cargo-jobs file was not honored"
env -i HOME="$agent_host_home" PATH="$PATH" ORBIT_CARGO_JOBS=7 \
  "$WRAPPER" -- "$TMP/helper.py" "$TMP/agent-job-override" jobs-from-env sleep 0.01
grep -Fq 'jobs=7' "$TMP/agent-job-override/events" || fail "ORBIT_CARGO_JOBS did not override the host file"

agent_override_home="$TMP/agent-home-agent-override"
mkdir -p "$agent_override_home/.orbit/cache/build-budget"
printf '4\n' >"$agent_override_home/.orbit/cache/build-budget/slots"
run_agent_environment_case agent-override 1 1

for invalid_slots in banana 129; do
  invalid_home="$TMP/agent-home-invalid-$invalid_slots"
  mkdir -p "$invalid_home/.orbit/cache/build-budget"
  printf '%s\n' "$invalid_slots" >"$invalid_home/.orbit/cache/build-budget/slots"
  set +e
  env -i HOME="$invalid_home" PATH="$PATH" "$WRAPPER" -- true \
    >/dev/null 2>"$TMP/invalid-host-slots.err"
  status=$?
  set -e
  [[ "$status" == "64" ]] || fail "host slots value $invalid_slots returned $status instead of 64"
  grep -Fq 'ORBIT_BUILD_SLOTS must be a decimal integer from 1 through 128' \
    "$TMP/invalid-host-slots.err" || fail "host slots value $invalid_slots had the wrong validation message"
done

# Different worktree paths share two slots, and the first wave reaches both.
pids=()
for label in a b c d; do
  : >"$TMP/state/wait-$label"
  (
    cd "$TMP/worktrees/$label"
    CARGO_TARGET_DIR="$TMP/targets/$label" ORBIT_BUILD_BUDGET_DIR="$TMP/locks-cross" \
      ORBIT_BUILD_SLOTS=2 ORBIT_CARGO_JOBS=3 \
      "$WRAPPER" -- "$TMP/helper.py" "$TMP/state" "$label" barrier 60 2>"$TMP/state/wait-$label"
  ) &
  pids+=("$!")
  track_pid "$!"
done
hold_first_wave "$TMP/state" 2 4 || fail "cross-worktree contenders failed admission barrier"
for pid in "${pids[@]}"; do
  wait "$pid"
  forget_pid "$pid"
done
[[ "$(cat "$TMP/state/max")" == "2" ]] || fail "cross-worktree concurrency was not exactly two"
[[ "$(grep -c '^start ' "$TMP/state/events")" == "4" ]] || fail "not all cross-worktree commands ran"
[[ "$(grep -c '^start .* jobs=3 ' "$TMP/state/events")" == "4" ]] || fail "Cargo job limit was not exported"
for label in a b c d; do
  grep -Fq "target=$TMP/targets/$label" "$TMP/state/events" || fail "$label lost its private target directory"
done

run_queue_case() {
  local case_name="$1" first_mode="$2" waiter_delay="${3:-0}"
  local case_state="$TMP/$case_name"
  local owner_status owner_mode wait_interval=0.05
  mkdir -p "$case_state"
  case "$first_mode" in
    sleep) owner_mode=release-success ;;
    fail) owner_mode=release-fail ;;
    block) owner_mode=block ;;
  esac
  ORBIT_BUILD_BUDGET_DIR="$TMP/locks-$case_name" ORBIT_BUILD_SLOTS=1 \
    "$WRAPPER" -- "$TMP/helper.py" "$case_state" owner "$owner_mode" 0.25 &
  local owner_pid=$!
  track_pid "$owner_pid"
  wait_for "$case_state/started-owner"
  # Exercise a waiter starting after the old 0.25-second owner lifetime.
  if [[ "$waiter_delay" != 0 ]]; then
    "$REAL_PYTHON3" -c 'import sys, time; time.sleep(float(sys.argv[1]))' "$waiter_delay"
  fi
  ORBIT_BUILD_BUDGET_DIR="$TMP/locks-$case_name" ORBIT_BUILD_SLOTS=1 \
    _ORBIT_BUILD_BUDGET_TEST_WAIT_INTERVAL_SECONDS="$wait_interval" \
    run_with_timeout "$COMMAND_TIMEOUT" "$WRAPPER" -- "$TMP/helper.py" "$case_state" queued sleep 0.01 \
    2>"$case_state/queued.err" &
  local queued_pid=$!
  track_pid "$queued_pid"
  wait_for_match '^build-budget: still waiting for admission \(elapsed [0-9]+\.[0-9]s\)$' \
    "$case_state/queued.err"
  [[ ! -e "$case_state/started-queued" ]] || fail "$case_name queue started before the owner released its slot"

  if [[ "$first_mode" == "block" ]]; then
    kill -TERM "$owner_pid"
  else
    touch "$case_state/release-owner"
  fi
  set +e
  wait "$owner_pid" 2>/dev/null
  owner_status=$?
  set -e
  forget_pid "$owner_pid"
  case "$first_mode" in
    sleep) [[ "$owner_status" == "0" ]] || fail "$case_name owner returned $owner_status" ;;
    fail) [[ "$owner_status" == "23" ]] || fail "$case_name did not preserve failure status" ;;
    block) [[ "$owner_status" == "143" ]] || fail "$case_name terminated owner returned $owner_status" ;;
  esac
  wait "$queued_pid"
  forget_pid "$queued_pid"
  [[ -e "$case_state/started-queued" ]] || fail "$case_name queue did not proceed"
}

run_queue_case after-success sleep
run_queue_case after-failure fail
run_queue_case after-termination block
run_queue_case after-termination-delayed block 0.5

# A detached descendant must not retain admission after its direct parent exits.
# fork() deliberately retains inherited descriptors to reproduce the leaked flock.
detached_state="$TMP/detached"
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-detached" ORBIT_BUILD_SLOTS=1 \
  "$WRAPPER" -- "$TMP/helper.py" "$detached_state" owner detached &
owner_pid=$!
track_pid "$owner_pid"
wait_for "$detached_state/detached-pid"
read -r detached_pid detached_identity <"$detached_state/detached-pid"
[[ -n "$detached_pid" && -n "$detached_identity" ]] \
  || fail "detached child did not record PID and start identity"
track_pid "$detached_pid" "$detached_identity"
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-detached" ORBIT_BUILD_SLOTS=1 \
  _ORBIT_BUILD_BUDGET_TEST_WAIT_INTERVAL_SECONDS=0.05 \
  run_with_timeout "$COMMAND_TIMEOUT" "$WRAPPER" -- "$TMP/helper.py" "$detached_state" queued sleep 0.01 \
  2>"$TMP/detached-queue.err" &
queued_pid=$!
track_pid "$queued_pid"
# Wait until the queued wrapper reports it is waiting for admission: that
# proves startup finished, so a missing start marker means it was not admitted.
wait_for_match '^build-budget: still waiting for admission \(elapsed [0-9]+\.[0-9]s\)$' \
  "$TMP/detached-queue.err"
[[ ! -e "$detached_state/started-queued" ]] \
  || fail "detached case admitted a second command while the owner was running"
touch "$detached_state/release-owner"
wait "$owner_pid"
forget_pid "$owner_pid"
wait "$queued_pid" || fail "a surviving detached child retained the build slot"
forget_pid "$queued_pid"
is_owned_process_alive "$detached_pid" "$detached_identity" \
  || fail "detached child exited before the admission assertion"
kill_verified_pid "$detached_pid" "$detached_identity" TERM
forget_pid "$detached_pid"

run_termination_delay_case "$TMP/termination-delay" "$TMP/locks-termination-delay" 0

# An early assertion failure before release-owner must still reap the simulated
# owner, helper child, and queued waiter within bounded cleanup and free the slot.
abort_record="$TMP/termination-abort-record"
abort_locks="$TMP/locks-termination-abort"
set +e
_TEST_BUILD_BUDGET_MODE=cancellation-abort _TEST_BUILD_BUDGET_LOCKS="$abort_locks" \
  TEST_ABORT_RECORD="$abort_record" \
  run_with_timeout 15 bash "$0" >"$TMP/termination-abort.out" 2>"$TMP/termination-abort.err"
abort_status=$?
set -e
[[ "$abort_status" == "1" ]] \
  || fail "cancellation abort control returned $abort_status instead of 1: $(cat "$TMP/termination-abort.err")"
[[ -s "$abort_record" ]] || fail "cancellation abort control did not record pids"
abort_info=()
while IFS= read -r line; do
  abort_info+=("$line")
done <"$abort_record"
[[ "${#abort_info[@]}" -ge 4 ]] || fail "cancellation abort control recorded incomplete metadata"
for entry in "${abort_info[0]}" "${abort_info[1]}" "${abort_info[2]}"; do
  read -r pid ident <<<"$entry"
  [[ -n "$pid" && -n "$ident" ]] \
    || fail "cancellation abort control recorded incomplete identity: '$entry'"
  if is_owned_process_alive "$pid" "$ident"; then
    fail "surviving cancellation fixture process $pid after early assertion failure"
  fi
done
[[ ! -e "${abort_info[3]}" ]] || fail "cancellation abort control left scratch directory ${abort_info[3]}"
ORBIT_BUILD_BUDGET_DIR="$abort_locks" ORBIT_BUILD_SLOTS=1 \
  run_with_timeout 5 "$WRAPPER" -- true \
  || fail "build slot survived cancellation fixture abort"

# End-to-end check: a completed helper/detached/watch record whose PID matches a
# live unrelated process with a different start identity must leave that process
# and its unrelated child completely untouched when cleanup() runs.
unrelated_pids_file="$TMP/unrelated-pids"
"$REAL_PYTHON3" -c '
import os, pathlib, signal, sys
out = pathlib.Path(sys.argv[1])
child = os.fork()
if child == 0:
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    signal.pause()
    raise SystemExit(0)
tmp = out.with_suffix(".tmp")
tmp.write_text(f"{os.getpid()} {child}\n")
os.replace(tmp, out)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
signal.pause()
' "$unrelated_pids_file" &
unrelated_driver_pid=$!
track_pid "$unrelated_driver_pid"
wait_for "$unrelated_pids_file"
read -r unrelated_parent unrelated_child <"$unrelated_pids_file"
unrelated_parent_ident="$(process_identity "$unrelated_parent")"
unrelated_child_ident="$(process_identity "$unrelated_child")"
[[ -n "$unrelated_parent_ident" && -n "$unrelated_child_ident" ]] \
  || fail "could not read unrelated fixture identities"
if [[ "$unrelated_parent_ident" == proc:* ]]; then
  stale_ident="proc:0"
else
  stale_ident="ps:Thu Jan 1 00:00:00 1970"
fi
_TEST_BUILD_BUDGET_MODE=completed-helper-reused-pid \
  _TEST_REUSED_TARGET="$unrelated_parent $stale_ident" \
  run_with_timeout 15 bash "$0" >"$TMP/reused-pid.out" 2>"$TMP/reused-pid.err" \
  || fail "completed-helper-reused-pid sub-run failed: $(cat "$TMP/reused-pid.err")"
is_owned_process_alive "$unrelated_parent" "$unrelated_parent_ident" \
  || fail "cleanup signalled unrelated process $unrelated_parent on reused PID"
is_owned_process_alive "$unrelated_child" "$unrelated_child_ident" \
  || fail "cleanup signalled unrelated child $unrelated_child on reused PID"
kill_verified_pid "$unrelated_child" "$unrelated_child_ident" TERM || true
kill_verified_pid "$unrelated_parent" "$unrelated_parent_ident" TERM || true
wait "$unrelated_driver_pid" 2>/dev/null || true
forget_pid "$unrelated_driver_pid"

# Deterministic probe of the pinned cleanup Python body: verify zero signals for
# completed records with reused PIDs, bare/unknown identities, and escalation PID
# reuse, while surviving owned helpers after a wrapper exit are still cleaned up.
"$REAL_PYTHON3" - "$0" <<'PY' || fail "deterministic cleanup ownership probe failed"
import pathlib
import signal
import sys

source = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
cleanup_section = source.split("<<'CLEANUP_PY'", 1)[1].split("\n", 1)[1]
cleanup_code = cleanup_section.split("\nCLEANUP_PY\n", 1)[0]
ns = {}
exec(compile(cleanup_code, sys.argv[1] + ":CLEANUP_PY", "exec"), ns)
cleanup_records = ns["cleanup_records"]

# 1. Completed helper record with a reused PID and an unrelated child -> 0 signals.
signals = []
snap = {
    4242: ("S", 1, "proc:999"),
    4243: ("S", 4242, "proc:1000"),
}
cleanup_records(
    ["4242 proc:100"],
    snapshot_fn=lambda: snap,
    state_fn=lambda pid: snap.get(pid),
    kill_fn=lambda pid, sig: signals.append((pid, sig)),
    sleep_fn=lambda _: None,
    monotonic_fn=lambda: 0.0,
)
assert signals == [], f"reused PID was signalled: {signals}"

# 2. Bare PID, empty identity, or unreadable live state -> 0 signals.
for bad_record in ("4242", "4242 ", "4242 proc:999"):
    signals = []
    state_map = {} if bad_record == "4242 proc:999" else snap
    cleanup_records(
        [bad_record],
        snapshot_fn=lambda: snap,
        state_fn=lambda pid, m=state_map: m.get(pid),
        kill_fn=lambda pid, sig: signals.append((pid, sig)),
        sleep_fn=lambda _: None,
        monotonic_fn=lambda: 0.0,
    )
    assert signals == [], f"unproven identity {bad_record!r} was signalled: {signals}"

# 3. Wrapper exited (reused PID 3000 with unrelated child 3099), while its owned
#    helper 3001 (reparented to PID 1) and descendant 3002 still hold ownership.
signals = []
clock = [0.0]
snap3 = {
    3000: ("S", 1, "proc:999"),
    3099: ("S", 3000, "proc:1000"),
    3001: ("S", 1, "proc:200"),
    3002: ("S", 3001, "proc:201"),
}
live3 = dict(snap3)
def kill3(pid, sig):
    signals.append((pid, sig))
    if sig == signal.SIGKILL:
        live3.pop(pid, None)
def sleep3(dt):
    clock[0] += dt
cleanup_records(
    ["3000 proc:100", "3001 proc:200"],
    snapshot_fn=lambda: snap3,
    state_fn=lambda pid: live3.get(pid),
    kill_fn=kill3,
    sleep_fn=sleep3,
    monotonic_fn=lambda: clock[0],
)
assert (3000, signal.SIGTERM) not in signals and (3000, signal.SIGKILL) not in signals, signals
assert (3099, signal.SIGTERM) not in signals and (3099, signal.SIGKILL) not in signals, signals
assert (3002, signal.SIGTERM) in signals and (3001, signal.SIGTERM) in signals, signals
assert (3002, signal.SIGKILL) in signals and (3001, signal.SIGKILL) in signals, signals

# 4. Escalation PID reuse and unreadable identity:
#    - 5000 (owned root) ignores SIGTERM and must be SIGKILLed.
#    - 5001 (owned child) exits on SIGTERM and its PID is reused by proc:9999 -> NO SIGKILL.
#    - 6000 (owned root) loses readable identity after SIGTERM -> NO SIGKILL.
signals = []
clock = [0.0]
snap4 = {
    5000: ("S", 1, "proc:500"),
    5001: ("S", 5000, "proc:501"),
    6000: ("S", 1, "proc:600"),
}
live4 = dict(snap4)
def kill4(pid, sig):
    signals.append((pid, sig))
    if sig == signal.SIGTERM:
        if pid == 5001:
            live4[5001] = ("S", 1, "proc:9999")
        elif pid == 6000:
            live4.pop(6000, None)
    elif sig == signal.SIGKILL:
        live4.pop(pid, None)
cleanup_records(
    ["5000 proc:500", "6000 proc:600"],
    snapshot_fn=lambda: snap4,
    state_fn=lambda pid: live4.get(pid),
    kill_fn=kill4,
    sleep_fn=sleep3,
    monotonic_fn=lambda: clock[0],
)
assert signals == [
    (5001, signal.SIGTERM),
    (5000, signal.SIGTERM),
    (6000, signal.SIGTERM),
    (5000, signal.SIGKILL),
], f"unexpected escalation signals: {signals}"

# 5. Zombie process is treated as already exited (no signals, no grace sleep).
signals = []
sleeps = []
snap5 = {7000: ("Z", 1, "proc:700")}
cleanup_records(
    ["7000 proc:700"],
    snapshot_fn=lambda: snap5,
    state_fn=lambda pid: snap5.get(pid),
    kill_fn=lambda pid, sig: signals.append((pid, sig)),
    sleep_fn=lambda dt: sleeps.append(dt),
    monotonic_fn=lambda: 0.0,
)
assert signals == [] and sleeps == [], (signals, sleeps)

# 6. Escalation race during SIGKILL loop: parent 8000 exits when child 8001 is
#    SIGKILLed and is immediately reused by proc:8888 -> 8000 receives NO SIGKILL.
signals = []
clock = [0.0]
snap6 = {
    8000: ("S", 1, "proc:800"),
    8001: ("S", 8000, "proc:801"),
}
live6 = dict(snap6)
def kill6(pid, sig):
    signals.append((pid, sig))
    if sig == signal.SIGKILL and pid == 8001:
        live6.pop(8001, None)
        live6[8000] = ("S", 1, "proc:8888")
cleanup_records(
    ["8000 proc:800"],
    snapshot_fn=lambda: snap6,
    state_fn=lambda pid: live6.get(pid),
    kill_fn=kill6,
    sleep_fn=sleep3,
    monotonic_fn=lambda: clock[0],
)
assert signals == [
    (8001, signal.SIGTERM),
    (8000, signal.SIGTERM),
    (8001, signal.SIGKILL),
], f"unexpected late-escalation signals: {signals}"
PY

# Check actual signal termination, not just the equivalent shell exit code.
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-signals" ORBIT_BUILD_SLOTS=1 \
  run_with_timeout "$COMMAND_TIMEOUT" "$REAL_PYTHON3" - "$WRAPPER" "$TMP" "$COMMAND_TIMEOUT" <<'PY'
from pathlib import Path
import signal
import subprocess
import sys
import time

wrapper, scratch, command_timeout = sys.argv[1:]
command_timeout = float(command_timeout)
signal.signal(signal.SIGTERM, signal.SIG_DFL)
for signum in (signal.SIGTERM, signal.SIGKILL):
    child = subprocess.run([wrapper, "--", sys.executable, "-c",
                            "import os,sys; os.kill(os.getpid(), int(sys.argv[1]))",
                            str(signum)])
    assert child.returncode == -signum, child.returncode

for signum in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
    # The test runner can inherit ignored signals; this case requires delivery.
    signal.signal(signum, signal.SIG_DFL)
    ready = Path(scratch) / f"signal-ready-{signum}"
    child = subprocess.Popen([wrapper, "--", sys.executable, "-c",
                              "import pathlib,signal,sys; "
                              "pathlib.Path(sys.argv[1]).touch(); signal.pause()",
                              str(ready)], stderr=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + command_timeout
        while not ready.exists():
            assert time.monotonic() < deadline, "signal command never started"
            time.sleep(0.01)
        child.send_signal(signum)
        assert child.wait(timeout=command_timeout) == -signum, child.returncode
    finally:
        if child.poll() is None:
            child.terminate()
        child.wait(timeout=command_timeout)
PY

# A held slot produces bounded diagnostics on stderr while the wrapped command
# remains queued. The private interval override keeps this process test short.
wait_state="$TMP/wait-reporting"
mkdir -p "$wait_state"
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-wait-reporting" ORBIT_BUILD_SLOTS=1 \
  "$WRAPPER" -- "$TMP/helper.py" "$wait_state" owner block 0 &
owner_pid=$!
track_pid "$owner_pid"
wait_for "$wait_state/started-owner"
wait_interval=0.05
wait_started="$(python3 -c 'import time; print(time.monotonic())')"
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-wait-reporting" ORBIT_BUILD_SLOTS=1 \
  _ORBIT_BUILD_BUDGET_TEST_WAIT_INTERVAL_SECONDS="$wait_interval" \
  run_with_timeout "$COMMAND_TIMEOUT" "$WRAPPER" -- bash -c 'printf "wrapped stdout\\n"; exit 23' \
  >"$TMP/wait-command.out" 2>"$TMP/wait-command.err" &
queued_pid=$!
track_pid "$queued_pid"
wait_for_match '^build-budget: still waiting for admission \(elapsed [0-9]+\.[0-9]s\)$' \
  "$TMP/wait-command.err"
[[ ! -s "$TMP/wait-command.out" ]] || fail "wait-reporting command ran before the owner released its slot"
[[ -e "$wait_state/active/owner" ]] || fail "wait-reporting owner lost its held slot"
grep -Fq "build-budget: waiting for admission (slots=1, budget_dir=$TMP/locks-wait-reporting)" \
  "$TMP/wait-command.err" || fail "wait-reporting start line omitted slot count or budget directory"
grep -Eq '^build-budget: still waiting for admission \(elapsed [0-9]+\.[0-9]s\)$' \
  "$TMP/wait-command.err" || fail "wait-reporting progress line did not include elapsed time"
# Polling can take longer than one interval. Check the observed rate, allowing
# two lines for sampling/startup boundaries rather than a fixed total count.
python3 - "$TMP/wait-command.err" "$wait_started" "$wait_interval" <<'PY' \
  || fail "wait-reporting emitted too many progress lines while queued"
from pathlib import Path
import sys
import time

path, started, interval = sys.argv[1:]
lines = Path(path).read_text().splitlines()
progress_lines = sum(line.startswith("build-budget: still waiting for admission ") for line in lines)
elapsed = time.monotonic() - float(started)
assert progress_lines <= elapsed / float(interval) + 2, (progress_lines, elapsed)
PY

# Both documented bypass paths execute immediately even while the only slot is held.
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-wait-reporting" ORBIT_BUILD_SLOTS=1 \
  ORBIT_BUILD_BUDGET_HELD=1 _ORBIT_BUILD_BUDGET_TEST_WAIT_INTERVAL_SECONDS=0.05 \
  run_with_timeout "$COMMAND_TIMEOUT" "$WRAPPER" -- bash -c 'printf "reentry stdout\\n"' \
  >"$TMP/reentry.out" 2>"$TMP/reentry.err" \
  || fail "held-marker re-entry tried to acquire a second slot"
[[ "$(cat "$TMP/reentry.out")" == "reentry stdout" ]] || fail "held-marker re-entry changed stdout"
[[ ! -s "$TMP/reentry.err" ]] || fail "held-marker re-entry emitted admission diagnostics"
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-wait-reporting" ORBIT_BUILD_SLOTS=1 ORBIT_BUILD_BUDGET=0 \
  _ORBIT_BUILD_BUDGET_TEST_WAIT_INTERVAL_SECONDS=0.05 \
  run_with_timeout "$COMMAND_TIMEOUT" "$WRAPPER" -- bash -c 'printf "bypass stdout\\n"' \
  >"$TMP/bypass-held.out" 2>"$TMP/bypass-held.err" \
  || fail "budget bypass tried to acquire a slot"
[[ "$(cat "$TMP/bypass-held.out")" == "bypass stdout" ]] || fail "budget bypass changed stdout"
[[ ! -s "$TMP/bypass-held.err" ]] || fail "budget bypass emitted admission diagnostics"

kill -TERM "$owner_pid"
set +e
wait "$owner_pid" 2>/dev/null
owner_status=$?
wait "$queued_pid"
queued_status=$?
set -e
forget_pid "$owner_pid"
forget_pid "$queued_pid"
[[ "$owner_status" == "143" ]] || fail "wait-reporting owner returned $owner_status after termination"
[[ "$queued_status" == "23" ]] || fail "wait-reporting changed wrapped command exit status to $queued_status"
[[ "$(cat "$TMP/wait-command.out")" == "wrapped stdout" ]] || fail "wait-reporting changed wrapped command stdout"
grep -Eq '^build-budget: acquired slot 1 after [0-9]+\.[0-9]s$' \
  "$TMP/wait-command.err" || fail "wait-reporting did not report the acquired slot and total wait"
[[ "$(grep -c '^build-budget: waiting for admission ' "$TMP/wait-command.err")" == "1" ]] \
  || fail "wait-reporting did not emit exactly one start line"
[[ "$(grep -c '^build-budget: acquired slot ' "$TMP/wait-command.err")" == "1" ]] \
  || fail "wait-reporting did not emit exactly one acquired line"

# Immediate acquisition remains silent and preserves command output.
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-immediate" ORBIT_BUILD_SLOTS=1 \
  "$WRAPPER" -- bash -c 'printf "immediate stdout\\n"' \
  >"$TMP/immediate.out" 2>"$TMP/immediate.err"
[[ "$(cat "$TMP/immediate.out")" == "immediate stdout" ]] || fail "immediate acquisition changed stdout"
[[ ! -s "$TMP/immediate.err" ]] || fail "immediate acquisition emitted wait diagnostics"

# A nested admitted entry point must not try to acquire a second slot.
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-nested" ORBIT_BUILD_SLOTS=1 ORBIT_CARGO_JOBS=5 \
  CARGO_TARGET_DIR="$TMP/targets/nested" \
  "$WRAPPER" -- "$WRAPPER" -- "$TMP/helper.py" "$TMP/nested" nested block &
owner_pid=$!
track_pid "$owner_pid"
wait_for "$TMP/nested/started-nested"
grep -Fq 'jobs=5' "$TMP/nested/events" || fail "nested command lost Cargo job limit"
grep -Fq 'slot=1' "$TMP/nested/events" || fail "nested command lost slot number"
grep -Fq "target=$TMP/targets/nested" "$TMP/nested/events" || fail "nested command lost target directory"
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-nested" ORBIT_BUILD_SLOTS=1 ORBIT_CARGO_JOBS=5 \
  CARGO_TARGET_DIR="$TMP/targets/queued" \
  _ORBIT_BUILD_BUDGET_TEST_WAIT_INTERVAL_SECONDS=0.05 \
  run_with_timeout "$COMMAND_TIMEOUT" "$WRAPPER" -- "$TMP/helper.py" "$TMP/nested" queued sleep 0.01 \
  2>"$TMP/nested-queued.err" &
queued_pid=$!
track_pid "$queued_pid"
wait_for_match '^build-budget: still waiting for admission \(elapsed [0-9]+\.[0-9]s\)$' \
  "$TMP/nested-queued.err"
[[ ! -e "$TMP/nested/started-queued" ]] || fail "nested command lost its parent's slot"
kill -TERM "$owner_pid"
set +e
wait "$owner_pid"
owner_status=$?
set -e
forget_pid "$owner_pid"
[[ "$owner_status" == "143" ]] || fail "nested command lost its termination status"
wait "$queued_pid" || fail "nested command did not release admission"
forget_pid "$queued_pid"
grep -Eq '^start queued .* jobs=5 slot=1 ' "$TMP/nested/events" \
  || fail "queued command lost Cargo job limit or slot number"
grep -Fq "target=$TMP/targets/queued" "$TMP/nested/events" \
  || fail "queued command lost target directory"

# Exercise a real Make entry point inside an existing admission. The inner
# wrapper inherits the marker and must not wait on the only slot.
cat >"$TMP/fake-cargo" <<'SH'
#!/usr/bin/env bash
printf 'jobs=%s\n' "${CARGO_BUILD_JOBS:-}" >"${FAKE_CARGO_LOG}"
printf '%s\n' "$@" >>"${FAKE_CARGO_LOG}"
SH
chmod +x "$TMP/fake-cargo"
FAKE_CARGO_LOG="$TMP/make.log" ORBIT_BUILD_BUDGET_DIR="$TMP/locks-make" \
  ORBIT_BUILD_SLOTS=1 ORBIT_CARGO_JOBS=9 run_with_timeout "$COMMAND_TIMEOUT" "$WRAPPER" -- \
  make -s -C "$ROOT" check CARGO="$TMP/fake-cargo" BUILD_BUDGET="$WRAPPER"
grep -Fxq 'jobs=9' "$TMP/make.log" || fail "nested Make entry lost Cargo job limit"
grep -Fxq 'check' "$TMP/make.log" || fail "nested Make entry did not invoke cargo check"
grep -Fxq -- '--workspace' "$TMP/make.log" || fail "nested Make entry lost workspace arguments"

# CARGO_BUILD_JOBS is a supported caller override; ORBIT_CARGO_JOBS is more specific.
CARGO_BUILD_JOBS=6 ORBIT_BUILD_BUDGET_DIR="$TMP/locks-override" \
  "$WRAPPER" -- "$TMP/helper.py" "$TMP/override" cargo-override sleep 0.01
grep -Fq 'jobs=6' "$TMP/override/events" || fail "CARGO_BUILD_JOBS override was not honored"
CARGO_BUILD_JOBS=6 ORBIT_CARGO_JOBS=7 ORBIT_BUILD_BUDGET_DIR="$TMP/locks-override" \
  "$WRAPPER" -- "$TMP/helper.py" "$TMP/override" orbit-override sleep 0.01
grep -Fq 'jobs=7' "$TMP/override/events" || fail "ORBIT_CARGO_JOBS did not take precedence"

mkdir -p "$TMP/invalid-home"
for setting in 'ORBIT_BUILD_SLOTS=0' 'ORBIT_BUILD_SLOTS=banana' \
  'ORBIT_CARGO_JOBS=0' 'ORBIT_CARGO_JOBS=4.5' 'ORBIT_BUILD_BUDGET=maybe' \
  'ORBIT_BUILD_LOW_PRIORITY=maybe'; do
  set +e
  env HOME="$TMP/invalid-home" ORBIT_BUILD_BUDGET_DIR="$TMP/locks-invalid" "$setting" "$WRAPPER" -- true >/dev/null 2>"$TMP/invalid.err"
  status=$?
  set -e
  [[ "$status" == "64" ]] || fail "$setting returned $status instead of 64"
  grep -Fq 'build-budget:' "$TMP/invalid.err" || fail "$setting did not explain the invalid value"
done

# The wrapped command must see the test-thread variables it would see unwrapped.
# Bash 3.2 rejects an empty "$@" under nounset, so caller settings expand only when present.
TEST_THREAD_PROBE='printf "%s %s\n" "${NEXTEST_TEST_THREADS-unset}" "${RUST_TEST_THREADS-unset}"'

# expect_test_threads LABEL EXPECTED HOST_FILE_VALUE [VAR=value ...]
# A non-empty HOST_FILE_VALUE is written to the budget directory's test-threads file.
expect_test_threads() {
  local label="$1" expected="$2" host_value="$3"
  local budget="$TMP/test-threads-$label"
  local actual
  shift 3
  mkdir -p "$budget"
  if [[ -n "$host_value" ]]; then
    printf '%s\n' "$host_value" >"$budget/test-threads"
  fi
  actual="$(env -i HOME="$TMP/probe-home" PATH="$PATH" \
    ORBIT_BUILD_BUDGET_DIR="$budget" ORBIT_BUILD_SLOTS=1 ${1+"$@"} \
    "$WRAPPER" -- sh -c "$TEST_THREAD_PROBE")" || fail "$label: wrapper failed"
  [[ "$actual" == "$expected" ]] || fail "$label: expected '$expected', got '$actual'"
}

expect_test_threads host-file "5 5" 5
expect_test_threads env-over-file "3 3" 5 ORBIT_TEST_THREADS=3
expect_test_threads caller-per-variable "2 5" 5 NEXTEST_TEST_THREADS=2
expect_test_threads caller-both "2 7" 5 NEXTEST_TEST_THREADS=2 RUST_TEST_THREADS=7 ORBIT_TEST_THREADS=3
expect_test_threads unset-unchanged "unset unset" ""
expect_test_threads caller-only-unchanged "2 unset" "" NEXTEST_TEST_THREADS=2
expect_test_threads bypass-exports "3 3" "" ORBIT_BUILD_BUDGET=0 ORBIT_TEST_THREADS=3
expect_test_threads reentry-exports "3 3" "" ORBIT_BUILD_BUDGET_HELD=1 ORBIT_TEST_THREADS=3

# Invalid test-thread settings exit 64 before admission, as cargo-jobs does.
for invalid in 0 banana 1025; do
  set +e
  env -i HOME="$TMP/probe-home" PATH="$PATH" ORBIT_BUILD_BUDGET_DIR="$TMP/test-threads-invalid-env" \
    ORBIT_TEST_THREADS="$invalid" "$WRAPPER" -- true >/dev/null 2>"$TMP/invalid-test-threads.err"
  status=$?
  set -e
  [[ "$status" == "64" ]] || fail "ORBIT_TEST_THREADS=$invalid returned $status instead of 64"
  grep -Fq 'build-budget:' "$TMP/invalid-test-threads.err" \
    || fail "ORBIT_TEST_THREADS=$invalid did not explain the invalid value"
done
for invalid in 0 banana 1025; do
  mkdir -p "$TMP/test-threads-invalid-file"
  printf '%s\n' "$invalid" >"$TMP/test-threads-invalid-file/test-threads"
  set +e
  env -i HOME="$TMP/probe-home" PATH="$PATH" ORBIT_BUILD_BUDGET_DIR="$TMP/test-threads-invalid-file" \
    "$WRAPPER" -- true >/dev/null 2>"$TMP/invalid-test-threads.err"
  status=$?
  set -e
  [[ "$status" == "64" ]] || fail "test-threads file value $invalid returned $status instead of 64"
  grep -Fq 'build-budget:' "$TMP/invalid-test-threads.err" \
    || fail "test-threads file value $invalid did not explain the invalid value"
done

# Digit text too long for an integer conversion is one more invalid value: the
# same named bound and status 64, from the environment and from the host files,
# before the wrapped command or the job-count query runs.
oversized="$(printf '9%.0s' $(seq 1 5000))"
mkdir -p "$TMP/oversized-home"
expect_oversized_refusal() {
  local label="$1" bound="$2" status
  shift 2
  rm -f "$TMP/oversized-ran"
  set +e
  env -i HOME="$TMP/oversized-home" PATH="$PATH" OVERSIZED_RAN="$TMP/oversized-ran" ${1+"$@"} \
    >"$TMP/oversized.out" 2>"$TMP/oversized.err"
  status=$?
  set -e
  [[ "$status" == "64" ]] || fail "$label: oversized value returned $status instead of 64"
  grep -Fq "build-budget: $bound; got " "$TMP/oversized.err" \
    || fail "$label: oversized value did not get the named bound diagnostic"
  [[ "$(wc -l <"$TMP/oversized.err" | tr -d ' ')" == "1" && "$(wc -c <"$TMP/oversized.err")" -lt 400 ]] \
    || fail "$label: oversized value was not reported as one bounded line"
  [[ ! -s "$TMP/oversized.out" && ! -e "$TMP/oversized-ran" ]] \
    || fail "$label: the command ran despite an oversized value"
}
slots_bound='ORBIT_BUILD_SLOTS must be a decimal integer from 1 through 128'
jobs_bound='ORBIT_CARGO_JOBS/CARGO_BUILD_JOBS must be a decimal integer from 1 through 1024'
threads_bound='ORBIT_TEST_THREADS must be a decimal integer from 1 through 1024'
oversized_command=("$WRAPPER" -- sh -c ': >"$OVERSIZED_RAN"')
for setting in "ORBIT_BUILD_SLOTS|$slots_bound" "ORBIT_CARGO_JOBS|$jobs_bound" \
  "CARGO_BUILD_JOBS|$jobs_bound" "ORBIT_TEST_THREADS|$threads_bound"; do
  name="${setting%%|*}"
  expect_oversized_refusal "$name" "${setting#*|}" \
    ORBIT_BUILD_BUDGET_DIR="$TMP/oversized-env" "$name=$oversized" "${oversized_command[@]}"
  expect_oversized_refusal "$name with the budget bypassed" "${setting#*|}" \
    ORBIT_BUILD_BUDGET_DIR="$TMP/oversized-env" ORBIT_BUILD_BUDGET=0 "$name=$oversized" "${oversized_command[@]}"
done
expect_oversized_refusal "ORBIT_CARGO_JOBS job query" "$jobs_bound" \
  ORBIT_BUILD_BUDGET_DIR="$TMP/oversized-env" "ORBIT_CARGO_JOBS=$oversized" "$WRAPPER" --cargo-jobs
for setting in "slots|$slots_bound" "cargo-jobs|$jobs_bound" "test-threads|$threads_bound"; do
  file="${setting%%|*}"
  mkdir -p "$TMP/oversized-file-$file"
  printf '%s\n' "$oversized" >"$TMP/oversized-file-$file/$file"
  expect_oversized_refusal "$file file" "${setting#*|}" \
    ORBIT_BUILD_BUDGET_DIR="$TMP/oversized-file-$file" "${oversized_command[@]}"
done
expect_oversized_refusal "cargo-jobs file job query" "$jobs_bound" \
  ORBIT_BUILD_BUDGET_DIR="$TMP/oversized-file-cargo-jobs" "$WRAPPER" --cargo-jobs

# Explicit bypass avoids admission but retains the resolved Cargo job setting.
mkdir -p "$TMP/bypass-home"
HOME="$TMP/bypass-home" ORBIT_BUILD_BUDGET_DIR="$TMP/locks-bypass" \
  ORBIT_BUILD_BUDGET=0 ORBIT_CARGO_JOBS=8 \
  "$WRAPPER" -- "$TMP/helper.py" "$TMP/bypass" bypass sleep 0.01
grep -Fq 'jobs=8' "$TMP/bypass/events" || fail "bypass lost Cargo job setting"
grep -Fq 'slot=None' "$TMP/bypass/events" || fail "bypass unexpectedly acquired a slot"

# Wrapped build children run at lower CPU and IO priority than the caller [ORB-15798].
# The probe prints the child's niceness, then on Linux its IO class from ionice -p.
PRIORITY_PROBE='python3 -c "import os; print(os.getpriority(os.PRIO_PROCESS, 0))"'
if [[ "$(uname -s)" == Linux ]]; then
  PRIORITY_PROBE+='; ionice -p $$'
  mkdir "$TMP/priority-refused"
  cat >"$TMP/priority-refused/ionice" <<'EOF'
#!/bin/sh
ignore=false
while [ "$#" -gt 0 ]; do
  case "$1" in
    -t|--ignore) ignore=true ;;
    --) shift; break ;;
  esac
  shift
done
"$ignore" || exit 79
exec "$@"
EOF
  chmod +x "$TMP/priority-refused/ionice"
  refused_status=0
  PATH="$TMP/priority-refused:$PATH" ORBIT_BUILD_BUDGET_DIR="$TMP/locks-priority-refused" \
    "$WRAPPER" -- sh -c 'exit 42' || refused_status=$?
  [[ "$refused_status" -eq 42 ]] || fail "an IO priority refusal changed the wrapped command's status"
fi

# run_priority_case NAME [VAR=value ...] runs the probe through the wrapper with its own budget.
run_priority_case() {
  local case_name="$1"
  shift
  env -i HOME="$TMP/probe-home" PATH="$PATH" ORBIT_BUILD_BUDGET_DIR="$TMP/locks-priority-$case_name" \
    ORBIT_BUILD_SLOTS=1 ${1+"$@"} "$WRAPPER" -- sh -c "$PRIORITY_PROBE" \
    >"$TMP/priority-$case_name.out" || fail "$case_name: wrapper failed"
}

# assert_lowered_priority NAME checks the child against the caller baseline
# captured in priority-direct.out: at least niceness 10, strictly lowered
# relative to a caller below that floor, and never below a caller already
# at or past it. An absolute >= 10 alone cannot fail under `make ci`, whose
# caller the outer wrapper already reniced to the floor.
assert_lowered_priority() {
  local output="$TMP/priority-$1.out"
  local niceness io_class caller_niceness
  niceness="$(sed -n 1p "$output")"
  caller_niceness="$(sed -n 1p "$TMP/priority-direct.out")"
  [[ "$caller_niceness" =~ ^-?[0-9]+$ ]] \
    || fail "$1: caller baseline niceness was '$caller_niceness', expected a number"
  [[ "$niceness" =~ ^[0-9]+$ && "$niceness" -ge 10 ]] \
    || fail "$1: wrapped child niceness was '$niceness', expected at least 10"
  if [[ "$caller_niceness" -lt 10 ]]; then
    [[ "$niceness" -gt "$caller_niceness" ]] \
      || fail "$1: wrapped child niceness was '$niceness', expected lowered relative to caller baseline '$caller_niceness'"
  else
    [[ "$niceness" -eq "$caller_niceness" ]] \
      || fail "$1: wrapped child niceness was '$niceness', expected caller baseline '$caller_niceness' kept (never lowered past it)"
  fi
  if [[ "$(uname -s)" == Linux ]]; then
    io_class="$(sed -n 2p "$output")"
    [[ "$io_class" == "best-effort: prio 7" || "$io_class" == idle ]] \
      || fail "$1: wrapped child IO class was '$io_class', expected idle or best-effort prio 7"
  fi
}

# The unwrapped probe reports the caller's own priority, which the opt-out must reproduce.
env -i HOME="$TMP/probe-home" PATH="$PATH" sh -c "$PRIORITY_PROBE" >"$TMP/priority-direct.out"
run_priority_case admitted
assert_lowered_priority admitted
run_priority_case bypass ORBIT_BUILD_BUDGET=0
assert_lowered_priority bypass
run_priority_case opt-out-admitted ORBIT_BUILD_LOW_PRIORITY=0
cmp -s "$TMP/priority-direct.out" "$TMP/priority-opt-out-admitted.out" \
  || fail "opt-out admitted command did not restore the caller's priority"
run_priority_case opt-out-bypass ORBIT_BUILD_BUDGET=0 ORBIT_BUILD_LOW_PRIORITY=0
cmp -s "$TMP/priority-direct.out" "$TMP/priority-opt-out-bypass.out" \
  || fail "opt-out bypass command did not restore the caller's priority"

# A caller already nicer than the child floor keeps its level; the wrapper never lowers it.
NICE_PROBE='import os; print(os.getpriority(os.PRIO_PROCESS, 0))'
env -i HOME="$TMP/probe-home" PATH="$PATH" nice -n 15 python3 -c "$NICE_PROBE" >"$TMP/priority-nicer-direct.out"
env -i HOME="$TMP/probe-home" PATH="$PATH" ORBIT_BUILD_BUDGET_DIR="$TMP/locks-priority-nicer" \
  ORBIT_BUILD_SLOTS=1 nice -n 15 "$WRAPPER" -- python3 -c "$NICE_PROBE" \
  >"$TMP/priority-nicer-wrapped.out" || fail "nicer caller: wrapper failed"
cmp -s "$TMP/priority-nicer-direct.out" "$TMP/priority-nicer-wrapped.out" \
  || fail "wrapper lowered a caller already nicer than the child floor"

cat >"$TMP/fake-app" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$@" >"${FAKE_RUN_ARGS}"
touch "${FAKE_RUN_STARTED}"
"$REAL_PYTHON3" -c 'import os, sys, time
deadline = time.monotonic() + 60.0
while not os.path.exists(sys.argv[1]) and time.monotonic() < deadline:
    time.sleep(0.02)
' "${FAKE_RUN_RELEASE}"
exit "${FAKE_RUN_EXIT:-0}"
SH
chmod +x "$TMP/fake-app"

cat >"$TMP/fake-make-cargo" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
cmd="${1:-}"
if [[ "$#" -gt 0 ]]; then
  shift
fi
printf 'event=invoke cmd=%s slot=%s held=%s\n' \
  "$cmd" "${ORBIT_BUILD_BUDGET_SLOT:-}" "${ORBIT_BUILD_BUDGET_HELD:-}" \
  >>"${FAKE_MAKE_LOG}"

case "$cmd" in
  build)
    printf '%s\n' "$@" >>"${FAKE_BUILD_ARGS}"
    case "${FAKE_ARTIFACT_MODE:-ok}" in
      ok)
        app="${FAKE_APP:-}"
        if [[ -z "$app" && -n "${CARGO_TARGET_DIR:-}" ]]; then
          profile="debug"
          for arg in "$@"; do
            if [[ "$arg" == "--release" ]]; then
              profile="release"
              break
            fi
          done
          app="${CARGO_TARGET_DIR}/${profile}/orbit"
        fi
        python3 -c 'import json, sys; print(json.dumps({"reason":"compiler-artifact","executable":sys.argv[1],"target":{"name":"orbit"}}))' "$app"
        ;;
      none)
        python3 -c 'import json; print(json.dumps({"reason":"compiler-artifact","executable":None,"target":{"name":"orbit"}}))'
        ;;
      malformed)
        printf 'not-json\n'
        ;;
      *)
        exit 64
        ;;
    esac
    touch "${FAKE_BUILD_STARTED}"
    exit "${FAKE_BUILD_EXIT:-0}"
    ;;
  run)
    printf 'event=invoke cmd=run-after-release\n' >>"${FAKE_MAKE_LOG}"
    printf 'fake cargo run must not run after the build slot is released\n' >&2
    exit 64
    ;;
  watch)
    trap 'exit 143' TERM
    "$REAL_PYTHON3" -c '
import os, subprocess, sys
pid = int(sys.argv[1])
path = sys.argv[2]
identity = None
try:
    with open(f"/proc/{pid}/stat", "rb") as handle:
        fields = handle.read().decode(errors="replace").rsplit(")", 1)[1].split()
    identity = f"proc:{fields[19]}"
except (OSError, IndexError):
    pass
if identity is None and not os.path.isdir("/proc/self"):
    from procinfo import darwin_state
    found = darwin_state(pid)
    if found is not None:
        identity = found[2]
if identity is None and not os.path.isdir("/proc/self"):
    env = dict(os.environ, LC_ALL="C", TZ="UTC")
    done = subprocess.run(
        ["ps", "-o", "lstart=", "-p", str(pid)],
        capture_output=True, text=True, env=env, timeout=5, check=False,
    )
    started = " ".join(done.stdout.split())
    if done.returncode == 0 and started:
        identity = f"ps:{started}"
tmp = path + ".tmp"
with open(tmp, "w") as out:
    out.write(f"{pid} {identity}\n" if identity else f"{pid}\n")
os.replace(tmp, path)
' "$$" "${FAKE_WATCH_PID}"
    commands=()
    while [[ "$#" -gt 0 ]]; do
      if [[ "$1" == "-s" ]]; then
        [[ "$#" -ge 2 ]] || exit 2
        commands+=("$2")
        shift 2
      else
        shift
      fi
    done
    [[ "${#commands[@]}" -gt 0 ]] || exit 2
    export FAKE_WATCH_ITER=1
    for shell_cmd in "${commands[@]}"; do
      sh -c "$shell_cmd"
    done
    touch "${FAKE_WATCH_IDLE}"
    "$REAL_PYTHON3" -c 'import os, sys, time
deadline = time.monotonic() + 60.0
while not os.path.exists(sys.argv[1]) and time.monotonic() < deadline:
    time.sleep(0.02)
' "${FAKE_WATCH_AGAIN}"
    export FAKE_WATCH_ITER=2
    for shell_cmd in "${commands[@]}"; do
      sh -c "$shell_cmd"
    done
    touch "${FAKE_WATCH_SECOND}"
    exec "$REAL_PYTHON3" -c 'import signal, sys
signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
signal.pause()
'
    ;;
  check|test)
    printf 'event=iteration cmd=%s iter=%s slot=%s held=%s\n' \
      "$cmd" "${FAKE_WATCH_ITER:-}" "${ORBIT_BUILD_BUDGET_SLOT:-}" \
      "${ORBIT_BUILD_BUDGET_HELD:-}" >>"${FAKE_MAKE_LOG}"
    touch "${FAKE_WATCH_DIR}/started-${cmd}-${FAKE_WATCH_ITER:-unknown}"
    if [[ "$cmd" == "check" && "${FAKE_WATCH_ITER:-}" == "1" ]]; then
      "$REAL_PYTHON3" -c 'import os, sys, time
deadline = time.monotonic() + 60.0
while not os.path.exists(sys.argv[1]) and time.monotonic() < deadline:
    time.sleep(0.02)
' "${FAKE_WATCH_RELEASE}"
    fi
    ;;
  *)
    exit 64
    ;;
esac
SH
chmod +x "$TMP/fake-make-cargo"

# make run admits compilation, then launches the resolved binary without cargo run.
FAKE_APP="$TMP/fake-app"
FAKE_MAKE_LOG="$TMP/make-run.log"
FAKE_BUILD_ARGS="$TMP/make-run-build-args"
FAKE_BUILD_STARTED="$TMP/make-run-build-started"
FAKE_RUN_ARGS="$TMP/make-run-app-args"
FAKE_RUN_STARTED="$TMP/make-run-app-started"
FAKE_RUN_RELEASE="$TMP/make-run-app-release"
FAKE_RUN_EXIT=0
FAKE_BUILD_EXIT=0
FAKE_ARTIFACT_MODE=ok
FAKE_WATCH_DIR="$TMP/run-unused-watch"
mkdir -p "$FAKE_WATCH_DIR"
: >"$FAKE_MAKE_LOG"
: >"$FAKE_BUILD_ARGS"
export FAKE_APP FAKE_MAKE_LOG FAKE_BUILD_ARGS FAKE_BUILD_STARTED FAKE_RUN_ARGS \
  FAKE_RUN_STARTED FAKE_RUN_RELEASE FAKE_RUN_EXIT FAKE_BUILD_EXIT \
  FAKE_ARTIFACT_MODE FAKE_WATCH_DIR

ORBIT_BUILD_BUDGET_DIR="$TMP/locks-run" ORBIT_BUILD_SLOTS=1 \
  make -s -C "$ROOT" run CARGO="$TMP/fake-make-cargo" BUILD_BUDGET="$WRAPPER" \
  ARGS='alpha beta' >"$TMP/make-run.out" 2>"$TMP/make-run.err" &
RUN_PID=$!
track_pid "$RUN_PID"
wait_for "$FAKE_RUN_STARTED"
grep -Eq '^event=invoke cmd=build slot=1 held=1$' "$FAKE_MAKE_LOG" \
  || fail "make run build was not admitted"
[[ "$(grep -c '^event=invoke cmd=build ' "$FAKE_MAKE_LOG")" == "1" ]] \
  || fail "make run invoked cargo build more than once"
if grep -Eq '^event=invoke cmd=run' "$FAKE_MAKE_LOG"; then
  fail "make run invoked a compilation-capable cargo run after slot release"
fi
grep -Fxq -- '-p' "$FAKE_BUILD_ARGS" && grep -Fxq -- 'orbit-cli' "$FAKE_BUILD_ARGS" \
  && grep -Fxq -- '--bin' "$FAKE_BUILD_ARGS" && grep -Fxq -- 'orbit' "$FAKE_BUILD_ARGS" \
  && grep -Fxq -- '--message-format=json-render-diagnostics' "$FAKE_BUILD_ARGS" \
  || fail "make run build lost package, binary, or artifact-format arguments"
printf 'alpha\nbeta\n' >"$TMP/expected-run-args"
diff -q "$FAKE_RUN_ARGS" "$TMP/expected-run-args" >/dev/null \
  || fail "make run did not preserve application arguments"
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-run" ORBIT_BUILD_SLOTS=1 \
  run_with_timeout "$COMMAND_TIMEOUT" "$WRAPPER" -- true \
  || fail "make run application runtime retained the build slot"
touch "$FAKE_RUN_RELEASE"
set +e
wait "$RUN_PID"
run_status=$?
set -e
forget_pid "$RUN_PID"
[[ "$run_status" == "0" ]] || fail "make run lost a successful application exit ($run_status)"

FAKE_RUN_EXIT=42
export FAKE_RUN_EXIT
rm -f "$FAKE_RUN_STARTED"
: >"$FAKE_MAKE_LOG"
: >"$FAKE_BUILD_ARGS"
touch "$FAKE_RUN_RELEASE"
set +e
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-run" ORBIT_BUILD_SLOTS=1 \
  make -s -C "$ROOT" run CARGO="$TMP/fake-make-cargo" BUILD_BUDGET="$WRAPPER" \
  ARGS='alpha beta' >"$TMP/make-run-fail.out" 2>"$TMP/make-run-fail.err"
fail_status=$?
set -e
[[ "$fail_status" != "0" ]] || fail "make run succeeded despite application exit 42"
grep -Fq 'Error 42' "$TMP/make-run-fail.err" \
  || fail "make run did not report application exit status 42"
if grep -Eq '^event=invoke cmd=run' "$FAKE_MAKE_LOG"; then
  fail "failing make run invoked cargo run after slot release"
fi

assert_make_run_does_not_start_app() {
  local label="$1"
  rm -f "$FAKE_RUN_STARTED"
  : >"$FAKE_MAKE_LOG"
  : >"$FAKE_BUILD_ARGS"
  set +e
  ORBIT_BUILD_BUDGET_DIR="$TMP/locks-run" ORBIT_BUILD_SLOTS=1 \
    make -s -C "$ROOT" run CARGO="$TMP/fake-make-cargo" BUILD_BUDGET="$WRAPPER" \
    ARGS='should-not-run' >"$TMP/make-run-$label.out" 2>"$TMP/make-run-$label.err"
  local status=$?
  set -e
  [[ "$status" != "0" ]] || fail "make run $label succeeded"
  [[ ! -e "$FAKE_RUN_STARTED" ]] || fail "make run $label executed the built artifact"
  if grep -Eq '^event=invoke cmd=run' "$FAKE_MAKE_LOG"; then
    fail "make run $label invoked cargo run"
  fi
}

FAKE_ARTIFACT_MODE=ok
FAKE_BUILD_EXIT=23
export FAKE_ARTIFACT_MODE FAKE_BUILD_EXIT
assert_make_run_does_not_start_app failed-build
grep -Fq 'Error 23' "$TMP/make-run-failed-build.err" \
  || fail "make run did not stop on cargo build failure"

FAKE_ARTIFACT_MODE=malformed
FAKE_BUILD_EXIT=0
export FAKE_ARTIFACT_MODE FAKE_BUILD_EXIT
assert_make_run_does_not_start_app malformed-artifact
grep -Fq 'make run: cargo did not report an executable' "$TMP/make-run-malformed-artifact.err" \
  || fail "make run did not reject malformed cargo artifact JSON"

FAKE_ARTIFACT_MODE=none
export FAKE_ARTIFACT_MODE
assert_make_run_does_not_start_app missing-executable
grep -Fq 'make run: cargo did not report an executable' "$TMP/make-run-missing-executable.err" \
  || fail "make run did not reject a cargo artifact without an executable"

FAKE_ARTIFACT_MODE=ok
FAKE_BUILD_EXIT=0
export FAKE_ARTIFACT_MODE FAKE_BUILD_EXIT

# make watch admits each check/test iteration; idle watcher lifetime does not hold a slot.
FAKE_MAKE_LOG="$TMP/make-watch.log"
FAKE_WATCH_DIR="$TMP/watch-state"
FAKE_WATCH_IDLE="$TMP/watch-idle"
FAKE_WATCH_AGAIN="$TMP/watch-again"
FAKE_WATCH_SECOND="$TMP/watch-second"
FAKE_WATCH_PID="$TMP/watch-pid"
FAKE_WATCH_RELEASE="$TMP/watch-release"
mkdir -p "$FAKE_WATCH_DIR"
: >"$FAKE_MAKE_LOG"
export FAKE_MAKE_LOG FAKE_WATCH_DIR FAKE_WATCH_IDLE FAKE_WATCH_AGAIN \
  FAKE_WATCH_SECOND FAKE_WATCH_PID FAKE_WATCH_RELEASE

ORBIT_BUILD_BUDGET_DIR="$TMP/locks-watch" ORBIT_BUILD_SLOTS=1 \
  make -s -C "$ROOT" watch CARGO="$TMP/fake-make-cargo" BUILD_BUDGET="$WRAPPER" \
  >"$TMP/make-watch.out" 2>"$TMP/make-watch.err" &
WATCH_MAKE_PID=$!
track_pid "$WATCH_MAKE_PID"
wait_for "$FAKE_WATCH_DIR/started-check-1"
# Probe in the background and wait until it reports waiting for admission:
# that proves startup finished, so still running means the check holds its
# slot, not that the probe was slow to start.
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-watch" ORBIT_BUILD_SLOTS=1 \
  _ORBIT_BUILD_BUDGET_TEST_WAIT_INTERVAL_SECONDS=0.05 \
  run_with_timeout "$COMMAND_TIMEOUT" "$WRAPPER" -- true \
  2>"$TMP/watch-probe.err" &
probe_pid=$!
track_pid "$probe_pid"
wait_for_match '^build-budget: still waiting for admission \(elapsed [0-9]+\.[0-9]s\)$' \
  "$TMP/watch-probe.err"
kill -0 "$probe_pid" 2>/dev/null || fail "watch check iteration did not hold a slot (probe finished while check was running)"
touch "$FAKE_WATCH_RELEASE"
wait "$probe_pid" || fail "watch probe did not run after the check released its slot"
forget_pid "$probe_pid"
wait_for "$FAKE_WATCH_IDLE"
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-watch" ORBIT_BUILD_SLOTS=1 \
  run_with_timeout "$COMMAND_TIMEOUT" "$WRAPPER" -- true \
  || fail "idle watch retained a build slot"
grep -Eq '^event=invoke cmd=watch slot= held=$' "$FAKE_MAKE_LOG" \
  || fail "watch driver should not hold a slot"
grep -Eq '^event=iteration cmd=check iter=1 slot=1 held=1$' "$FAKE_MAKE_LOG" \
  || fail "first watch check was not admitted"
grep -Eq '^event=iteration cmd=test iter=1 slot=1 held=1$' "$FAKE_MAKE_LOG" \
  || fail "first watch test was not admitted"
touch "$FAKE_WATCH_AGAIN"
wait_for "$FAKE_WATCH_SECOND"
grep -Eq '^event=iteration cmd=check iter=2 slot=1 held=1$' "$FAKE_MAKE_LOG" \
  || fail "second watch check was not admitted"
grep -Eq '^event=iteration cmd=test iter=2 slot=1 held=1$' "$FAKE_MAKE_LOG" \
  || fail "second watch test was not admitted"
if [[ -s "$FAKE_WATCH_PID" ]]; then
  read -r watch_pid watch_identity <"$FAKE_WATCH_PID"
  kill_verified_pid "$watch_pid" "$watch_identity" TERM || true
fi
kill "$WATCH_MAKE_PID" 2>/dev/null || true
wait "$WATCH_MAKE_PID" 2>/dev/null || true
forget_pid "$WATCH_MAKE_PID"

# Makefile binary consumers (install, dev, web-memory-soak) honor redirected
# Cargo output, use the admitted build's reported artifact, and do not fall back
# to stale binaries in default target directories [ORB-15053].
REDIRECTED_TARGET="$TMP/custom-target"
REDIRECTED_RELEASE="$REDIRECTED_TARGET/release"
REDIRECTED_DEBUG="$REDIRECTED_TARGET/debug"
FAKE_INSTALL_BIN_DIR="$TMP/installed-bin"
FAKE_HOME="$TMP/fake-home"
mkdir -p "$REDIRECTED_RELEASE" "$REDIRECTED_DEBUG" "$FAKE_INSTALL_BIN_DIR" "$FAKE_HOME"
# Run the consumers from a scratch copy of the Makefile so the stale default-target
# binaries live in the scratch tree and never touch the checkout's real target/.
CONSUMER_ROOT="$TMP/consumer-root"
mkdir -p "$CONSUMER_ROOT/target/release" "$CONSUMER_ROOT/target/debug"
cp "$ROOT/Makefile" "$CONSUMER_ROOT/Makefile"

# Populate default targets with stale binaries.
cat >"$CONSUMER_ROOT/target/release/orbit" <<'SH'
#!/usr/bin/env bash
printf 'stale-default-release-target\n'
SH
chmod +x "$CONSUMER_ROOT/target/release/orbit"

cat >"$CONSUMER_ROOT/target/debug/orbit" <<'SH'
#!/usr/bin/env bash
printf 'stale-default-debug-target\n'
SH
chmod +x "$CONSUMER_ROOT/target/debug/orbit"

# Populate redirected targets with fresh binaries.
cat >"$REDIRECTED_RELEASE/orbit" <<'SH'
#!/usr/bin/env bash
printf 'fresh-custom-release-target\n'
SH
chmod +x "$REDIRECTED_RELEASE/orbit"

cat >"$REDIRECTED_DEBUG/orbit" <<'SH'
#!/usr/bin/env bash
printf 'fresh-custom-debug-target\n'
SH
chmod +x "$REDIRECTED_DEBUG/orbit"

# Ensure FAKE_APP is unset so fake-make-cargo resolves the binary under CARGO_TARGET_DIR.
unset FAKE_APP
FAKE_ARTIFACT_MODE=ok
FAKE_BUILD_EXIT=0
export FAKE_ARTIFACT_MODE FAKE_BUILD_EXIT

# 1. make install with redirected CARGO_TARGET_DIR installs the fresh release binary.
: >"$FAKE_MAKE_LOG"
: >"$FAKE_BUILD_ARGS"
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-install" ORBIT_BUILD_SLOTS=1 \
  CARGO_TARGET_DIR="$REDIRECTED_TARGET" INSTALL_BIN_DIR="$FAKE_INSTALL_BIN_DIR" \
  HOME="$FAKE_HOME" run_with_timeout "$COMMAND_TIMEOUT" \
  make -s -C "$CONSUMER_ROOT" install CARGO="$TMP/fake-make-cargo" BUILD_BUDGET="$WRAPPER"
grep -Eq '^event=invoke cmd=build slot=1 held=1$' "$FAKE_MAKE_LOG" \
  || fail "make install build was not admitted"
grep -Fxq -- '-p' "$FAKE_BUILD_ARGS" && grep -Fxq -- 'orbit-cli' "$FAKE_BUILD_ARGS" \
  && grep -Fxq -- '--bin' "$FAKE_BUILD_ARGS" && grep -Fxq -- 'orbit' "$FAKE_BUILD_ARGS" \
  && grep -Fxq -- '--release' "$FAKE_BUILD_ARGS" \
  && grep -Fxq -- '--message-format=json-render-diagnostics' "$FAKE_BUILD_ARGS" \
  || fail "make install lost package, binary, release, or artifact-format arguments"
[[ -x "$FAKE_INSTALL_BIN_DIR/orbit" ]] || fail "make install did not create installed binary"
installed_out="$("$FAKE_INSTALL_BIN_DIR/orbit")"
[[ "$installed_out" == "fresh-custom-release-target" ]] \
  || fail "make install installed stale or wrong binary: got '$installed_out'"

# 1b. make install with INSTALL_PROFILE=debug installs the fresh debug binary.
rm -f "$FAKE_INSTALL_BIN_DIR/orbit"
: >"$FAKE_MAKE_LOG"
: >"$FAKE_BUILD_ARGS"
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-install-dbg" ORBIT_BUILD_SLOTS=1 \
  CARGO_TARGET_DIR="$REDIRECTED_TARGET" INSTALL_BIN_DIR="$FAKE_INSTALL_BIN_DIR" \
  HOME="$FAKE_HOME" run_with_timeout "$COMMAND_TIMEOUT" \
  make -s -C "$CONSUMER_ROOT" install INSTALL_PROFILE=debug CARGO="$TMP/fake-make-cargo" BUILD_BUDGET="$WRAPPER"
grep -Eq '^event=invoke cmd=build slot=1 held=1$' "$FAKE_MAKE_LOG" \
  || fail "make install debug build was not admitted"
[[ -x "$FAKE_INSTALL_BIN_DIR/orbit" ]] || fail "make install debug did not create installed binary"
installed_dbg_out="$("$FAKE_INSTALL_BIN_DIR/orbit")"
[[ "$installed_dbg_out" == "fresh-custom-debug-target" ]] \
  || fail "make install debug installed stale or wrong binary: got '$installed_dbg_out'"

# 2. make dev executes the redirected debug binary directly and releases build admission before running.
FAKE_DEV_ARGS="$TMP/make-dev-app-args"
FAKE_DEV_STARTED="$TMP/make-dev-app-started"
FAKE_DEV_RELEASE="$TMP/make-dev-app-release"
rm -f "$FAKE_DEV_STARTED" "$FAKE_DEV_RELEASE"
cat >"$REDIRECTED_DEBUG/orbit" <<'SH'
#!/usr/bin/env bash
printf '%s\n' "$@" >"${FAKE_DEV_ARGS}"
touch "${FAKE_DEV_STARTED}"
"$REAL_PYTHON3" -c 'import os, sys, time
deadline = time.monotonic() + 60.0
while not os.path.exists(sys.argv[1]) and time.monotonic() < deadline:
    time.sleep(0.02)
' "${FAKE_DEV_RELEASE}"
printf 'fresh-custom-dev-out\n'
SH
chmod +x "$REDIRECTED_DEBUG/orbit"

: >"$FAKE_MAKE_LOG"
: >"$FAKE_BUILD_ARGS"
export FAKE_DEV_ARGS FAKE_DEV_STARTED FAKE_DEV_RELEASE
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-dev" ORBIT_BUILD_SLOTS=1 \
  CARGO_TARGET_DIR="$REDIRECTED_TARGET" \
  make -s -C "$CONSUMER_ROOT" dev CARGO="$TMP/fake-make-cargo" BUILD_BUDGET="$WRAPPER" \
  ARGS='dev-arg1 dev-arg2' >"$TMP/make-dev.out" 2>"$TMP/make-dev.err" &
DEV_PID=$!
track_pid "$DEV_PID"
wait_for "$FAKE_DEV_STARTED"
grep -Eq '^event=invoke cmd=build slot=1 held=1$' "$FAKE_MAKE_LOG" \
  || fail "make dev build was not admitted"
grep -Fxq -- '-p' "$FAKE_BUILD_ARGS" && grep -Fxq -- 'orbit-cli' "$FAKE_BUILD_ARGS" \
  && grep -Fxq -- '--bin' "$FAKE_BUILD_ARGS" && grep -Fxq -- 'orbit' "$FAKE_BUILD_ARGS" \
  && grep -Fxq -- '--message-format=json-render-diagnostics' "$FAKE_BUILD_ARGS" \
  || fail "make dev lost package, binary, or artifact-format arguments"
printf 'dev-arg1\ndev-arg2\n' >"$TMP/expected-dev-args"
diff -q "$FAKE_DEV_ARGS" "$TMP/expected-dev-args" >/dev/null \
  || fail "make dev did not preserve application arguments"
# Build slot must be released before application runtime.
ORBIT_BUILD_BUDGET_DIR="$TMP/locks-dev" ORBIT_BUILD_SLOTS=1 \
  run_with_timeout "$COMMAND_TIMEOUT" "$WRAPPER" -- true \
  || fail "make dev application runtime retained the build slot"
touch "$FAKE_DEV_RELEASE"
wait "$DEV_PID"
forget_pid "$DEV_PID"
grep -Fxq 'fresh-custom-dev-out' "$TMP/make-dev.out" \
  || fail "make dev did not execute fresh custom binary"

# 3. make web-memory-soak consumes the emitted binary rather than assuming target/release.
FAKE_SOAK_LOG="$TMP/soak-invoked.log"
FAKE_BIN_DIR="$TMP/fake-bin"
mkdir -p "$FAKE_BIN_DIR"
cat >"$FAKE_BIN_DIR/python3" <<'SH'
#!/usr/bin/env bash
if [[ "${1:-}" == "-c" ]]; then
  exec "$REAL_PYTHON3" "$@"
fi
for arg in "$@"; do
  if [[ "$arg" == *"web-memory-soak"* ]]; then
    printf '%s\n' "$@" >"${FAKE_SOAK_LOG}"
    exit 0
  fi
done
exec "$REAL_PYTHON3" "$@"
SH
chmod +x "$FAKE_BIN_DIR/python3"

# Restore standard release binary in redirected target.
cat >"$REDIRECTED_RELEASE/orbit" <<'SH'
#!/usr/bin/env bash
printf 'fresh-custom-release-target\n'
SH
chmod +x "$REDIRECTED_RELEASE/orbit"

: >"$FAKE_MAKE_LOG"
: >"$FAKE_BUILD_ARGS"
: >"$FAKE_SOAK_LOG"
export FAKE_SOAK_LOG
PATH="$FAKE_BIN_DIR:$PATH" ORBIT_BUILD_BUDGET_DIR="$TMP/locks-soak" ORBIT_BUILD_SLOTS=1 \
  CARGO_TARGET_DIR="$REDIRECTED_TARGET" \
  make -s -C "$CONSUMER_ROOT" web-memory-soak CARGO="$TMP/fake-make-cargo" BUILD_BUDGET="$WRAPPER" \
  SOAK_FLAGS='--rounds 3'
grep -Eq '^event=invoke cmd=build slot=1 held=1$' "$FAKE_MAKE_LOG" \
  || fail "web-memory-soak build was not admitted"
grep -Fxq -- '--bin' "$FAKE_SOAK_LOG" || fail "web-memory-soak did not pass --bin argument"
grep -Fxq -- "$REDIRECTED_RELEASE/orbit" "$FAKE_SOAK_LOG" \
  || fail "web-memory-soak consumed stale or incorrect binary"
if grep -Fxq -- 'target/release/orbit' "$FAKE_SOAK_LOG"; then
  fail "web-memory-soak assumed default target/release/orbit"
fi
grep -Fxq -- '--rounds' "$FAKE_SOAK_LOG" && grep -Fxq -- '3' "$FAKE_SOAK_LOG" \
  || fail "web-memory-soak did not propagate SOAK_FLAGS"

# 4. Error reporting when cargo does not report an executable names the invoking make target.
for target_name in install dev web-memory-soak; do
  FAKE_ARTIFACT_MODE=none
  set +e
  CARGO_TARGET_DIR="$REDIRECTED_TARGET" INSTALL_BIN_DIR="$FAKE_INSTALL_BIN_DIR" \
    HOME="$FAKE_HOME" ORBIT_BUILD_BUDGET_DIR="$TMP/locks-err" ORBIT_BUILD_SLOTS=1 \
    PATH="$FAKE_BIN_DIR:$PATH" \
    make -s -C "$CONSUMER_ROOT" "$target_name" CARGO="$TMP/fake-make-cargo" BUILD_BUDGET="$WRAPPER" \
    >"$TMP/make-$target_name-err.out" 2>"$TMP/make-$target_name-err.err"
  status=$?
  set -e
  [[ "$status" != 0 ]] || fail "make $target_name unexpectedly succeeded with missing executable"
  grep -Fq "make $target_name: cargo did not report an executable" "$TMP/make-$target_name-err.err" \
    || fail "make $target_name did not report target-specific missing executable error"
done

# 5. The repository's post-sync compile example enters the shared budget and keeps the compiler status.
POST_SYNC_BIN="$TMP/post-sync-bin"
POST_SYNC_LOG="$TMP/post-sync.log"
mkdir -p "$POST_SYNC_BIN"
cat >"$POST_SYNC_BIN/cargo" <<'SH'
#!/usr/bin/env bash
printf 'held=%s args=%s\n' "${ORBIT_BUILD_BUDGET_HELD:-unset}" "$*" >>"$POST_SYNC_LOG"
exit "${POST_SYNC_CARGO_STATUS:-0}"
SH
chmod +x "$POST_SYNC_BIN/cargo"
POST_SYNC_COMMAND="$("$REAL_PYTHON3" -c '
import sys, tomllib
with open(sys.argv[1], "rb") as handle:
    commands = tomllib.load(handle)["workflow"]["post_sync_check_commands"]
if len(commands) != 1:
    sys.exit("expected exactly one post-sync check command")
print(commands[0])
' "$ROOT/config/orbit-workspace.toml")" || fail "could not read the post-sync example command"
export POST_SYNC_LOG
for expected_status in 0 101; do
  : >"$POST_SYNC_LOG"
  set +e
  (
    cd "$ROOT"
    ORBIT_BUILD_BUDGET_DIR="$TMP/locks-post-sync" ORBIT_BUILD_SLOTS=1 \
      PATH="$POST_SYNC_BIN:$PATH" POST_SYNC_CARGO_STATUS="$expected_status" \
      run_with_timeout "$COMMAND_TIMEOUT" /bin/sh -c "$POST_SYNC_COMMAND"
  ) >/dev/null 2>"$TMP/post-sync.err"
  status=$?
  set -e
  [[ "$status" == "$expected_status" ]] \
    || fail "post-sync example returned $status instead of Cargo status $expected_status"
  [[ "$(cat "$POST_SYNC_LOG")" == "held=1 args=check --workspace --all-targets" ]] \
    || fail "post-sync example did not run the workspace check inside the build budget"
done

TEST_COMPLETE=1
printf 'test-build-budget: ok\n'

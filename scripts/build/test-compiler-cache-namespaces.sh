#!/usr/bin/env bash
# Concurrent Linux mount-namespace regression for the rustc compiler-cache wrapper.
#
# A shared TCP sccache daemon (SCCACHE_CLIENT_SIDE=0) compiles through whichever
# namespace started it, so a second sandbox with different source at the same
# stable mounts fails with a missing rlib. The wrapper's default client-side
# compile plus a private /tmp UDS keeps outputs in each namespace's target
# while still sharing the disk cache. [ORB-11755]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
REQUIRE_NS="${ORBIT_COMPILER_CACHE_REQUIRE_NS:-0}"

skip() {
  printf 'test-compiler-cache-namespaces: skip: %s\n' "$*"
  if [[ "$REQUIRE_NS" == "1" ]]; then
    printf 'test-compiler-cache-namespaces: FAIL: namespace test required\n' >&2
    exit 1
  fi
  exit 0
}

fail() {
  printf 'test-compiler-cache-namespaces: FAIL: %s\n' "$*" >&2
  exit 1
}

# Whether this process runs in an Orbit agent lane. Orbit's CLI runner sets
# ORBIT_SCRATCH_DIR, an existing directory it creates before the provider
# starts, on every agent it dispatches into a worktree, and nowhere else. On
# Linux that lane is the agent's Bubblewrap sandbox, which refuses the nested
# namespaces this regression needs. The owner's candidate_validate and a claim
# host's claim_validate run the required commands from the worker's own
# allowlisted environment, outside any agent sandbox, so they never carry it.
in_orbit_agent_lane() {
  [[ -n "${ORBIT_SCRATCH_DIR:-}" && -d "$ORBIT_SCRATCH_DIR" ]]
}

# Refuse unit-test fixtures before any skip. Nested sandboxes previously
# skipped at bwrap and never noticed fake HOME/sccache on a real host.
if [[ -n "${FAKE_RUSTC_LOG-}" || -n "${FAKE_SCCACHE_LOG-}" ]]; then
  fail "unit-test fixture environment leaked into live namespace test"
fi
if [[ -n "${ORBIT_COMPILER_CACHE_BIN-}" && -f "${ORBIT_COMPILER_CACHE_BIN}" ]] \
  && grep -Fq 'FAKE_SCCACHE_LOG' "$ORBIT_COMPILER_CACHE_BIN" 2>/dev/null; then
  fail "ORBIT_COMPILER_CACHE_BIN is the unit-test fake sccache"
fi

# Resolve the program with the wrapper's own lookup, and the cache folder as a
# worker sandbox sees it. Without an enabled cache, sccache binary, and writable
# cache directory the wrapper runs plain rustc, so there is no cached compile to
# verify. Say so; do not skip or probe namespaces.
# shellcheck source=scripts/build/rustc-compiler-cache.sh
source "$ROOT/scripts/build/rustc-compiler-cache.sh"
sccache_bin="$(resolve_sccache)" || sccache_bin=""
cache_dir_writable() {
  local dir="$1" parent
  [[ -n "$dir" ]] || return 1
  while [[ "$dir" == */ && "$dir" != "/" ]]; do
    dir="${dir%/}"
  done
  while [[ "$dir" != "/" && ! -e "$dir" ]]; do
    if [[ "$dir" == */* ]]; then
      parent="${dir%/*}"
      [[ -n "$parent" ]] || parent="/"
    else
      parent="."
    fi
    [[ "$parent" != "$dir" ]] || break
    dir="$parent"
  done
  [[ -d "$dir" && -w "$dir" ]]
}
cache_dir="${SCCACHE_DIR:-}"
if [[ -z "$cache_dir" && -n "${HOME:-}" ]]; then
  cache_dir="$(worker_cache_root)/compiler"
fi
cache_disabled_reason=""
if [[ "${ORBIT_COMPILER_CACHE:-}" == "0" ]]; then
  cache_disabled_reason="ORBIT_COMPILER_CACHE=0"
elif [[ -z "$sccache_bin" ]]; then
  cache_disabled_reason="no sccache binary"
elif ! cache_dir_writable "$cache_dir"; then
  cache_disabled_reason="cache directory unset or not writable"
fi
if [[ -n "$cache_disabled_reason" ]]; then
  printf 'test-compiler-cache-namespaces: not applicable: host compiler cache is disabled (%s)\n' "$cache_disabled_reason"
  exit 0
fi

if ! command -v bwrap >/dev/null 2>&1; then
  skip "bwrap not on PATH"
fi

probe_err="$(mktemp)"
if ! bwrap --die-with-parent --unshare-all --share-net --ro-bind / / --tmpfs /tmp --dev /dev --proc /proc -- /bin/true 2>"$probe_err"; then
  err="$(tr '\n' ' ' <"$probe_err" | sed 's/[[:space:]]*$//')"
  rm -f "$probe_err"
  # Inside the agent sandbox this is the expected refusal, not lost coverage:
  # the same required command runs again outside it before delivery. An
  # explicit REQUIRE_NS=1 still demands the namespaces here and fails below.
  if in_orbit_agent_lane && [[ "$REQUIRE_NS" != "1" ]]; then
    printf "test-compiler-cache-namespaces: not applicable inside the Orbit agent sandbox, which refuses nested namespaces (%s); covered outside the sandbox by the owner's candidate_validate or the claim host's claim_validate run of the required commands\n" "$err"
    exit 0
  fi
  skip "cannot create a mount namespace ($err)"
fi
rm -f "$probe_err"

if ! command -v cargo >/dev/null 2>&1; then
  skip "cargo not on PATH"
fi

# The supervisor below starts participants with subprocess.Popen(process_group=),
# which needs Python 3.11. Refuse here, before WORKDIR and any participant or
# cache daemon. The disabled-cache and namespace-unavailable exits above never
# reach this, so they need no Python.
"$ROOT/scripts/ci/require-python.sh" || exit 1

HOLD_PID=""
HOLD_RELEASE=""
alloc_port() {
  # Hold the socket until release_port so no other process takes the port while
  # the caller reads it. Callers release it before starting any sccache daemon:
  # the daemon binds this same address, which the held socket blocks.
  # The child closes the socket when the release marker appears. Nothing in
  # this script signals HOLD_PID: bash can reap the job while a later command
  # runs, and a numeric kill after that can reach a reused PID.
  HOLD_RELEASE="$WORKDIR/port-release.$$.${RANDOM:-0}"
  # One output file per allocation: a reused file still holds the previous
  # port until this python child truncates it, so polling it would return a
  # stale or empty port.
  local out="$HOLD_RELEASE.port"
  rm -f "$out"
  python3 - "$HOLD_RELEASE" >"$out" <<'PY' &
import os
import socket
import sys
import threading
import time

release = sys.argv[1]
parent = os.getppid()


def exit_when_released():
    # One-second cap after the marker, or immediately if the shell is gone.
    # Process exit closes the socket. No external signal is required.
    while not os.path.exists(release):
        if os.getppid() != parent:
            os._exit(0)
        time.sleep(0.02)
    time.sleep(1.0)
    os._exit(0)


threading.Thread(target=exit_when_released, daemon=True).start()
sock = socket.socket()
sock.bind(("127.0.0.1", 0))
print(sock.getsockname()[1], flush=True)
while not os.path.exists(release):
    time.sleep(0.02)
sock.close()
PY
  HOLD_PID=$!
  python3 - "$out" <<'PY' || fail "timed out allocating a port"
import os, sys, time
path = sys.argv[1]
deadline = time.monotonic() + 10.0
while time.monotonic() < deadline:
    try:
        if os.path.getsize(path) > 0:
            sys.exit(0)
    except OSError:
        pass
    time.sleep(0.02)
sys.exit(1)
PY
  ALLOC_PORT="$(cat "$out")"
  # An empty port makes the wrapper fall back to a private UDS daemon, which
  # silently skips the shared-TCP scenario, so refuse anything but a number.
  [[ "$ALLOC_PORT" =~ ^[0-9]+$ ]] || fail "allocated an invalid port: '$ALLOC_PORT'"
}

# Reap the allocator this shell started. wait collects only a child of this
# shell and does not signal, so a reused PID is not a kill target. The marker
# is what makes the child exit; without it, waiting would block teardown.
reap_port_allocator() {
  [[ -n "${HOLD_PID:-}" ]] || return 0
  if [[ -n "${HOLD_RELEASE:-}" && -e "$HOLD_RELEASE" ]]; then
    wait "$HOLD_PID" 2>/dev/null || true
  fi
  HOLD_PID=""
}

release_port() {
  [[ -n "${HOLD_RELEASE:-}" ]] || return 0
  : >"$HOLD_RELEASE"
  reap_port_allocator
  HOLD_RELEASE=""
}

WAIT_TIMEOUT="${ORBIT_COMPILER_CACHE_NS_WAIT_SECONDS:-300}"
[[ "$WAIT_TIMEOUT" =~ ^[1-9][0-9]*$ ]] || fail "namespace wait seconds must be a positive integer"

WORKDIR="$(mktemp -d "${TMPDIR:-/tmp}/orbit-cache-ns.XXXXXX")"
PIDS=()
STAGE="fixture-setup"
PARTICIPANTS=()
LOGFILES=()
STATUSES=()
SERVER_LOG=""

# Failure-only I/O: at most 4096 payload bytes per stream (head and tail so
# compiler startup and final statistics survive), plus labels/byte counts.
# Print while the fixture still exists; cleanup below then removes it.
report_stream() {
  local stream="$1" file="$2" bytes limit=4096 half=2048
  if [[ ! -f "$file" ]]; then
    printf '%s unavailable\n' "$stream" >&2
    return
  fi
  bytes="$(wc -c <"$file")"
  bytes="${bytes//[[:space:]]/}"
  printf '%s bytes=%s limit=%s\n' "$stream" "$bytes" "$limit" >&2
  if [[ "$bytes" -gt "$limit" ]]; then
    head -c "$half" "$file" >&2
    printf '\n[truncated: %s bytes omitted]\n' "$((bytes - limit))" >&2
    tail -c "$half" "$file" >&2
  else
    cat "$file" >&2
  fi
  printf '\n' >&2
}

report_server_log() {
  [[ -n "$SERVER_LOG" ]] || return 0
  printf 'test-compiler-cache-namespaces: stage=%s sccache_server_log=%s\n' \
    "$STAGE" "$SERVER_LOG" >&2
  report_stream sccache-server-log "$SERVER_LOG"
}

report_participants() {
  local i
  for ((i=0; i<${#PARTICIPANTS[@]}; i++)); do
    printf 'test-compiler-cache-namespaces: stage=%s participant=%s exit_status=%s\n' \
      "$STAGE" "${PARTICIPANTS[$i]}" "${STATUSES[$i]}" >&2
    report_stream stdout "${LOGFILES[$i]}"
    report_stream stderr "${LOGFILES[$i]}.err"
  done
  report_server_log
}

# The supervisor enforces the deadline and reaps its complete tree before this
# wait can return, including when cleanup publishes its cancellation marker.
bounded_wait() {
  BOUNDED_STATUS=0
  wait "$1" || BOUNDED_STATUS=$?
}

# Reap both peers even when the first fails; never collapse their statuses.
wait_participants() {
  local i status=0
  for ((i=0; i<${#PIDS[@]}; i++)); do
    bounded_wait "${PIDS[$i]}"
    STATUSES[$i]="$BOUNDED_STATUS"
    [[ "${STATUSES[$i]}" -eq 0 ]] || status=1
  done
  PIDS=()
  return "$status"
}

cleanup() {
  local exit_status=$? i
  if [[ -n "${HOLD_RELEASE:-}" ]]; then
    : >"$HOLD_RELEASE" 2>/dev/null || true
  fi
  reap_port_allocator
  HOLD_RELEASE=""
  # Bash may already have reaped a completed job. Its saved number grants no
  # signal authority: request cancellation through the participant's private
  # marker, then use wait only to collect this shell's child status.
  for ((i=0; i<${#PIDS[@]}; i++)); do
    : >"${LOGFILES[$i]}.cancel" 2>/dev/null || true
  done
  for ((i=0; i<${#PIDS[@]}; i++)); do
    STATUSES[$i]=0
    wait "${PIDS[$i]}" >/dev/null 2>&1 || STATUSES[$i]=$?
  done
  if [[ "$exit_status" -ne 0 ]]; then
    report_participants || true
  fi
  rm -rf "$WORKDIR"
}
trap cleanup EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
trap 'exit 129' HUP

# Each transport gets its own supervisor, so its deadline starts at launch,
# even while the shell is waiting for its peer or an owner-ready file. Linux
# subreaping keeps orphaned grandchildren (including new sessions) ours to reap.
cat >"$WORKDIR/supervise.py" <<'PYSUPERVISOR'
import ctypes
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

linux = sys.platform == "linux"
if linux:
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(36, 1, 0, 0, 0) != 0:  # PR_SET_CHILD_SUBREAPER
        raise OSError(ctypes.get_errno(), "cannot supervise namespace descendants")

cancelled = 0


def cancel(signum, _frame):
    global cancelled
    cancelled = signum


for signum in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
    signal.signal(signum, cancel)


def descendants(pid):
    if not linux:
        return []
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
                if child not in seen:
                    seen.add(child)
                    children.append(child)
        except (FileNotFoundError, ProcessLookupError, PermissionError, ValueError):
            continue
    return [child for child_pid in children for child in [child_pid, *descendants(child_pid)]]


deadline = time.monotonic() + int(sys.argv[1])
cancel_path = Path(sys.argv[2])
process = subprocess.Popen(sys.argv[3:], process_group=0)
anchor = None
status = None
try:
    # An owned, unreaped anchor reserves the group even if polling reaps the
    # transport. Ignore TERM so the group has a live member until the final KILL
    # (Darwin refuses signals to a group containing only zombies). This supervisor
    # is single-threaded, so setting the inherited disposition before exec is safe.
    anchor = subprocess.Popen(
        [sys.executable, "-c", "import sys; sys.stdin.buffer.read()"],
        stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, process_group=process.pid,
        preexec_fn=lambda: signal.signal(signal.SIGTERM, signal.SIG_IGN))
    while status is None and not cancelled and time.monotonic() < deadline:
        if cancel_path.exists():
            cancelled = signal.SIGTERM
            break
        status = process.poll()
        if status is None:
            time.sleep(0.02)
    if cancelled:
        status = 128 + cancelled
    elif status is None:
        status = 124
        print("namespace participant timed out", file=sys.stderr, flush=True)
    elif status < 0:
        status = 128 - status
except (OSError, subprocess.SubprocessError) as error:
    status = 125
    print(f"namespace participant supervision failed: {error}", file=sys.stderr, flush=True)
finally:
    # A successful leader may also leave daemons behind. Terminate the whole
    # tree on every outcome, then adopt and reap orphans before returning.
    anchor_pid = anchor.pid if anchor is not None else None
    grace_end = time.monotonic() + 1
    reap_end = grace_end + 1
    terminated = set()
    group_killed = False
    while True:
        owned = descendants(os.getpid())
        sig = signal.SIGKILL if time.monotonic() >= grace_end else signal.SIGTERM
        if not group_killed:
            try:
                os.killpg(process.pid, sig)
            except ProcessLookupError:
                pass
            group_killed = sig == signal.SIGKILL
        for pid in reversed(owned):
            if pid == anchor_pid:
                continue
            if sig == signal.SIGTERM and pid in terminated:
                continue
            try:
                os.kill(pid, sig)
                terminated.add(pid)
            except ProcessLookupError:
                pass
        # Reap specific descendants only; keep the anchor (or, if its startup
        # failed, the original leader) unreaped until all group signals finish.
        for pid in reversed(owned):
            if pid in (process.pid, anchor_pid):
                continue
            try:
                os.waitpid(pid, os.WNOHANG)
            except ChildProcessError:
                pass
        if anchor is None:
            leader_exited = os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT) is not None
        else:
            leader_exited = process.poll() is not None
        remaining = [pid for pid in descendants(os.getpid()) if pid not in (process.pid, anchor_pid)]
        if leader_exited and not remaining:
            break
        if time.monotonic() >= reap_end:
            print("namespace descendants did not reap after SIGKILL", file=sys.stderr)
            status = 125
            break
        time.sleep(0.02)
    # Send the final group signal while its identity is still reserved. Never
    # signal this numeric group again, even if a wait or a cleanup assertion fails.
    if not group_killed:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    process.wait(timeout=1)
    if anchor is not None:
        anchor.wait(timeout=1)

sys.exit(status)
PYSUPERVISOR

write_probe() {
  local dest="$1" value="$2"
  mkdir -p "$dest/src" "$dest/scripts/build" "$dest/.cargo" "$dest/bin"
  cat >"$dest/Cargo.toml" <<'EOF'
[package]
name = "orbit_cache_probe"
version = "0.1.0"
edition = "2021"

# TMPDIR may be under the benchmark checkout, outside its workspace members.
[workspace]
EOF
  printf 'pub fn value() -> i32 { %s }\n' "$value" >"$dest/src/lib.rs"
  cat >"$dest/src/main.rs" <<'EOF'
fn main() {
    print!("{}", orbit_cache_probe::value() + 2);
}
EOF
  cp "$ROOT/scripts/build/rustc-compiler-cache.sh" "$dest/scripts/build/rustc-compiler-cache.sh"
  chmod +x "$dest/scripts/build/rustc-compiler-cache.sh"
  cp "$ROOT/.cargo/config.toml" "$dest/.cargo/config.toml"
  # Copy sccache into the tree so --tmpfs /tmp cannot hide a /tmp-installed binary.
  cp "$sccache_bin" "$dest/bin/sccache"
  chmod +x "$dest/bin/sccache"
  (cd "$dest" && cargo generate-lockfile >/dev/null)
}

write_probe "$WORKDIR/src-c" 1
write_probe "$WORKDIR/src-d" 4
write_probe "$WORKDIR/src-e" 1
mkdir -p "$WORKDIR/tgt-c" "$WORKDIR/tgt-d" "$WORKDIR/tgt-e" "$WORKDIR/cache" \
  "$WORKDIR/logs" "$WORKDIR/sync"

# Inside the namespace the tree is also at /tmp/orbit-workspace; prefer that
# copy so stats and cargo use the same wrapper-visible binary.
NS_SCCACHE=/tmp/orbit-workspace/bin/sccache

run_ns() {
  local tree="$1" target="$2" logfile="$3"
  shift 3
  local extra_binds=()
  extra_binds+=(--bind "$tree" "$tree")
  extra_binds+=(--bind "$target" "$target")
  extra_binds+=(--bind "$WORKDIR/cache" "$WORKDIR/cache")
  extra_binds+=(--bind "$WORKDIR/sync" "$WORKDIR/sync")
  extra_binds+=(--bind "$WORKDIR/logs" "$WORKDIR/logs")
  extra_binds+=(--dir /tmp/orbit-workspace --bind "$tree" /tmp/orbit-workspace)
  extra_binds+=(--dir /tmp/orbit-build --bind "$target" /tmp/orbit-build)
  extra_binds+=(--ro-bind "$tree/bin/sccache" "$tree/bin/sccache")
  if [[ -n "${HOME:-}" && -d "$HOME" ]]; then
    extra_binds+=(--ro-bind "$HOME" "$HOME")
  fi
  exec python3 "$WORKDIR/supervise.py" "$WAIT_TIMEOUT" "$logfile.cancel" bwrap \
    --die-with-parent \
    --new-session \
    --unshare-all \
    --share-net \
    --ro-bind / / \
    --dev /dev \
    --proc /proc \
    --tmpfs /tmp \
    "${extra_binds[@]}" \
    --chdir /tmp/orbit-workspace \
    --setenv HOME "${HOME:-$WORKDIR}" \
    --setenv PATH "$PATH" \
    --setenv CARGO_TARGET_DIR "$target" \
    --setenv CARGO_INCREMENTAL 0 \
    --setenv CARGO_BUILD_JOBS 1 \
    --setenv SCCACHE_DIR "$WORKDIR/cache" \
    --setenv ORBIT_COMPILER_CACHE_BIN "$NS_SCCACHE" \
    "$@" \
    -- \
    /bin/bash -c '
      set -euo pipefail
      cargo run --offline --locked --quiet
      printf "\n__SCCACHE_STATS__\n"
      if [[ -n "${SCCACHE_SERVER_PORT:-}" ]]; then
        SCCACHE_DIR="$SCCACHE_DIR" SCCACHE_SERVER_PORT="$SCCACHE_SERVER_PORT" \
          "$ORBIT_COMPILER_CACHE_BIN" --show-stats || true
      else
        uds="${SCCACHE_SERVER_UDS:-/tmp/orbit-sccache.sock}"
        SCCACHE_DIR="$SCCACHE_DIR" SCCACHE_SERVER_UDS="$uds" \
          "$ORBIT_COMPILER_CACHE_BIN" --show-stats || true
      fi
    ' >"$logfile" 2>"$logfile.err"
}

# A namespace that may own the shared TCP daemon: compile, signal ready, and
# hold until DONE_FILE exists, because the daemon ends with its namespace. A
# failed build exits immediately unless HOLD_ON_FAILURE=1 (for client-side
# peers where either participant may own the daemon).
run_ns_hold() {
  local tree="$1" target="$2" logfile="$3" ready="$4" done="$5"
  shift 5
  local extra_binds=()
  extra_binds+=(--bind "$tree" "$tree")
  extra_binds+=(--bind "$target" "$target")
  extra_binds+=(--bind "$WORKDIR/cache" "$WORKDIR/cache")
  extra_binds+=(--bind "$WORKDIR/sync" "$WORKDIR/sync")
  extra_binds+=(--bind "$WORKDIR/logs" "$WORKDIR/logs")
  extra_binds+=(--dir /tmp/orbit-workspace --bind "$tree" /tmp/orbit-workspace)
  extra_binds+=(--dir /tmp/orbit-build --bind "$target" /tmp/orbit-build)
  extra_binds+=(--ro-bind "$tree/bin/sccache" "$tree/bin/sccache")
  if [[ -n "${HOME:-}" && -d "$HOME" ]]; then
    extra_binds+=(--ro-bind "$HOME" "$HOME")
  fi
  exec python3 "$WORKDIR/supervise.py" "$WAIT_TIMEOUT" "$logfile.cancel" bwrap \
    --die-with-parent \
    --new-session \
    --unshare-all \
    --share-net \
    --ro-bind / / \
    --dev /dev \
    --proc /proc \
    --tmpfs /tmp \
    "${extra_binds[@]}" \
    --chdir /tmp/orbit-workspace \
    --setenv HOME "${HOME:-$WORKDIR}" \
    --setenv PATH "$PATH" \
    --setenv CARGO_TARGET_DIR "$target" \
    --setenv CARGO_INCREMENTAL 0 \
    --setenv CARGO_BUILD_JOBS 1 \
    --setenv SCCACHE_DIR "$WORKDIR/cache" \
    --setenv ORBIT_COMPILER_CACHE_BIN "$NS_SCCACHE" \
    --setenv READY_FILE "$ready" \
    --setenv DONE_FILE "$done" \
    --setenv WAIT_TIMEOUT "$WAIT_TIMEOUT" \
    --setenv HOLD_ON_FAILURE 0 \
    "$@" \
    -- \
    /bin/bash -c '
      set -euo pipefail
      build_status=0
      cargo run --offline --locked --quiet || build_status=$?
      printf "\n__SCCACHE_STATS__\n"
      SCCACHE_DIR="$SCCACHE_DIR" SCCACHE_SERVER_PORT="$SCCACHE_SERVER_PORT" \
        "$ORBIT_COMPILER_CACHE_BIN" --show-stats || true
      if [[ "$build_status" -ne 0 && "${HOLD_ON_FAILURE:-0}" != "1" ]]; then
        SCCACHE_DIR="$SCCACHE_DIR" SCCACHE_SERVER_PORT="$SCCACHE_SERVER_PORT" \
          "$ORBIT_COMPILER_CACHE_BIN" --stop-server >/dev/null 2>&1 || true
        exit "$build_status"
      fi
      : >"$READY_FILE"
      printf "namespace build ended with status %s; holding its daemon\n" "$build_status" >&2
      # Wait in-process without per-poll forks. Keeping WAIT_TIMEOUT aligned
      # with the supervisor deadline leaves the supervisor authoritative when
      # ORBIT_COMPILER_CACHE_NS_WAIT_SECONDS is raised above 300 seconds.
      python3 -c "import os, sys, time
path = sys.argv[1]
deadline = time.monotonic() + int(sys.argv[2])
while not os.path.isfile(path):
    if time.monotonic() >= deadline:
        sys.exit(124)
    time.sleep(0.05)
" "$DONE_FILE" "${WAIT_TIMEOUT:-300}"
      SCCACHE_DIR="$SCCACHE_DIR" SCCACHE_SERVER_PORT="$SCCACHE_SERVER_PORT" \
        "$ORBIT_COMPILER_CACHE_BIN" --stop-server >/dev/null 2>&1 || true
      exit "$build_status"
    ' >"$logfile" 2>"$logfile.err"
}

wait_for_file() {
  local path="$1" rc=0
  python3 - "$path" "$pid_c" <<'PY' || rc=$?
import os, sys, time
from pathlib import Path
path, pid = sys.argv[1], int(sys.argv[2])
deadline = time.monotonic() + 20.0
def running():
    try:
        os.kill(pid, 0)
    except OSError:
        return False
    status_path = Path(f"/proc/{pid}/status")
    try:
        for line in status_path.read_text().splitlines():
            if line.startswith("State:") and line.split()[1] == "Z":
                return False
    except OSError:
        pass
    return True
while not os.path.isfile(path):
    if not running():
        sys.exit(2)
    if time.monotonic() >= deadline:
        sys.exit(3)
    time.sleep(0.05)
PY
  if [[ "$rc" -eq 2 ]]; then
    fail "owner namespace exited before readiness"
  elif [[ "$rc" -ne 0 ]]; then
    fail "timed out waiting for $path"
  fi
}

probe_out() {
  local file="$1"
  awk 'BEGIN {out=""} /^__SCCACHE_STATS__$/ {exit} {out=$0} END {printf "%s", out}' "$file"
}

has_rust_hit() {
  local file="$1"
  grep -Eq 'Cache hits \(Rust\)[[:space:]]+[1-9][0-9]*' "$file" \
    || grep -Eq '^Cache hits[[:space:]]+[1-9][0-9]*$' "$file"
}

# Wrapper defaults: per-namespace daemon + client-side compile. Different
# sources must each produce the expected binary while sharing SCCACHE_DIR.
STAGE=isolated-daemon
PARTICIPANTS=(C D)
LOGFILES=("$WORKDIR/logs/ok-c" "$WORKDIR/logs/ok-d")
STATUSES=(pending pending)
run_ns "$WORKDIR/src-c" "$WORKDIR/tgt-c" "$WORKDIR/logs/ok-c" &
PIDS+=($!)
run_ns "$WORKDIR/src-d" "$WORKDIR/tgt-d" "$WORKDIR/logs/ok-d" &
PIDS+=($!)
wait_participants || fail "isolated-daemon concurrent namespaces failed"
assert_out_c="$(probe_out "$WORKDIR/logs/ok-c")"
assert_out_d="$(probe_out "$WORKDIR/logs/ok-d")"
[[ "$assert_out_c" == "3" ]] || fail "namespace C expected 3"
[[ "$assert_out_d" == "6" ]] || fail "namespace D expected 6"
[[ -x "$WORKDIR/tgt-c/debug/orbit_cache_probe" ]] || fail "namespace C missing private binary"
[[ -x "$WORKDIR/tgt-d/debug/orbit_cache_probe" ]] || fail "namespace D missing private binary"
if ! compgen -G "$WORKDIR/tgt-c/debug/deps/liborbit_cache_probe-*.rlib" >/dev/null; then
  fail "namespace C missing private rlib"
fi
if ! compgen -G "$WORKDIR/tgt-d/debug/deps/liborbit_cache_probe-*.rlib" >/dev/null; then
  fail "namespace D missing private rlib"
fi
if compgen -G "$WORKDIR/src-d/target/debug/deps/liborbit_cache_probe-*.rlib" >/dev/null; then
  fail "namespace D wrote into the sibling source tree"
fi

# Cross-worktree warm reuse: identical source, private cleaned target, shared disk cache.
STAGE=warm-identical-source
PARTICIPANTS=(E)
LOGFILES=("$WORKDIR/logs/ok-e")
STATUSES=(pending)
rm -rf "$WORKDIR/tgt-e"
mkdir -p "$WORKDIR/tgt-e"
run_ns "$WORKDIR/src-e" "$WORKDIR/tgt-e" "$WORKDIR/logs/ok-e" &
PIDS+=($!)
wait_participants || fail "warm identical-source namespace failed"
assert_out_e="$(probe_out "$WORKDIR/logs/ok-e")"
[[ "$assert_out_e" == "3" ]] || fail "warm namespace E expected 3"
if ! has_rust_hit "$WORKDIR/logs/ok-e"; then
  fail "identical second worktree did not report Rust cache hits"
fi

# Shared TCP daemon + client-side compile: rustc runs in each namespace. Either
# participant may start the daemon, so each holds until both builds have ended.
STAGE=client-side-shared-tcp
PARTICIPANTS=(C D)
LOGFILES=("$WORKDIR/logs/cs-c" "$WORKDIR/logs/cs-d")
STATUSES=(pending pending)
SERVER_LOG="$WORKDIR/logs/sccache-server-client-side-shared-tcp.log"
rm -f "$SERVER_LOG"
alloc_port; cs_port="$ALLOC_PORT"
release_port
rm -rf "$WORKDIR/tgt-c" "$WORKDIR/tgt-d"
mkdir -p "$WORKDIR/tgt-c" "$WORKDIR/tgt-d"
ended_c="$WORKDIR/sync/cs-c-ended"
ended_d="$WORKDIR/sync/cs-d-ended"
run_ns_hold "$WORKDIR/src-c" "$WORKDIR/tgt-c" "$WORKDIR/logs/cs-c" "$ended_c" "$ended_d" \
  --setenv HOLD_ON_FAILURE 1 \
  --setenv SCCACHE_CLIENT_SIDE 1 \
  --setenv SCCACHE_SERVER_PORT "$cs_port" \
  --setenv SCCACHE_ERROR_LOG "$SERVER_LOG" &
PIDS+=($!)
run_ns_hold "$WORKDIR/src-d" "$WORKDIR/tgt-d" "$WORKDIR/logs/cs-d" "$ended_d" "$ended_c" \
  --setenv HOLD_ON_FAILURE 1 \
  --setenv SCCACHE_CLIENT_SIDE 1 \
  --setenv SCCACHE_SERVER_PORT "$cs_port" \
  --setenv SCCACHE_ERROR_LOG "$SERVER_LOG" &
PIDS+=($!)
wait_participants || fail "client-side shared TCP daemon concurrent namespaces failed"
[[ "$(probe_out "$WORKDIR/logs/cs-c")" == "3" ]] || fail "client-side namespace C expected 3"
[[ "$(probe_out "$WORKDIR/logs/cs-d")" == "6" ]] || fail "client-side namespace D expected 6"

# Shared TCP daemon, server-side compile: hold C's namespace (and daemon) until D
# has finished, reproducing the missing-artifact failure.
STAGE=server-side-shared-tcp
PARTICIPANTS=(C D)
LOGFILES=("$WORKDIR/logs/bad-c" "$WORKDIR/logs/bad-d")
STATUSES=(pending pending)
SERVER_LOG="$WORKDIR/logs/sccache-server-server-side-shared-tcp.log"
rm -f "$SERVER_LOG"
alloc_port; bad_port="$ALLOC_PORT"
release_port
rm -rf "$WORKDIR/tgt-c" "$WORKDIR/tgt-d" "$WORKDIR/cache" "$WORKDIR/sync"
mkdir -p "$WORKDIR/tgt-c" "$WORKDIR/tgt-d" "$WORKDIR/cache" "$WORKDIR/sync"
ready="$WORKDIR/sync/c-ready"
donef="$WORKDIR/sync/c-done"
run_ns_hold "$WORKDIR/src-c" "$WORKDIR/tgt-c" "$WORKDIR/logs/bad-c" "$ready" "$donef" \
  --setenv SCCACHE_CLIENT_SIDE 0 \
  --setenv SCCACHE_SERVER_PORT "$bad_port" \
  --setenv SCCACHE_ERROR_LOG "$SERVER_LOG" &
PIDS+=($!)
pid_c=$!
wait_for_file "$ready"
# D's failure only means something if C compiled through the daemon on this
# port. Otherwise D simply started its own daemon, so fail on the precondition.
if ! grep -Eq 'Compile requests[[:space:]]+[1-9]' "$WORKDIR/logs/bad-c"; then
  fail "participant C did not compile through the shared daemon on port $bad_port"
fi
run_ns "$WORKDIR/src-d" "$WORKDIR/tgt-d" "$WORKDIR/logs/bad-d" \
  --setenv SCCACHE_CLIENT_SIDE 0 \
  --setenv SCCACHE_SERVER_PORT "$bad_port" \
  --setenv SCCACHE_ERROR_LOG "$SERVER_LOG" &
PIDS+=($!)
pid_d=$!
bounded_wait "$pid_d"; STATUSES[1]="$BOUNDED_STATUS"
d_status="${STATUSES[1]}"
: >"$donef"
bounded_wait "$pid_c"; STATUSES[0]="$BOUNDED_STATUS"
PIDS=()
[[ "${STATUSES[0]}" -eq 0 ]] || fail "shared TCP owner namespace failed"
[[ "$d_status" -ne 124 && "$d_status" -ne 125 ]] || fail "shared TCP peer namespace timed out or failed cleanup"
if [[ "$d_status" -eq 0 ]]; then
  fail "shared TCP daemon should not succeed for a different-source namespace"
fi
if ! grep -E -q 'does not exist|extern location' "$WORKDIR/logs/bad-d.err" \
  && ! grep -E -q 'does not exist|extern location' "$WORKDIR/logs/bad-d"; then
  fail "shared-daemon failure did not look like the missing-artifact mismatch"
fi

printf 'test-compiler-cache-namespaces: ok\n'

"""Embedded programs: the command supervisor and the held-worker fixture."""

from __future__ import annotations

import sys

from .darwin_observation import _DARWIN_PROC_TABLE

# The supervisor retains process-group ownership after the command exits. We
# sweep its group before reaping it, avoiding a PID/group reuse window (STD-03 R14).
# Descendants that call setsid leave that group. On Linux the supervisor is a
# child subreaper so those workers stay in its tree, and it records each one and
# waits for the process identity to disappear before publishing the command
# result. Hosts without subreaper support (macOS) reparent such a worker to
# PID 1 instead, so the supervisor cannot see it; run() and main() then find it
# by working directory under the root they own (settle_detached_workers_under).
_SUPERVISOR_TERM_SECONDS = 10
_SUPERVISOR_KILL_GRACE_SECONDS = 5
_SUPERVISOR_COMMAND_KILL_SECONDS = 1
# Include the command's final wait and time to publish the settled record.
_SUPERVISOR_RESULT_SECONDS = (_SUPERVISOR_COMMAND_KILL_SECONDS + _SUPERVISOR_TERM_SECONDS
                              + _SUPERVISOR_KILL_GRACE_SECONDS + 1)
_PROCESS_SUPERVISOR = r"""import errno, json, os, signal, subprocess, sys, threading, time
result_fd = int(sys.argv[1])
owner_fd = int(sys.argv[2])
# Roots whose working-directory occupants the supervisor also owns when it is
# not a subreaper: a detached worker is then reparented to PID 1 and only its
# working directory still ties it to this command.
roots = [root for root in json.loads(sys.argv[3]) if isinstance(root, str) and root]
# SIGTERM stays at the default until the command is spawned. An ignored
# signal would be inherited across exec, and the command's children would
# then survive the group sweep. Only this supervisor ignores SIGTERM.
signal.signal(signal.SIGUSR1, lambda *_: None)
stop = threading.Event()

def enable_subreaper():
    if not sys.platform.startswith("linux"):
        return False
    try:
        import ctypes
        libc = ctypes.CDLL(None, use_errno=True)
        libc.prctl.argtypes = [ctypes.c_int, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong]
        libc.prctl.restype = ctypes.c_int
        return libc.prctl(36, 1, 0, 0, 0) == 0
    except (OSError, AttributeError):
        return False

subreaper = enable_subreaper()
# Process reads that were refused or failed, rather than finding a process
# gone. Any entry makes this record's descendant facts unknown: an unreadable
# table is not an empty one, and an unreadable worker has not exited.
unobserved = []

class Unreadable(Exception):
    pass

def refused(error, what):
    if isinstance(error, (FileNotFoundError, ProcessLookupError)) or error.errno in (errno.ENOENT, errno.ESRCH):
        return None
    raise Unreadable(f"{what}: {error}")

def read_stat(pid):
    try:
        data = open(f"/proc/{pid}/stat", "rb").read()
    except OSError as error:
        return refused(error, f"process {pid} status is unreadable")
    end = data.rfind(b")")
    fields = data[end + 2:].split() if end >= 0 else []
    try:
        return {"state": fields[0].decode(), "ppid": int(fields[1]), "pgrp": int(fields[2]),
                "sid": int(fields[3]), "starttime": int(fields[19])}
    except (IndexError, ValueError, UnicodeError):
        raise Unreadable(f"process {pid} status is malformed")

def is_descendant(pid, ancestor=None):
    if ancestor is None:
        ancestor = os.getpid()
    if pid == ancestor:
        return True
    seen = set()
    current = pid
    for _ in range(1024):
        if current == ancestor:
            return True
        if current <= 1 or current in seen:
            return False
        seen.add(current)
        try:
            stat = read_stat(current)
        except Unreadable:
            return None
        if stat is None:
            return False
        try:
            parent = int(stat.get("ppid", 0))
        except (TypeError, ValueError):
            return None
        if parent == current:
            return False
        current = parent
    return None

# @DARWIN_PROC_TABLE@
def identity(pid):
    # None only when the process is gone; Unreadable when the read failed.
    if sys.platform == "darwin" and not os.path.isdir("/proc"):
        DARWIN_DENIED.clear()
        info = darwin_identity_settled(pid)
        if DARWIN_DENIED:
            raise Unreadable(DARWIN_DENIED[0])
        return info
    if os.path.isdir("/proc"):
        stat = read_stat(pid)
        if stat is None:
            return None
        try:
            cwd = os.readlink(f"/proc/{pid}/cwd")
        except OSError as error:
            if isinstance(error, (FileNotFoundError, ProcessLookupError)) or error.errno in (errno.ENOENT, errno.ESRCH):
                return None
            try:
                owner = os.stat(f"/proc/{pid}").st_uid
            except OSError as owner_error:
                return refused(owner_error, f"process {pid} owner is unreadable")
            # Another user's process cannot be a worker of this command.
            if owner == os.geteuid():
                raise Unreadable(f"process {pid} working directory is unreadable: {error}")
            cwd = None
        try:
            raw = open(f"/proc/{pid}/cmdline", "rb").read()
            cmdline = raw.replace(b"\0", b" ").decode(errors="replace").strip()[:240]
        except OSError:
            cmdline = ""
        stat.update(pid=pid, cwd=cwd, cmdline=cmdline)
        return stat
    return None

def snapshot():
    # Raises Unreadable unless every relevant visible process was read.
    # Same-user siblings provably not descending from this supervisor are
    # skipped; descendants and indeterminate ancestry still raise.
    found = {}
    if os.path.isdir("/proc"):
        try:
            entries = os.listdir("/proc")
        except OSError as error:
            raise Unreadable(f"process table is unreadable: {error}")
        for entry in entries:
            if entry.isdigit():
                pid = int(entry)
                try:
                    info = identity(pid)
                except Unreadable:
                    try:
                        descendant = is_descendant(pid)
                    except OSError:
                        descendant = None
                    if descendant is False:
                        continue
                    raise
                if info is not None:
                    found[info["pid"]] = info
        return found
    if sys.platform == "darwin":
        DARWIN_DENIED.clear()
        table = darwin_snapshot()
        if DARWIN_DENIED:
            raise Unreadable(DARWIN_DENIED[0])
        if table is not None:
            return table
    try:
        out = subprocess.check_output(["ps", "-axo", "pid=,ppid=,pgid=,sess="], text=True)
    except (OSError, subprocess.CalledProcessError) as error:
        raise Unreadable(f"process table is unreadable: {error}")
    for line in out.splitlines():
        parts = line.split()
        if len(parts) < 4:
            continue
        pid, ppid, pgrp, sid = (int(part) for part in parts[:4])
        found[pid] = {"pid": pid, "ppid": ppid, "pgrp": pgrp, "sid": sid, "starttime": 0,
                      "state": "?", "cwd": None, "cmdline": ""}
    return found

def state(pid, starttime):
    # "alive", "gone", or "unknown" when the identity could not be read.
    direct = os.path.isdir("/proc") or sys.platform == "darwin"
    try:
        info = identity(pid) if direct else snapshot().get(pid)
    except Unreadable as error:
        if str(error) not in unobserved:
            unobserved.append(str(error))
        return "unknown"
    if info is None or info.get("state") == "Z" or info.get("starttime") != starttime:
        return "gone"
    return "alive"

def alive(pid, starttime):
    return state(pid, starttime) == "alive"

def observed_snapshot():
    try:
        return snapshot()
    except Unreadable as error:
        if str(error) not in unobserved:
            unobserved.append(str(error))
        return {}

def descendants(root, procs=None):
    procs = observed_snapshot() if procs is None else procs
    children = {}
    for pid, info in procs.items():
        children.setdefault(info["ppid"], []).append(pid)
    owned = []
    stack = [root]
    seen = {root}
    while stack:
        current = stack.pop()
        for child in children.get(current, ()):
            if child not in seen and child in procs:
                seen.add(child)
                stack.append(child)
                owned.append(procs[child])
    return owned

def cwd_under(cwd):
    if not isinstance(cwd, str) or not cwd:
        return False
    if cwd.endswith(" (deleted)"):
        cwd = cwd[:-len(" (deleted)")]
    for candidate in {cwd, os.path.realpath(cwd)}:
        for base in roots:
            if candidate == base or candidate.startswith(base.rstrip(os.sep) + os.sep):
                return True
    return False

def owned(root):
    procs = observed_snapshot()
    found = descendants(root, procs)
    if subreaper or not roots:
        return found
    seen = {info["pid"] for info in found}
    for pid, info in procs.items():
        if pid > 1 and pid != os.getpid() and pid not in seen and cwd_under(info.get("cwd")):
            found.append(info)
    return found

def signal_confirmed(info, sig):
    # Signal only through a pidfd bound to the observed incarnation. A
    # starttime check followed by kill(pid) races with PID reuse: the
    # process can exit and be replaced between the two operations.
    if not alive(info["pid"], info["starttime"]):
        return False
    if not sys.platform.startswith("linux"):
        return False
    pidfd_open = getattr(os, "pidfd_open", None)
    pidfd_send = getattr(signal, "pidfd_send_signal", None)
    if pidfd_open is None or pidfd_send is None:
        return False
    try:
        pidfd = pidfd_open(info["pid"], 0)
    except OSError:
        return False
    try:
        if not alive(info["pid"], info["starttime"]):
            return False
        try:
            pidfd_send(pidfd, sig)
        except OSError:
            return False
        return True
    finally:
        try:
            os.close(pidfd)
        except OSError:
            pass

def reap(root, deadline_s=REAP_TERM_SECONDS, kill_grace_s=REAP_KILL_GRACE_SECONDS):
    records = {}
    signaled = set()
    deadline = time.monotonic() + deadline_s
    kill_deadline = deadline + kill_grace_s
    own_sid = os.getsid(0)
    own_pgrp = os.getpgrp()
    while True:
        now = time.monotonic()
        # Same-group grandchildren stay reachable after reparenting. This
        # process ignores SIGTERM, so the signal does not abandon the reap.
        try:
            os.killpg(own_pgrp, signal.SIGTERM)
        except OSError:
            pass
        live = [info for info in owned(root) if info.get("state") != "Z"]
        for info in live:
            pid = info["pid"]
            current = records.get(pid)
            if current is None or current["starttime"] != info["starttime"]:
                records[pid] = {"pid": pid, "pgid": info["pgrp"], "sid": info["sid"],
                                "ppid": info["ppid"], "cwd": info["cwd"], "cmdline": info["cmdline"],
                                "starttime": info["starttime"], "exited": False,
                                "detached": info["sid"] != own_sid or info["pgrp"] != own_pgrp}
                signaled.discard(pid)
            records[pid]["detached"] = records[pid]["detached"] or info["sid"] != own_sid or info["pgrp"] != own_pgrp
            sig = signal.SIGKILL if now >= deadline else signal.SIGTERM
            if sig == signal.SIGKILL or pid not in signaled:
                if signal_confirmed(info, sig):
                    signaled.add(pid)
        for record in records.values():
            if state(record["pid"], record["starttime"]) == "gone":
                record["exited"] = True
        while True:
            try:
                waited, _status = os.waitpid(-1, os.WNOHANG)
            except (ChildProcessError, OSError):
                break
            if waited == 0:
                break
        if records and all(record["exited"] for record in records.values()) and not [
                info for info in owned(root) if info.get("state") != "Z"]:
            break
        if not records and not live:
            break
        if now >= kill_deadline:
            break
        # Scheduling yield. Exit is the process identity disappearing, not this delay.
        try:
            time.sleep(0.05)
        except InterruptedError:
            pass
    detached = []
    open_descendants = 0
    for record in records.values():
        record["exited"] = state(record["pid"], record["starttime"]) == "gone"
        if not record["exited"]:
            open_descendants += 1
        if record["detached"]:
            detached.append({key: record[key] for key in
                             ("pid", "pgid", "sid", "ppid", "cwd", "cmdline", "starttime", "exited")})
    return detached, open_descendants

def watch_owner():
    try:
        os.read(owner_fd, 1)
    except OSError:
        pass
    stop.set()
    try:
        os.kill(os.getpid(), signal.SIGUSR1)
    except OSError:
        pass

threading.Thread(target=watch_owner, daemon=True).start()
command = None
try:
    command = subprocess.Popen(sys.argv[4:])
except OSError as error:
    print(str(error), file=sys.stderr, flush=True)
    payload = {"exit_code": 127, "detached_workers": [], "open_descendants": 0, "subreaper": subreaper,
               "observation_complete": True, "observation_errors": []}
else:
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    while command.poll() is None and not stop.is_set():
        try:
            command.wait(timeout=0.05)
        except subprocess.TimeoutExpired:
            pass
        except InterruptedError:
            pass
    if command.poll() is None:
        try:
            os.kill(command.pid, signal.SIGKILL)
        except OSError:
            pass
        try:
            command.wait(timeout=COMMAND_KILL_SECONDS)
        except subprocess.TimeoutExpired:
            pass
    detached, open_descendants = reap(os.getpid())
    payload = {"exit_code": command.returncode, "detached_workers": detached,
               "open_descendants": open_descendants, "subreaper": subreaper,
               "observation_complete": not unobserved, "observation_errors": unobserved[:20]}
try:
    os.write(result_fd, json.dumps(payload).encode() + b"\n")
    os.close(result_fd)
except OSError:
    os._exit(0)
if stop.is_set():
    os._exit(0)
while not stop.is_set():
    signal.pause()
os._exit(0)
"""
_PROCESS_SUPERVISOR = (
    f"REAP_TERM_SECONDS = {_SUPERVISOR_TERM_SECONDS}\n"
    f"REAP_KILL_GRACE_SECONDS = {_SUPERVISOR_KILL_GRACE_SECONDS}\n"
    f"COMMAND_KILL_SECONDS = {_SUPERVISOR_COMMAND_KILL_SECONDS}\n"
    + _PROCESS_SUPERVISOR.replace("# @DARWIN_PROC_TABLE@\n", _DARWIN_PROC_TABLE))
# Same source, loaded here so the outer settlement and the supervisor agree.
_DARWIN_PROC = {}
if sys.platform == "darwin":
    exec(_DARWIN_PROC_TABLE, _DARWIN_PROC)  # noqa: S102 - constant source defined above
_OUTPUT_LIMIT = 1_048_576
# Controlled worker the sweep supervisor must own. The command exits only after
# the child has called setsid, which is the shape of a detached pipeline worker.
_HELD_WORKER = r"""# qa-held-worker
import os, signal, sys, time
from pathlib import Path
root, release, ready, mode = sys.argv[1:5]
root = Path(root)
release = Path(release)
ready = Path(ready)

def child():
    os.setsid()
    os.chdir(root)
    me = os.getpid()
    if mode == "complete":
        ready.write_text(
            f"fixture=qa-held-worker\npid={me}\nroot_held={int(root.exists())}\n"
            f"cwd={os.getcwd()}\nmode=complete\n")
        os._exit(0)
    if mode == "ignore-term":
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        ready.write_text(f"fixture=qa-held-worker\npid={me}\nwaiting=1\nmode={mode}\n")
        while True:
            signal.pause()
    def finish(_signum, _frame):
        ready.write_text(
            f"fixture=qa-held-worker\npid={me}\nroot_held={int(root.exists())}\n"
            f"cwd={os.getcwd()}\nmode={mode}\n")
        if mode == "cancel-hold":
            fd = os.open(release, os.O_RDONLY)
            os.read(fd, 1)
            os.close(fd)
        os._exit(0)
    signal.signal(signal.SIGTERM, finish)
    ready.write_text(f"fixture=qa-held-worker\npid={me}\nwaiting=1\nmode={mode}\n")
    while True:
        signal.pause()

pid = os.fork()
if pid == 0:
    try:
        child()
    except Exception:
        os._exit(1)
deadline = time.monotonic() + 5
while not ready.exists():
    if time.monotonic() >= deadline:
        os._exit(2)
    time.sleep(0.01)
if mode == "cancel-parent-live":
    # Keep this launcher alive while the worker waits. Once the launcher exits,
    # the supervisor reaps the worker, and its SIGTERM handler overwrites the
    # waiting marker within about 20 ms, the fixture's poll interval, so the
    # poll could miss it.
    os.waitpid(pid, 0)
os._exit(0)
"""

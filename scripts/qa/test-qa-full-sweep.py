#!/usr/bin/env python3
"""Inventory guard and isolated trial runner for qa-full-sweep."""

from __future__ import annotations

import argparse
import base64
import errno
import hashlib
import io
import json
import os
import platform
import re
import runpy
import select
import signal
import shlex
import shutil
import socket
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.request
from contextlib import ExitStack, contextmanager
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

# A release-readiness mount holds its inputs side by side; a checkout groups them.
_NPM_CHECKER = Path(__file__).with_name("check_npm_package.py")
if not _NPM_CHECKER.is_file():
    _NPM_CHECKER = Path(__file__).parents[1] / "release/check_npm_package.py"
validate_npm_evidence = runpy.run_path(str(_NPM_CHECKER))["validate_evidence"]
# The file the process-observation probe runs, fixed before a fixture can
# point __file__ at a copied repository.
_HARNESS_PATH = Path(__file__).resolve()


# Process table for hosts with no /proc (macOS). libproc reports pid, parent,
# group, start time and working directory without a subprocess, so it works
# where `ps` is denied. The same source runs in the supervisor and in this
# module (see _DARWIN_PROC), so both read one identity.
_DARWIN_PROC_TABLE = r"""import ctypes, ctypes.util, errno, os, struct, time
_libproc = None
# A refusal of a process that is not provably unrelated is read again this
# many times, this far apart, before it counts: a process that is starting,
# exiting or being replaced can refuse one read and then be gone or readable.
DARWIN_REFUSAL_ATTEMPTS = 4
DARWIN_REFUSAL_RETRY_SECONDS = 0.025
# Reasons a read was refused rather than finding the process gone. A caller
# clears it before a read and treats any entry as an unknown observation.
DARWIN_DENIED = []

def _darwin_refused(what, pid):
    code = ctypes.get_errno()
    if code != errno.ESRCH:
        DARWIN_DENIED.append(f"{what} for process {pid} failed: {os.strerror(code) if code else 'short read'}")

def _libproc_handle():
    global _libproc
    if _libproc is None:
        try:
            lib = ctypes.CDLL(ctypes.util.find_library("proc") or "/usr/lib/libproc.dylib", use_errno=True)
            lib.proc_listpids.argtypes = [ctypes.c_uint32, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_int]
            lib.proc_listpids.restype = ctypes.c_int
            lib.proc_pidinfo.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_int]
            lib.proc_pidinfo.restype = ctypes.c_int
        except (OSError, AttributeError):
            return None
        _libproc = lib
    return _libproc

def _darwin_short_info(pid):
    # PROC_PIDT_SHORTBSDINFO stays readable for other users' and protected
    # processes whose full BSD info is refused: it proves parent and owner.
    # A dict on success, None when the process is gone, False when refused.
    lib = _libproc_handle()
    if lib is None:
        return False
    info = ctypes.create_string_buffer(64)
    ctypes.set_errno(0)
    if lib.proc_pidinfo(pid, 13, 0, info, 64) != 64:
        return None if ctypes.get_errno() == errno.ESRCH else False
    found_pid, ppid, pgrp, status = struct.unpack_from("=IIII", info, 0)
    uid, = struct.unpack_from("=I", info, 36)
    if found_pid != pid:
        return False
    return {"pid": pid, "ppid": ppid, "pgrp": pgrp, "uid": uid,
            "state": "Z" if status == 5 else "R"}

def darwin_is_descendant(pid, ancestor=None):
    # True, False only when the short-info parent chain provably ends
    # without ancestor, or None when a link in that chain is refused.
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
        info = _darwin_short_info(current)
        if info is None:
            return False
        if info is False:
            return None
        parent = info["ppid"]
        if parent == current:
            return False
        current = parent
    return None

def darwin_cmdline(pid):
    try:
        libc = ctypes.CDLL(None, use_errno=True)
        mib = (ctypes.c_int * 3)(1, 49, pid)
        size = ctypes.c_size_t(0)
        if libc.sysctl(mib, 3, None, ctypes.byref(size), None, 0) != 0 or size.value < 4:
            return ""
        buf = ctypes.create_string_buffer(size.value)
        if libc.sysctl(mib, 3, buf, ctypes.byref(size), None, 0) != 0:
            return ""
        raw = buf.raw[:size.value]
        argc = struct.unpack_from("=i", raw, 0)[0]
        rest = raw[4:]
        rest = rest[rest.find(b"\0"):].lstrip(b"\0")
        return b" ".join(rest.split(b"\0")[:max(argc, 0)]).decode(errors="replace").strip()[:240]
    except (OSError, AttributeError, struct.error):
        return ""

def darwin_identity(pid, with_cmdline=True):
    lib = _libproc_handle()
    if lib is None:
        return None
    bsd = ctypes.create_string_buffer(136)
    ctypes.set_errno(0)
    if lib.proc_pidinfo(pid, 3, 0, bsd, 136) != 136:
        _darwin_refused("process info", pid)
        return None
    status, = struct.unpack_from("=I", bsd, 4)
    ppid, = struct.unpack_from("=I", bsd, 16)
    uid, = struct.unpack_from("=I", bsd, 20)
    pgrp, = struct.unpack_from("=I", bsd, 100)
    sec, usec = struct.unpack_from("=QQ", bsd, 120)
    try:
        sid = os.getsid(pid)
    except OSError:
        sid = 0
    cwd = None
    path = ctypes.create_string_buffer(2352)
    ctypes.set_errno(0)
    if lib.proc_pidinfo(pid, 9, 0, path, 2352) == 2352:
        text = path.raw[152:152 + 1024].split(b"\0", 1)[0].decode(errors="replace")
        cwd = text or None
    elif uid == os.geteuid() and status != 5:
        # Another user's process cannot be a worker here; an unreadable
        # working directory of this user's own live process is unknown.
        _darwin_refused("working directory", pid)
    return {"pid": pid, "ppid": ppid, "pgrp": pgrp, "sid": sid, "starttime": sec * 1_000_000 + usec,
            "state": "Z" if status == 5 else "R", "cwd": cwd,
            "cmdline": darwin_cmdline(pid) if with_cmdline else ""}

def darwin_identity_settled(pid, with_cmdline=True):
    # darwin_identity, but a refusal is read again before it stands. A read
    # that then finds the process gone records nothing; a refusal that
    # persists through every attempt stays recorded, so unknown stays unknown.
    for attempt in range(DARWIN_REFUSAL_ATTEMPTS):
        denied_before = len(DARWIN_DENIED)
        info = darwin_identity(pid, with_cmdline)
        if len(DARWIN_DENIED) == denied_before or attempt + 1 == DARWIN_REFUSAL_ATTEMPTS:
            return info
        del DARWIN_DENIED[denied_before:]
        time.sleep(DARWIN_REFUSAL_RETRY_SECONDS)

def darwin_snapshot(with_cmdline=True):
    lib = _libproc_handle()
    if lib is None:
        return None
    count = lib.proc_listpids(1, 0, None, 0)
    if count <= 0:
        DARWIN_DENIED.append("process listing failed")
        return None
    pids = (ctypes.c_int * (count // 4 + 64))()
    got = lib.proc_listpids(1, 0, pids, ctypes.sizeof(pids))
    if got <= 0:
        DARWIN_DENIED.append("process listing failed")
        return None
    if got >= ctypes.sizeof(pids):
        # A full buffer may have dropped entries.
        DARWIN_DENIED.append("process listing truncated")
        return None
    found = {}
    for pid in pids[:got // 4]:
        if pid > 0:
            denied_before = len(DARWIN_DENIED)
            info = darwin_identity(pid, with_cmdline)
            if len(DARWIN_DENIED) > denied_before and info is None:
                # Full BSD info was refused. Another user's process that
                # provably does not descend from here cannot be a worker
                # of this command, so its refusal is irrelevant. A
                # descendant, an indeterminate chain, or this user's own
                # process (which may be a detached worker under an owned
                # root, findable only by its unreadable identity) keeps
                # the denial: unknown stays unknown.
                short = _darwin_short_info(pid)
                if short is None or (darwin_is_descendant(pid) is False
                                     and isinstance(short, dict)
                                     and short["uid"] != os.geteuid()):
                    # Gone between the two reads, or provably unrelated.
                    del DARWIN_DENIED[denied_before:]
                    continue
            if len(DARWIN_DENIED) > denied_before:
                # Not provably unrelated: read it again before the refusal
                # makes the whole table unknown.
                del DARWIN_DENIED[denied_before:]
                info = darwin_identity_settled(pid, with_cmdline)
            if info is not None:
                found[pid] = info
    return found
"""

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


class ProcessObservationUnavailable(OSError):
    """A process-table read failed for a reason other than the process being gone.

    What that read would have shown is unknown: never an empty table, a
    missing worker or an exited one (STD-02 §R29, STD-03 §R29)."""


def _process_gone_error(error):
    """Whether a failed process read means the process no longer exists."""
    return isinstance(error, (FileNotFoundError, ProcessLookupError)) or error.errno in (errno.ENOENT, errno.ESRCH)


def _proc_stat(pid):
    """Status fields from /proc, None when the process is gone.

    Raises ProcessObservationUnavailable when the read is refused or the
    record is unreadable."""
    try:
        data = open(f"/proc/{pid}/stat", "rb").read()
    except OSError as error:
        if _process_gone_error(error):
            return None
        raise ProcessObservationUnavailable(error.errno, f"process {pid} status is unreadable: {error}") from error
    end = data.rfind(b")")
    fields = data[end + 2:].split() if end >= 0 else []
    try:
        if len(fields) < 20:
            raise ValueError(f"{len(fields)} fields")
        return {"state": fields[0].decode(), "ppid": int(fields[1]), "pgrp": int(fields[2]),
                "sid": int(fields[3]), "starttime": int(fields[19])}
    except (ValueError, UnicodeError) as error:
        raise ProcessObservationUnavailable(f"process {pid} status is malformed: {error}") from error


def _is_descendant(pid, ancestor=None):
    """Whether pid descends from ancestor (default: this process).

    Walks the /proc parent chain with stat reads only. Returns False only
    when the chain provably ends without the ancestor; None when a link in
    the chain is unreadable for a reason other than the process being gone.
    """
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
            stat = _proc_stat(current)
        except ProcessObservationUnavailable:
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


def _proc_table_native():
    """Whether identities come from /proc or libproc, with working directories."""
    if os.path.isdir("/proc"):
        return True
    return bool(_DARWIN_PROC) and _DARWIN_PROC["_libproc_handle"]() is not None


def _proc_identity(pid):
    """Process identity from /proc or libproc. None only when the pid is gone.

    A refused or failed read raises ProcessObservationUnavailable. A working
    directory this user cannot read is unknown only for its own processes:
    another user's process could not be one of this sweep's workers."""
    if not os.path.isdir("/proc"):
        if _DARWIN_PROC and _DARWIN_PROC["_libproc_handle"]() is not None:
            denied = _DARWIN_PROC["DARWIN_DENIED"]
            denied.clear()
            info = _DARWIN_PROC["darwin_identity_settled"](pid)
            if denied:
                raise ProcessObservationUnavailable(f"process {pid} is unreadable: {denied[0]}")
            return info
        return None
    stat = _proc_stat(pid)
    if stat is None:
        return None
    try:
        cwd = os.readlink(f"/proc/{pid}/cwd")
    except OSError as error:
        if _process_gone_error(error):
            return None
        try:
            owner = os.stat(f"/proc/{pid}").st_uid
        except OSError as owner_error:
            if _process_gone_error(owner_error):
                return None
            raise ProcessObservationUnavailable(
                owner_error.errno, f"process {pid} owner is unreadable: {owner_error}") from owner_error
        if owner == os.geteuid():
            raise ProcessObservationUnavailable(
                error.errno, f"process {pid} working directory is unreadable: {error}") from error
        cwd = None
    try:
        raw = open(f"/proc/{pid}/cmdline", "rb").read()
        cmdline = raw.replace(b"\0", b" ").decode(errors="replace").strip()[:240]
    except OSError:
        cmdline = ""
    stat.update(pid=pid, cwd=cwd, cmdline=cmdline)
    return stat


def _proc_snapshot():
    """Every visible process identity.

    Raises ProcessObservationUnavailable when the table or any relevant
    entry in it could not be read: a partial table is not a complete one.
    A same-user entry that is provably not a descendant of this process is
    skipped without poisoning the table; descendants and indeterminate
    ancestry still raise so unknown stays unknown."""
    found = {}
    if os.path.isdir("/proc"):
        try:
            entries = os.listdir("/proc")
        except OSError as error:
            raise ProcessObservationUnavailable(error.errno, f"process table is unreadable: {error}") from error
        for entry in entries:
            if entry.isdigit():
                pid = int(entry)
                try:
                    info = _proc_identity(pid)
                except ProcessObservationUnavailable:
                    # A same-user sibling that is provably not a descendant
                    # (for example a Yama ptrace_scope=1 denial for an
                    # unrelated runner agent) cannot be one of this sweep's
                    # workers. Skip it without poisoning the table; a
                    # descendant or an indeterminate ancestry still aborts
                    # so unknown stays unknown.
                    try:
                        descendant = _is_descendant(pid)
                    except OSError:
                        descendant = None
                    if descendant is False:
                        continue
                    raise
                if info is not None:
                    found[info["pid"]] = info
        return found
    if _DARWIN_PROC and _DARWIN_PROC["_libproc_handle"]() is not None:
        denied = _DARWIN_PROC["DARWIN_DENIED"]
        denied.clear()
        table = _DARWIN_PROC["darwin_snapshot"]()
        if denied or table is None:
            raise ProcessObservationUnavailable(
                f"process table is unreadable: {denied[0] if denied else 'libproc listing failed'}")
        return table
    try:
        output = subprocess.check_output(["ps", "-axo", "pid=,ppid=,pgid=,sess="], text=True)
    except (OSError, subprocess.CalledProcessError) as error:
        raise ProcessObservationUnavailable(f"process table is unreadable: {error}") from error
    for line in output.splitlines():
        parts = line.split()
        if len(parts) < 4:
            continue
        try:
            pid, ppid, pgrp, sid = (int(part) for part in parts[:4])
        except ValueError:
            continue
        found[pid] = {"pid": pid, "ppid": ppid, "pgrp": pgrp, "sid": sid, "starttime": 0,
                      "state": "?", "cwd": None, "cmdline": ""}
    return found


def _proc_state(pid, starttime):
    """"alive" for the same running incarnation, "gone" once it has exited or
    been replaced, and "unknown" when its identity cannot be read."""
    try:
        if _proc_table_native():
            info = _proc_identity(pid)
        else:
            info = _proc_snapshot().get(pid)
    except ProcessObservationUnavailable:
        return "unknown"
    if info is None or info.get("state") == "Z" or info.get("starttime") != starttime:
        return "gone"
    return "alive"


def _proc_alive(pid, starttime):
    """True only while the same process identity is observed running."""
    return _proc_state(pid, starttime) == "alive"


def _cwd_under(cwd, root: Path) -> bool:
    """Whether a process cwd, including a deleted suffix, is inside root."""
    if not isinstance(cwd, str) or not cwd:
        return False
    text = cwd[:-len(" (deleted)")] if cwd.endswith(" (deleted)") else cwd
    if not text:
        return False
    root_text = os.path.abspath(root)
    candidates = [os.path.abspath(text)]
    try:
        candidates.append(os.path.realpath(text))
    except OSError:
        pass
    try:
        root_real = os.path.realpath(root_text)
    except OSError:
        root_real = root_text
    for candidate in candidates:
        for base in {root_text, root_real}:
            if candidate == base or candidate.startswith(base.rstrip(os.sep) + os.sep):
                return True
    return False


def _pidfd_supported():
    return (sys.platform.startswith("linux")
            and getattr(os, "pidfd_open", None) is not None
            and getattr(signal, "pidfd_send_signal", None) is not None)


def _signal_confirmed(info, sig):
    # Signal only through a pidfd bound to the observed incarnation. A
    # starttime check followed by kill(pid) races with PID reuse: the
    # process can exit and be replaced between the two operations. With
    # no identity-bound handle (non-Linux or no pidfd) fail closed: send
    # nothing, so the worker stays recorded as not exited.
    if not _proc_alive(info["pid"], info["starttime"]):
        return False
    if not _pidfd_supported():
        return False
    try:
        pidfd = os.pidfd_open(info["pid"], 0)
    except OSError:
        return False
    try:
        if not _proc_alive(info["pid"], info["starttime"]):
            return False
        try:
            signal.pidfd_send_signal(pidfd, sig)
        except OSError:
            return False
        return True
    finally:
        try:
            os.close(pidfd)
        except OSError:
            pass


def settle_detached_workers_under(root, deadline_s=10, kill_grace_s=5):
    """Stop processes whose cwd is still under root and wait until they exit.

    Signals only through a pidfd bound to the incarnation whose starttime
    was observed (Linux). After the SIGTERM deadline, SIGKILL is sent the
    same way and the same identity is polled for up to ``kill_grace_s``;
    return happens only when the identity is gone or the bounded grace
    expires. A refused signal, a platform with no identity-bound handle,
    or an identity that survives the grace (for example in uninterruptible
    sleep), stays recorded as not exited so cleanup cannot be reported as
    verified.

    A process-table scan or identity read that is refused or fails leaves
    ``observation_complete`` False with its reason in ``observation_errors``:
    an unreadable table is not an empty root, and a known worker that became
    unreadable has not exited. Such a worker is neither signalled nor
    recorded as exited.
    """
    root = Path(root)
    records = {}
    signaled = set()
    errors = []
    deadline = time.monotonic() + deadline_s
    kill_deadline = deadline + kill_grace_s
    me = os.getpid()

    def unobserved(error):
        if str(error) not in errors:
            errors.append(str(error))

    while True:
        now = time.monotonic()
        matched = []
        try:
            table = _proc_snapshot()
        except ProcessObservationUnavailable as error:
            unobserved(error)
            table = {}
        for info in table.values():
            pid = info["pid"]
            if pid <= 1 or pid == me or info.get("state") == "Z":
                continue
            if not _cwd_under(info.get("cwd"), root):
                continue
            matched.append(info)
            current = records.get(pid)
            if current is None or current["starttime"] != info["starttime"]:
                records[pid] = {"pid": pid, "pgid": info["pgrp"], "sid": info["sid"],
                                "ppid": info["ppid"], "cwd": info["cwd"], "cmdline": info["cmdline"],
                                "starttime": info["starttime"], "exited": False}
                signaled.discard(pid)
        for info in matched:
            record = records.get(info["pid"])
            if record is None or record["starttime"] != info["starttime"]:
                continue
            sig = signal.SIGKILL if now >= deadline else signal.SIGTERM
            if sig == signal.SIGKILL or info["pid"] not in signaled:
                if _signal_confirmed(info, sig):
                    signaled.add(info["pid"])
        for record in records.values():
            state = _proc_state(record["pid"], record["starttime"])
            if state == "gone":
                record["exited"] = True
            elif state == "unknown":
                unobserved(f"process {record['pid']} became unreadable after it was observed")
        pending = [info for info in matched if not records[info["pid"]]["exited"]]
        if records and all(record["exited"] for record in records.values()) and not pending:
            break
        if not records and not matched:
            break
        if now >= kill_deadline:
            break
        time.sleep(0.05)
    workers = []
    for record in records.values():
        state = _proc_state(record["pid"], record["starttime"])
        if state == "unknown":
            unobserved(f"process {record['pid']} became unreadable after it was observed")
        record["exited"] = state == "gone"
        workers.append({key: record[key] for key in
                        ("pid", "pgid", "sid", "ppid", "cwd", "cmdline", "starttime", "exited")})
    # cwd_visible is False on a host whose process table has no working
    # directories (the ps fallback): a worker under root could not have been
    # found, so an empty list there is not evidence of a clean root.
    # identity_signal_available is False where no pidfd can bind the
    # observed incarnation (non-Linux): such a worker is never signalled
    # by number, so it stays not exited above.
    return {"workers": workers, "cwd_visible": _proc_table_native(),
            "identity_signal_available": _pidfd_supported(),
            "observation_complete": not errors, "observation_errors": errors}


def settlement_unverified_reason(settlement):
    """Why a settlement does not prove a clean root, or None when it does."""
    if settlement.get("error"):
        return f"detached worker settlement failed: {settlement['error']}"
    if settlement.get("cwd_visible") is not True:
        return ("detached worker cleanup NOT_RUN: this host has no process "
                "working-directory source")
    if settlement.get("observation_complete") is not True:
        reasons = "; ".join(settlement.get("observation_errors") or []) or "no observation record"
        return f"detached worker observation incomplete: {reasons}"
    if any(not isinstance(worker, dict) or worker.get("exited") is not True
           for worker in settlement.get("workers") or []):
        return "detached worker still alive after fixture cleanup"
    return None


def _fixture_ownership_roots(cwd, env):
    """Private temp roots this command may settle. Never the workspace itself."""
    if not env or not env.get("TMPDIR"):
        return []
    try:
        cwd_path = Path(cwd).resolve()
        tmp_path = Path(env["TMPDIR"]).resolve()
    except OSError:
        return []
    try:
        tmp_inside_cwd = tmp_path.is_relative_to(cwd_path)
        cwd_inside_tmp = cwd_path.is_relative_to(tmp_path)
    except ValueError:
        return []
    if tmp_inside_cwd and tmp_path != cwd_path:
        return [tmp_path]
    if cwd_inside_tmp:
        return [cwd_path]
    return []


def _ownership_root_texts(cwd, env):
    """Both spellings (as given, and symlinks resolved) of each ownership root."""
    texts = set()
    for root in _fixture_ownership_roots(cwd, env):
        texts.add(os.path.abspath(root))
        texts.add(os.path.realpath(root))
    return sorted(texts)


def _merge_worker_records(existing, extra):
    merged = {}
    for record in list(existing) + list(extra):
        if not isinstance(record, dict) or not isinstance(record.get("pid"), int):
            continue
        current = merged.get(record["pid"])
        if current is None or current.get("starttime") != record.get("starttime"):
            merged[record["pid"]] = dict(record)
        elif record.get("exited") is True:
            current["exited"] = True
    return list(merged.values())


def _workers_clear(evidence):
    # An incomplete process observation leaves the counts below unproven.
    if evidence.get("observation_complete") is not True:
        return False
    if type(evidence.get("open_descendants")) is not int or evidence["open_descendants"] != 0:
        return False
    workers = evidence.get("detached_workers")
    return isinstance(workers, list) and all(
        isinstance(worker, dict) and worker.get("exited") is True for worker in workers)


# Cleanup facts for every local command this sweep ran. Scratch retention reads
# this aggregate, not the displayed rows: a command whose evidence is projected
# away (browser probe, candidate version, website preparation, builtin setup)
# still keeps the root when its cleanup is not proven.
_LOCAL_COMMAND_CLEANUP = []


def observe_local_command(evidence):
    """Keep a reference to one command's record, then return the record unchanged."""
    _LOCAL_COMMAND_CLEANUP.append(evidence)
    return evidence


def unverified_local_commands():
    """Diagnostics for each local command whose cleanup is not proven."""
    return [{"command": item.get("command", []), "exit_code": item.get("exit_code"),
             "stderr": item.get("stderr", "")}
            for item in _LOCAL_COMMAND_CLEANUP if item.get("cleanup_verified") is not True]


def run(argv, *, cwd, env, timeout=180, input_text=None):
    started = datetime.now(timezone.utc).isoformat()
    evidence = {"command": argv, "started_at": started, "exit_code": None,
                "stdout": "", "stderr": "", "outcome": "FAIL", "output_truncated": False,
                "timed_out": False, "cleanup_verified": False, "detached_workers": None,
                "open_descendants": None, "subreaper": False, "observation_complete": None}
    if os.name != "posix":
        evidence["stderr"] = "QA process-group supervision requires a POSIX host"
        return evidence
    read_fd, write_fd = os.pipe()
    os.set_blocking(read_fd, False)
    owner_read_fd, owner_write_fd = os.pipe()
    process = None
    threads = []
    tails = {"stdout": bytearray(), "stderr": bytearray()}
    truncated = {"stdout": False, "stderr": False}
    result_consumed = False

    def terminate_group():
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            return
        except OSError as error:
            evidence["stderr"] += f"\npolite process-group termination failed: {error}"
            return
        time.sleep(.25)

    def drain(stream, name):
        try:
            while chunk := stream.read(65_536):
                tails[name].extend(chunk)
                if len(tails[name]) > _OUTPUT_LIMIT:
                    del tails[name][:-_OUTPUT_LIMIT]
                    truncated[name] = True
        finally:
            stream.close()

    def send_input(stream):
        try:
            stream.write(input_text.encode())
        except BrokenPipeError:
            pass
        finally:
            try:
                stream.close()
            except BrokenPipeError:
                pass

    def consume_result(adopt_exit_code):
        nonlocal result_consumed
        if result_consumed:
            return
        result_consumed = True
        chunks = []
        remaining = _OUTPUT_LIMIT
        deadline = time.monotonic() + _SUPERVISOR_RESULT_SECONDS
        complete = False
        while remaining > 0:
            try:
                ready, _, _ = select.select([read_fd], [], [], max(0, deadline - time.monotonic()))
                if not ready:
                    break
                chunk = os.read(read_fd, min(65_536, remaining))
            except (OSError, ValueError):
                chunk = b""
            if not chunk:
                break
            chunks.append(chunk)
            remaining -= len(chunk)
            if b"\n" in chunk:
                complete = True
                break
        raw = b"".join(chunks).split(b"\n", 1)[0].strip()
        if not complete or not raw:
            evidence["stderr"] += "\nQA supervisor cleanup record unavailable or unfinished"
            if adopt_exit_code:
                evidence["stderr"] += "\nQA supervisor exited without a command result"
            return
        try:
            payload = json.loads(raw.decode())
        except (json.JSONDecodeError, UnicodeError, TypeError):
            payload = None
        if not isinstance(payload, dict):
            evidence["stderr"] += "\nQA supervisor cleanup record unreadable"
            if adopt_exit_code:
                evidence["stderr"] += "\nQA supervisor exited without a command result"
            return
        workers = payload.get("detached_workers")
        open_descendants = payload.get("open_descendants")
        if (isinstance(workers, list)
                and all(isinstance(worker, dict) and type(worker.get("exited")) is bool for worker in workers)
                and type(open_descendants) is int and open_descendants >= 0
                and type(payload.get("subreaper")) is bool
                and type(payload.get("observation_complete")) is bool):
            evidence["detached_workers"] = workers
            evidence["open_descendants"] = open_descendants
            evidence["subreaper"] = payload["subreaper"]
            evidence["observation_complete"] = payload["observation_complete"]
            if not payload["observation_complete"]:
                reasons = payload.get("observation_errors")
                reasons = "; ".join(str(item) for item in reasons) if isinstance(reasons, list) else ""
                evidence["stderr"] += ("\nQA supervisor process observation incomplete; descendant cleanup "
                                       f"is unverified: {reasons or 'no reason recorded'}")
        else:
            evidence["stderr"] += "\nQA supervisor cleanup record incomplete"
        if not adopt_exit_code:
            return
        code = payload.get("exit_code")
        if type(code) is int:
            evidence["exit_code"] = code
        elif not evidence["stderr"]:
            evidence["stderr"] = "QA supervisor exited without a command result"

    def await_supervisor_result():
        """Ask the supervisor to reap, then read its record without a status."""
        nonlocal owner_write_fd
        if result_consumed or process is None:
            return
        if owner_write_fd is not None:
            try:
                os.close(owner_write_fd)
            except OSError:
                pass
            owner_write_fd = None
        # The bounded reader includes the supervisor's TERM and KILL settlement
        # windows. An expired or partial record leaves descendant facts unknown.
        consume_result(False)

    try:
        process = subprocess.Popen(
            [sys.executable, "-c", _PROCESS_SUPERVISOR, str(write_fd), str(owner_read_fd),
             json.dumps(_ownership_root_texts(cwd, env)), *argv],
            cwd=cwd, env=env, start_new_session=True, pass_fds=(write_fd, owner_read_fd),
            stdin=subprocess.PIPE if input_text is not None else subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        os.close(write_fd)
        write_fd = None
        os.close(owner_read_fd)
        owner_read_fd = None
        for name in tails:
            thread = threading.Thread(target=drain, args=(getattr(process, name), name), daemon=True)
            thread.start()
            threads.append(thread)
        if input_text is not None:
            thread = threading.Thread(target=send_input, args=(process.stdin,), daemon=True)
            thread.start()
            threads.append(thread)
        ready, _, _ = select.select([read_fd], [], [], timeout)
        if ready:
            consume_result(True)
        else:
            evidence["stderr"] = f"timeout after {timeout}s"
            evidence["timed_out"] = True
            # Do not wait/reap before signalling: the live or zombie supervisor
            # reserves its own process-group identity throughout cleanup.
            terminate_group()
            # The supervisor reaps other-session descendants before it publishes
            # the record. A timeout must not adopt that command status.
            await_supervisor_result()
    except (OSError, ValueError) as error:
        evidence["stderr"] = str(error)
        if process is not None:
            terminate_group()
    except BaseException:
        if process is not None:
            terminate_group()
        raise
    finally:
        if write_fd is not None:
            os.close(write_fd)
        if owner_read_fd is not None:
            os.close(owner_read_fd)
        if not result_consumed:
            await_supervisor_result()
        os.close(read_fd)
        if process is not None:
            swept = False
            try:
                os.killpg(process.pid, signal.SIGKILL)
                swept = True
            except ProcessLookupError:
                swept = True
            except OSError as error:
                evidence["exit_code"] = None
                evidence["stderr"] += f"\nprocess-group cleanup failed: {error}"
                # Closing the owner pipe also asks the supervisor to sweep its
                # own group, if the host refuses the outer process's signal.
                if owner_write_fd is not None:
                    os.close(owner_write_fd)
                    owner_write_fd = None
            workers_clear = _workers_clear(evidence)
            supervisor_reaped = False
            try:
                process.wait(timeout=5)
                supervisor_reaped = True
                # Assign only after this first wait. An expired reap stays unverified
                # even when the supervisor has already exited.
                evidence["cleanup_verified"] = bool(swept and workers_clear)
                if not workers_clear:
                    if evidence["observation_complete"] is False:
                        pass
                    elif evidence["open_descendants"] is None:
                        evidence["stderr"] += "\ndescendant cleanup is unverified without a supervisor cleanup record"
                    else:
                        evidence["stderr"] += "\ndetached worker still alive after fixture cleanup"
            except subprocess.TimeoutExpired:
                evidence["exit_code"] = None
                evidence["cleanup_verified"] = False
                evidence["stderr"] += "\nsupervisor reap deadline expired; descendant cleanup is unverified"
                # Reap the known supervisor only as a final bounded fallback.
                # A refused group sweep remains an unknown cleanup outcome.
                try:
                    process.kill()
                except OSError as error:
                    evidence["stderr"] += f"\nsupervisor direct kill failed: {error}"
                try:
                    process.wait(timeout=5)
                    supervisor_reaped = True
                except subprocess.TimeoutExpired:
                    evidence["stderr"] += "\nsupervisor still could not be reaped"
            if supervisor_reaped:
                if not evidence["subreaper"] and not _proc_table_native():
                    # No subreaper to keep a detached worker in the supervisor's
                    # tree and no working-directory source to find it by: an empty
                    # worker list proves nothing, so cleanup stays unverified.
                    evidence["cleanup_verified"] = False
                    evidence["stderr"] += ("\ndetached worker cleanup NOT_RUN: this host has no child "
                                          "subreaper and no process working-directory source")
                try:
                    extra = []
                    for root in _fixture_ownership_roots(cwd, env):
                        settlement = settle_detached_workers_under(root)
                        extra.extend(settlement.get("workers") or [])
                        if settlement.get("observation_complete") is not True:
                            # An unreadable scan proves nothing about this root.
                            evidence["cleanup_verified"] = False
                            evidence["stderr"] += "\n" + settlement_unverified_reason(settlement)
                    if extra:
                        evidence["detached_workers"] = _merge_worker_records(
                            evidence.get("detached_workers") or [], extra)
                        if any(not (isinstance(worker, dict) and worker.get("exited") is True)
                               for worker in extra):
                            evidence["cleanup_verified"] = False
                            if "detached worker still alive after fixture cleanup" not in evidence["stderr"]:
                                evidence["stderr"] += "\ndetached worker still alive after fixture cleanup"
                except OSError as error:
                    evidence["cleanup_verified"] = False
                    evidence["stderr"] += f"\ndetached worker settlement failed: {error}"
        if owner_write_fd is not None:
            os.close(owner_write_fd)
        for thread in threads:
            thread.join(timeout=2)
        if any(thread.is_alive() for thread in threads):
            evidence["exit_code"] = None
            evidence["cleanup_verified"] = False
            evidence["stderr"] += "\ncommand descendant retained an output pipe after group cleanup"
        evidence["stdout"] = tails["stdout"].decode(errors="replace")
        captured_stderr = tails["stderr"].decode(errors="replace")
        evidence["stderr"] = captured_stderr + ("\n" if captured_stderr and evidence["stderr"] else "") + evidence["stderr"]
        evidence["output_truncated"] = any(truncated.values())
    # A zero exit is not a completed cleanup. The record keeps that exit code;
    # callers that certify the run share native_execution_refused.
    refused = evidence["exit_code"] != 0 or native_execution_refused(evidence)
    evidence["outcome"] = "FAIL" if refused else "PASS"
    return evidence


def source_contracts(repo: Path):
    command_source = (repo / "crates/orbit-cli/src/command/mod.rs").read_text()
    body = command_source.split("pub enum Commands {", 1)[1].split("}\n\n#[cfg(test)]", 1)[0]
    cli = set()
    pending_name = None
    for line in body.splitlines():
        named = re.search(r'name = "([^"]+)"', line)
        if named:
            pending_name = named.group(1)
            continue
        variant = re.match(r"\s*([A-Z][A-Za-z0-9]*)\s*\(", line)
        if variant:
            name = pending_name or re.sub(r"(?<!^)(?=[A-Z])", "-", variant.group(1)).lower()
            cli.add(name)
            pending_name = None

    jobs = {path.stem for path in (repo / "crates/orbit-core/assets/jobs").glob("*.yaml")}
    activities = {
        path.stem for path in (repo / "crates/orbit-core/assets/activities").glob("*.yaml")
    }
    mcp_snapshot = json.loads((repo / "crates/orbit-cli/tests/snapshots/mcp_tools_list.json").read_text())
    mcp = {entry["name"] for entry in mcp_snapshot}
    api_source = (repo / "crates/orbit-web/src/api/route.rs").read_text()
    api = set(re.findall(r'\.route\(\s*"([^"]+)"', api_source))
    web_source = (repo / "crates/orbit-web/src/serve.rs").read_text()
    web_source += (repo / "crates/orbit-web/src/assets.rs").read_text()
    dashboard = set(re.findall(r'\.route\(\s*"([^"]+)"', web_source))
    # Embedded dashboard files are routed from the `DASHBOARD_FILES` table; a
    # body is an embedded file or a joined constant such as `DASHBOARD_CSS`.
    dashboard |= set(re.findall(
        r'\(\s*"(/[^"]*)",\s*\w+,\s*(?:include_bytes!|[A-Z][A-Z0-9_]*\.as_bytes\(\))', web_source))
    return {"cli": cli, "job": jobs, "activity": activities,
            "mcp": mcp, "api": api, "dashboard": dashboard}


def validate_inventory(repo: Path, inventory: dict):
    actual = source_contracts(repo)
    expected_cli = set(inventory["surface_contracts"]["cli_top_level"])
    expected_jobs = set(inventory["surface_contracts"]["job_assets"])
    errors = []
    ids = [item["id"] for item in inventory["scenarios"]]
    if len(ids) != len(set(ids)):
        errors.append("scenario IDs must be unique")
    if not any(item.get("required") for item in inventory["scenarios"]):
        errors.append("inventory has no required scenarios")
    if actual["cli"] != expected_cli:
        errors.append(f"CLI drift added={sorted(actual['cli']-expected_cli)} removed={sorted(expected_cli-actual['cli'])}")
    if actual["job"] != expected_jobs:
        errors.append(f"job drift added={sorted(actual['job']-expected_jobs)} removed={sorted(expected_jobs-actual['job'])}")
    for kind, expected_hash in inventory["surface_contracts"]["sha256"].items():
        observed_hash = hashlib.sha256(("\n".join(sorted(actual[kind])) + "\n").encode()).hexdigest()
        if observed_hash != expected_hash:
            errors.append(f"{kind} surface drift: update its reviewed mapping and digest")

    scenario_ids = {item["id"] for item in inventory["scenarios"]}
    claims = {}
    for family in inventory["feature_families"]:
        missing = set(family["scenarios"]) - scenario_ids
        if missing:
            errors.append(f"family {family['id']} names missing scenarios {sorted(missing)}")
    gaps = inventory.get("required_capability_gaps", {})
    for scenario in inventory["scenarios"]:
        if not scenario.get("assertions"):
            errors.append(f"scenario {scenario['id']} has no concrete assertions")
        if scenario.get("kind") == "coverage-gap":
            reason = scenario.get("coverage_gap")
            if not isinstance(reason, str) or not reason.strip():
                errors.append(f"scenario {scenario['id']} has an unexplained coverage gap")
            if "command" in scenario or "required_tests" in scenario:
                errors.append(f"scenario {scenario['id']} claims executable coverage for a gap")
        elif "coverage_gap" in scenario:
            errors.append(f"scenario {scenario['id']} must declare kind coverage-gap")
        if is_cargo_test(scenario.get("command", [])) and "required_tests" not in scenario:
            errors.append(f"scenario {scenario['id']} has no required behavioral cases")
        if "required_tests" in scenario:
            tests = scenario["required_tests"]
            if (not isinstance(tests, list) or not tests
                    or any(not isinstance(name, str) or not name.strip() for name in tests)
                    or len(tests) != len(set(tests))):
                errors.append(f"scenario {scenario['id']} has invalid required behavioral cases")
        if "required_rows" in scenario:
            rows = scenario["required_rows"]
            if (not isinstance(rows, list) or not rows
                    or any(not isinstance(row, str) or not row.strip() for row in rows)
                    or len(rows) != len(set(rows))):
                errors.append(f"scenario {scenario['id']} has invalid required behavioral rows")
        if is_node_test(scenario.get("command", [])) and "required_cases" not in scenario:
            errors.append(f"scenario {scenario['id']} has no required browser cases")
        if "required_cases" in scenario:
            cases = scenario["required_cases"]
            if (not isinstance(cases, list) or not cases
                    or any(not isinstance(name, str) or not name.strip() for name in cases)
                    or len(cases) != len(set(cases))):
                errors.append(f"scenario {scenario['id']} has invalid required browser cases")
        for case, reason in scenario.get("coverage_gaps", {}).items():
            if not case or not isinstance(reason, str) or not reason.strip():
                errors.append(f"scenario {scenario['id']} has an unexplained boundary coverage gap")
        errors.extend(validate_retired_cases(scenario))
        for surface in scenario.get("surfaces", []):
            claims.setdefault(surface, []).append(scenario["id"])
    for surface, reason in gaps.items():
        if not isinstance(reason, str) or not reason.strip():
            errors.append(f"capability gap {surface} has no explanation")
    for kind, entries in actual.items():
        for entry in entries:
            surface = f"{kind}:{entry}"
            if surface not in claims and surface not in gaps:
                errors.append(f"unmapped surface {surface}")
            if surface in claims and surface in gaps:
                errors.append(f"surface {surface} is both claimed and a capability gap")
    known = {f"{kind}:{entry}" for kind, entries in actual.items() for entry in entries}
    for surface in set(claims) | set(gaps):
        if surface not in known:
            errors.append(f"coverage names absent surface {surface}")
    required_behaviors = {"normal", "failure"}
    for scenario in inventory["scenarios"]:
        if not required_behaviors.issubset(set(scenario["behavior"])):
            errors.append(f"scenario {scenario['id']} lacks normal/failure coverage")
    return errors, {kind: sorted(entries) for kind, entries in actual.items()}


def is_cargo_test(command):
    return len(command) >= 2 and Path(command[0]).name == "cargo" and command[1] == "test"


_RETIRED_CASE_KEYS = {
    "retired", "guarantee", "disposition", "reason",
    "required_tests", "required_rows", "command", "command_tests", "command_rows",
}
_RETIRED_DISPOSITIONS = {"verified-equivalent", "standards-excluded"}


def _nonempty_unique_strings(value):
    return (isinstance(value, list) and bool(value)
            and all(isinstance(item, str) and item.strip() for item in value)
            and len(value) == len(set(value)))


def validate_retired_cases(scenario):
    """A disposition replaces a gap only when the sweep can execute its proof.

    Unresolved ``coverage_gaps`` stay fail-closed elsewhere. A retired identity
    cannot also be a gap, and a command must not select the retired test itself.
    ``standards-excluded`` is an AGENTS.md prohibition, not a missing proof:
    it still names the surviving executable cases.
    """
    errors = []
    identifier = scenario.get("id", "<unknown>")
    cases = scenario.get("retired_cases", [])
    if not cases:
        return errors
    if scenario.get("kind") == "coverage-gap":
        errors.append(f"scenario {identifier} cannot both be a coverage gap and record retired cases")
    if not isinstance(cases, list):
        return errors + [f"scenario {identifier} retired_cases must be a list"]
    gaps = scenario.get("coverage_gaps", {})
    if not isinstance(gaps, dict):
        gaps = {}
    scenario_tests = set(scenario.get("required_tests", []))
    scenario_rows = set(scenario.get("required_rows", []))
    seen = set()
    for case in cases:
        if not isinstance(case, dict):
            errors.append(f"scenario {identifier} has a malformed retired case")
            continue
        unknown = sorted(set(case) - _RETIRED_CASE_KEYS)
        if unknown:
            errors.append(f"scenario {identifier} retired case has unknown keys {unknown}")
        retired = case.get("retired")
        if not isinstance(retired, str) or not retired.strip() or retired in seen:
            errors.append(f"scenario {identifier} has an invalid or duplicate retired case identity")
            continue
        seen.add(retired)
        if retired in gaps:
            errors.append(
                f"scenario {identifier} retired case {retired} is also an unresolved coverage gap")
        guarantee = case.get("guarantee")
        if not isinstance(guarantee, str) or not guarantee.strip():
            errors.append(f"scenario {identifier} retired case {retired} has no observable guarantee")
        disposition = case.get("disposition")
        if disposition not in _RETIRED_DISPOSITIONS:
            errors.append(f"scenario {identifier} retired case {retired} has an invalid disposition")
        reason = case.get("reason")
        if not isinstance(reason, str) or not reason.strip():
            errors.append(f"scenario {identifier} retired case {retired} has no disposition reason")
        elif disposition == "standards-excluded" and "AGENTS.md" not in reason:
            errors.append(
                f"scenario {identifier} retired case {retired} standards exclusion must cite AGENTS.md")
        for key in ("required_tests", "required_rows", "command_tests", "command_rows"):
            if key in case and not _nonempty_unique_strings(case[key]):
                errors.append(f"scenario {identifier} retired case {retired} has invalid {key}")
        for key, universe in (("required_tests", scenario_tests), ("required_rows", scenario_rows)):
            named = case.get(key, [])
            if isinstance(named, list) and any(name not in universe for name in named if isinstance(name, str)):
                errors.append(
                    f"scenario {identifier} retired case {retired} {key} are not selected by the scenario")
        command = case.get("command")
        if ("command_tests" in case or "command_rows" in case) and command is None:
            errors.append(
                f"scenario {identifier} retired case {retired} command_tests or command_rows require an executable command")
        if command is not None:
            if (not isinstance(command, list) or not is_cargo_test(command)
                    or ("--test" not in command and "--lib" not in command)):
                errors.append(
                    f"scenario {identifier} retired case {retired} command must be cargo test with --test or --lib")
            elif any(isinstance(part, str) and retired in part for part in command):
                errors.append(
                    f"scenario {identifier} retired case {retired} command reselects the retired identity")
            if "command_tests" not in case and "command_rows" not in case:
                errors.append(
                    f"scenario {identifier} retired case {retired} command names no executable selection")
        for key in ("required_tests", "command_tests"):
            named = case.get(key, [])
            if isinstance(named, list) and retired in named:
                errors.append(
                    f"scenario {identifier} retired case {retired} reselects the retired identity as {key}")
        selections = []
        for key in ("required_tests", "required_rows", "command_tests", "command_rows"):
            named = case.get(key, [])
            if isinstance(named, list):
                selections.extend(name for name in named if isinstance(name, str) and name.strip())
        if not selections:
            errors.append(
                f"scenario {identifier} retired case {retired} names no surviving executable selection")
    return errors


def validate_cargo_target(command, packages):
    """Check the inventory's explicit package/target against Cargo metadata."""
    try:
        package = command[command.index("-p") + 1]
        targets = packages[package]
        if "--test" in command:
            target = command[command.index("--test") + 1]
            if not any(item["name"] == target and "test" in item["kind"] for item in targets):
                raise ValueError(f"no test target {target!r} in {package}")
        elif "--lib" in command:
            if not any("lib" in item["kind"] and item.get("test", True) for item in targets):
                raise ValueError(f"no testable library in {package}")
        else:
            raise ValueError("Cargo scenario must select an explicit --test target or --lib")
    except (IndexError, KeyError) as error:
        raise ValueError("Cargo scenario must select an existing package with -p") from error


@contextmanager
def discovery_scratch(prefix):
    """Keep a discovery cwd if any child could still be using it."""
    tmp = tempfile.mkdtemp(prefix=prefix)
    start = len(_LOCAL_COMMAND_CLEANUP)
    try:
        yield tmp
    finally:
        if any(item.get("cleanup_verified") is not True for item in _LOCAL_COMMAND_CLEANUP[start:]):
            print(f"discovery scratch retained: {tmp}", file=sys.stderr)
        else:
            shutil.rmtree(tmp)


def unverified_only_by_observation(evidence):
    """Whether unreadable process state is all that keeps cleanup unverified."""
    workers = evidence.get("detached_workers")
    return (evidence.get("observation_complete") is False and evidence.get("open_descendants") == 0
            and isinstance(workers, list) and all(worker.get("exited") is True for worker in workers))


def require_discovery_evidence(evidence, description, *, observation_refused=False):
    verified = (evidence.get("cleanup_verified") is True
                or (observation_refused and unverified_only_by_observation(evidence)))
    if (evidence.get("exit_code") != 0 or not verified
            or evidence.get("output_truncated") or not evidence.get("stdout", "").strip()):
        raise ValueError(f"{description} failed or cleanup/output was unverified: {evidence.get('stderr', '')}")


def cargo_inventory_errors(repo, inventory, *, list_cases=False, offline=False, observation_refused=False):
    """Check each Cargo selection against metadata and, on request, its listing.

    `observation_refused` lets the read-only metadata query be judged on its
    output. Its cleanup stays unverified and its scratch is kept; listings,
    which run build tools, get no such allowance."""
    scenarios = [item for item in inventory["scenarios"] if is_cargo_test(item.get("command", []))]
    errors = []
    with discovery_scratch(prefix="orbit-qa-cargo-inventory-") as tmp:
        env = isolated_environment(Path(tmp))
        metadata = observe_local_command(run(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked",
             *(["--offline"] if offline else [])],
            cwd=repo, env=env))
        try:
            require_discovery_evidence(metadata, "Cargo inventory metadata",
                                       observation_refused=observation_refused)
            packages = {item["name"]: item["targets"]
                        for item in parse_json(metadata, "Cargo inventory metadata")["packages"]}
        except (ValueError, KeyError) as error:
            return [str(error)]
        for scenario in scenarios:
            try:
                commands = [(scenario["command"], scenario.get("required_tests", []), None)]
                for case in scenario.get("retired_cases") or []:
                    if isinstance(case, dict) and case.get("command") is not None:
                        commands.append((case["command"], case.get("command_tests", []), case.get("retired")))
                for command, required_tests, retired in commands:
                    validate_cargo_target(command, packages)
                if list_cases and scenario.get("capability") == "linux" and platform.system() != "Linux":
                    print(json.dumps({"scenario": scenario["id"], "selection_status": "NOT_RUN",
                                      "missing_capability": "Linux-compiled behavioral cases",
                                      "behavioral_coverage": False}))
                    continue
                if not list_cases:
                    continue
                for command, required_tests, retired in commands:
                    listed = list(command)
                    if "--" not in listed:
                        listed.append("--")
                    listed.append("--list")
                    evidence = observe_local_command(run(listed, cwd=repo, env=env, timeout=1800))
                    selected = validate_cargo_case_listing(evidence, required_tests)
                    body = {"scenario": scenario["id"], "command": listed,
                            "selected_tests": selected, "behavioral_coverage": False}
                    if retired:
                        body["retired_case"] = retired
                    print(json.dumps(body))
            except ValueError as error:
                errors.append(f"{scenario['id']}: {error}")
    return errors


def validate_cargo_case_listing(evidence, required_tests):
    """Listing verifies selection only; passing execution is still required."""
    require_discovery_evidence(evidence, "Cargo case discovery")
    selected = set(re.findall(r"^(\S+): test$", evidence.get("stdout", ""), re.MULTILINE))
    if not selected:
        raise ValueError("Cargo selection lists zero behavioral cases")
    missing = set(required_tests) - selected
    if missing:
        raise ValueError(f"Cargo selection omits required behavioral cases: {sorted(missing)}")
    return sorted(selected)


def cli_help_children(help_text):
    help_body = help_text.split("\nOptions:", 1)[0]
    usage = re.search(r"^Usage: [^\n]*(?:\n[ \t]+[^\n]*)*", help_body, re.MULTILINE)
    if not usage or not re.search(r"(?:<COMMAND>|\[COMMAND\])", usage.group(0)):
        return []
    children = []
    for line in help_body.splitlines():
        match = re.fullmatch(r"  ([a-z][a-z0-9-]*)(?:\s{2,}.*)?", line)
        if match and match.group(1) != "help":
            children.append(match.group(1))
    return children


def cli_command_paths(orbit_bin, top_level, cwd, env):
    """Probe executable help grammar; this is discovery, never behavioral coverage."""
    pending = [(name,) for name in sorted(top_level) if name != "plugin-group"]
    paths = []
    while pending:
        path = pending.pop(0)
        evidence = observe_local_command(run([orbit_bin, *path, "--help"], cwd=cwd, env=env, timeout=30))
        require_discovery_evidence(evidence, f"help discovery for {' '.join(path)}")
        paths.append(" ".join(path))
        # Task and run use grouped templates (Tasks:, Health:, Workflows:),
        # while clap's standard template uses Commands:. Stop before options
        # and examples, and only recurse when Usage declares a command slot.
        pending.extend((*path, child) for child in cli_help_children(evidence["stdout"]))
        if len(paths) + len(pending) > 1000:
            raise ValueError("CLI command discovery exceeded 1000 paths")
    return sorted(paths)


def untracked_entry_identity(entry: Path):
    """Return `(git_mode, digest)` for one untracked entry, as Git would record it.

    The entry is never followed: a symlink is its own deliverable whose
    identity is the link text (dangling or not), a regular file is its bytes
    plus Git's single executable bit, and any other kind (such as a nested
    repository directory) is bound by kind so it cannot vanish from the ID.
    """
    status = os.lstat(entry)
    if stat.S_ISLNK(status.st_mode):
        return "120000", hashlib.sha256(os.readlink(os.fsencode(entry))).hexdigest()
    if stat.S_ISREG(status.st_mode):
        mode = "100755" if status.st_mode & stat.S_IXUSR else "100644"
        return mode, hashlib.sha256(entry.read_bytes()).hexdigest()
    return f"other-{stat.S_IFMT(status.st_mode):o}", ""


def porcelain_z_entries(output: bytes):
    """Parse `git status --porcelain=v1 -z` into (code, path, origin) tuples.

    With -z, git never C-quotes a path, so spaces and non-ASCII bytes come
    through unchanged. A rename or copy record is followed by its origin path
    as its own NUL-terminated field; that field is consumed here and never
    read as a record of its own.
    """
    fields = output.split(b"\0")
    entries = []
    index = 0
    while index < len(fields):
        field = fields[index]
        index += 1
        if not field:
            continue
        code = os.fsdecode(field[:2])
        path = os.fsdecode(field[3:])
        origin = None
        if "R" in code or "C" in code:
            origin = os.fsdecode(fields[index])
            index += 1
        entries.append((code, path, origin))
    return entries


def candidate_source(repo: Path, excluded_paths=()):
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
    diff = subprocess.check_output(["git", "diff", "--binary", "HEAD"], cwd=repo)
    status_output = subprocess.check_output(["git", "status", "--porcelain=v1", "-z"], cwd=repo)
    excluded = tuple(str(path) for path in excluded_paths)

    def is_excluded(path):
        return any(path == excluded_path or path.startswith(f"{excluded_path}/")
                   for excluded_path in excluded)

    entries = [(code, path, origin) for code, path, origin in porcelain_z_entries(status_output)
               if not is_excluded(path)]
    status_lines = [f"{code} {origin} -> {path}" if origin else f"{code} {path}"
                    for code, path, origin in entries]
    changed_paths = [path for _, path, _ in entries]
    untracked_output = subprocess.check_output(
        ["git", "ls-files", "--others", "--exclude-standard", "-z"], cwd=repo)
    untracked = []
    for raw_path in untracked_output.split(b"\0"):
        if not raw_path:
            continue
        path = os.fsdecode(raw_path)
        if is_excluded(path):
            continue
        try:
            untracked.append((path, *untracked_entry_identity(repo / path)))
        except FileNotFoundError:
            continue  # removed since listing: no longer part of the candidate
    changed_paths = list(dict.fromkeys([path for code, path, _ in entries if code != "??"]
                                       + [path for path, *_ in untracked]))
    material = json.dumps({"head": head, "diff": hashlib.sha256(diff).hexdigest(),
                           "untracked": untracked}, sort_keys=True).encode()
    return {"head": head, "diff_sha256": hashlib.sha256(diff).hexdigest(),
            "untracked": untracked, "candidate_id": hashlib.sha256(material).hexdigest(),
            "status": status_lines, "changed_paths": changed_paths}


def changed_file_hashes(repo, candidate):
    return {
        path: untracked_entry_identity(repo / path)[1]
        for path in candidate["changed_paths"]
        if (repo / path).is_symlink() or (repo / path).is_file()
    }


def execute_retired_case_commands(scenario, *, repo, env, candidate_id, excluded_paths):
    """Run each disposition command as its own result row.

    The row keeps the scenario id and carries no scenario assertions, so a
    pass cannot shrink or replace the primary assertion set. A failure,
    truncation, missing name, or skip/deferral notice stays on this row and
    fails the required scenario. Sandbox deferrals are not rewritten to PASS.
    """
    rows = []
    for case in scenario.get("retired_cases") or []:
        command = case.get("command") if isinstance(case, dict) else None
        if not command:
            continue
        evidence = observe_local_command(run(list(command), cwd=repo, env=env, timeout=1800))
        unchanged = candidate_source(repo, excluded_paths)["candidate_id"] == candidate_id
        failure = None if unchanged else "source candidate changed while the scenario ran"
        try:
            validate_cargo_test_evidence(command, evidence, case.get("command_tests", []),
                                         case.get("command_rows", []))
        except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
            failure = str(error) if failure is None else failure + "; " + str(error)
        extra = finalize_result(evidence, [], candidate_id, failure)
        extra["scenario"] = scenario["id"]
        extra["retired_case"] = case.get("retired")
        if scenario.get("capability") == "macos" and extra["outcome"] == "PASS":
            extra.update(outcome="NOT_RUN", assertions=[], evidence_type="inventory-listing",
                         inventory_assertions=["macos-required-workflow-is-current"],
                         missing_capabilities=["actual matching-candidate macOS execution evidence"])
        rows.append(extra)
    return rows


def finalize_result(evidence, assertions, candidate_id, failure=None, accept_nonzero=False):
    """Classify one command without letting a capability notice hide a failure.

    An exit-zero command whose evidence is otherwise valid is NOT_RUN when it
    only lacks a capability. A nonzero exit (unless the caller accepts that
    exit), an unknown exit status, unverified cleanup, a validation failure, or
    truncated output is FAIL. Notices and the original diagnostics stay on the
    row in either case.
    """
    evidence["assertions"] = assertions
    evidence["candidate_id"] = candidate_id
    notices = execution_notices(evidence)
    if evidence.get("output_truncated"):
        failure = (failure + "; " if failure else "") + "command output was truncated; execution evidence is incomplete"
    failed = (type(evidence["exit_code"]) is not int
              or (evidence["exit_code"] != 0 and not accept_nonzero)
              or evidence.get("cleanup_verified") is not True or bool(failure))
    if notices:
        evidence["missing_capabilities"] = notices
    if notices and not failed:
        evidence["outcome"] = "NOT_RUN"
        evidence["assertions"] = []
        return evidence
    if failed:
        evidence["outcome"] = "FAIL"
        evidence["assertions"] = []
        if failure:
            evidence["stderr"] = (evidence.get("stderr") or "") + "\nassertion: " + failure
    else:
        evidence["outcome"] = "PASS"
    return evidence


def execution_notices(evidence):
    """A harness success cannot override an explicitly unavailable behavior."""
    output = evidence.get("stdout", "") + "\n" + evidence.get("stderr", "")
    notices = re.findall(r"^(?:SKIP:|DEFERRED:|skipping\b)[^\n]*",
                         output, re.MULTILINE | re.IGNORECASE)
    # A projected install record keeps its notices from the raw output it no longer carries.
    notices.extend(evidence.get("capability_notices") or [])
    if isinstance(evidence.get("preparation"), dict):
        notices.extend(execution_notices(evidence["preparation"]))
    return sorted(set(notices))


def verify_retained_evidence(results):
    """Reopen every referenced byte after all producers have finished."""
    for result in results:
        retained = result.get("retained_evidence")
        if not retained:
            continue
        try:
            directory = Path(retained["directory"]).resolve()
            files = retained["files"]
            if not files:
                raise ValueError("retained evidence manifest is empty")
            for item in files:
                path = (directory / item["path"]).resolve()
                if not path.is_relative_to(directory) or not path.is_file():
                    raise ValueError(f"retained evidence is missing or escapes its directory: {path}")
                if hashlib.sha256(path.read_bytes()).hexdigest() != item["sha256"]:
                    raise ValueError(f"retained evidence hash mismatch: {path}")
        except (OSError, ValueError, KeyError, TypeError) as error:
            result["outcome"] = "FAIL"
            result["assertions"] = []
            result["retained_evidence_error"] = str(error)


def parse_json(evidence, description):
    if evidence["exit_code"] != 0:
        raise ValueError(f"{description} exited {evidence['exit_code']}")
    if not evidence.get("stdout", "").strip():
        raise ValueError(f"{description} returned empty output")
    try:
        return json.loads(evidence["stdout"])
    except json.JSONDecodeError as error:
        raise ValueError(f"{description} returned invalid JSON: {error}") from error


def validate_npm_result(repo, command, evidence):
    if command != ["./scripts/release/smoke-npm-install.sh", "--local-package-check"]:
        raise ValueError("npm assertions require the local candidate package command")
    body = parse_json(evidence, "local npm package check")
    validate_npm_evidence(repo, body)
    evidence["npm_package_evidence"] = body
    archive = repo / body["archive"]["path"]
    evidence["retained_evidence"] = {
        "directory": str(archive.parent),
        "files": [{"path": archive.name, "sha256": body["archive"]["sha256"]}]}
    return body["assertions"]


def validate_plugin_result(repo, command, evidence):
    if command != ["./scripts/plugins/smoke-plugin-install.sh"]:
        raise ValueError("plugin assertions require the plugin-install smoke command")
    if evidence.get("exit_code") != 0:
        raise ValueError(f"plugin-install smoke exited {evidence.get('exit_code')}")
    stdout = evidence.get("stdout", "")
    required = (
        "plugin-installs-from-candidate-assets",
        "plugin-invalid-install-is-refused",
    )
    # The smoke prints each assertion label only after exercising it: the
    # valid-install label after the scratch installs are checked, and the
    # refusal label only after both validators reject an invalid candidate.
    markers = {
        "plugin-installs-from-candidate-assets":
            "Claude Code and Codex scratch installs expose Orbit MCP and skill assets",
        "plugin-invalid-install-is-refused":
            "plugin-invalid-install-is-refused: invalid plugin candidate refused",
    }
    missing = [label for label in required if markers[label] not in stdout]
    if missing:
        raise ValueError(f"plugin-install smoke did not exercise: {', '.join(missing)}")
    return list(required)


def cargo_outer_suites(command, evidence):
    """Attribute libtest reports to outer suites, never to captured test output.

    Cargo's target announcements and each libtest running/count/results frame
    must agree. With --show-output, diagnostic blocks belong to a named outer
    case and end only at the complete outer successes/failures table. Raw
    diagnostics remain available to notice and behavioral-row classification.
    Unframed/interleaved reports (including ambiguous --nocapture) fail closed.
    """
    stdout = re.sub(r"\x1b\[[0-9;]*m", "", evidence.get("stdout", ""))
    stderr = re.sub(r"\x1b\[[0-9;]*m", "", evidence.get("stderr", ""))
    targets = re.findall(r"^\s*Running (.+)$|^\s*Doc-tests (.+)$", stderr, re.MULTILINE)
    targets = [running or f"Doc-tests {doc}" for running, doc in targets]
    if not targets:
        raise ValueError("cargo test has no authoritative outer target announcements")
    if re.search(r"^test result:", stderr, re.MULTILINE):
        raise ValueError("cargo test has ambiguous summaries on stderr")
    if "--test" in command:
        name = command[command.index("--test") + 1]
        source = rf"tests/{re.escape(name)}(?:\.rs|/main\.rs)"
        binary = re.escape(name.replace("-", "_"))
        if len(targets) != 1 or not re.fullmatch(rf"{source} \(.*/{binary}-[^/]+\)", targets[0]):
            raise ValueError("cargo test executed the wrong or extra test target")
    if "--lib" in command and (len(targets) != 1 or not targets[0].startswith("unittests ")):
        raise ValueError("cargo test executed the wrong or extra library target")
    suites = []
    active = None
    diagnostic = False
    child_owner = None
    pending_case = None
    tables = {}
    lines = stdout.splitlines()
    index = 0
    while index < len(lines):
        line = lines[index]
        index += 1
        if child_owner is not None:
            if line == f"qa-child-output-end: {child_owner}":
                child_owner = None
            continue
        # Serial libtest writes the case prefix before invoking it. A locked
        # stdout frame can therefore split its result row across child output.
        child_start = re.fullmatch(
            r"(?:(test (\S+)(?: - should panic)? \.\.\. ))?qa-child-output-begin: (\S+)", line)
        if child_start and not diagnostic:
            if not active:
                raise ValueError("cargo test child output has no owning outer suite")
            child_owner = child_start[3]
            if child_start[1]:
                if pending_case or child_start[2] != child_owner:
                    raise ValueError("cargo test child frame disagrees with pending outer case")
                pending_case = (child_start[1], child_start[2])
            if pending_case and pending_case[1] != child_owner:
                raise ValueError("cargo test child frame disagrees with pending outer case")
            active["child_owners"].add(child_owner)
            continue
        if line.startswith("qa-child-output-end:") and not diagnostic:
            raise ValueError("cargo test child output has an unmatched end")
        if pending_case:
            if not line.strip():
                continue
            if not re.fullmatch(r"(ok|FAILED|ignored)(?:, .*)?", line):
                raise ValueError("cargo test has an incomplete pending outer result")
            line = pending_case[0] + line
            pending_case = None
        # Libtest encloses captured output under a known case. A diagnostic
        # may itself contain running/results/FAILED lines; none owns a suite.
        header = re.fullmatch(r"---- (.+) stdout ----", line)
        if header and active and len(active["cases"]) == active["selected"]:
            if header[1] not in active["cases"] or active["cases"][header[1]] == "ignored":
                raise ValueError("cargo test captured output has ambiguous case ownership")
            diagnostic = True
            tables = {}
            continue
        if active and len(active["cases"]) == active["selected"] and line in ("successes:", "failures:"):
            status = "ok" if line == "successes:" else "FAILED"
            names = []
            cursor = index
            while cursor < len(lines) and lines[cursor].startswith("    "):
                names.append(lines[cursor].strip())
                cursor += 1
            expected = {name for name, outcome in active["cases"].items() if outcome == status}
            if names and len(names) == len(set(names)) and set(names) == expected:
                tables[status] = expected
                index = cursor
                continue
        summary = re.fullmatch(
            r"test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; "
            r"0 measured; \d+ filtered out; finished in [0-9.]+s", line)
        if summary:
            if not active:
                raise ValueError("cargo test summary has no owning outer suite")
            expected_tables = {status for status in ("ok", "FAILED")
                               if status in active["cases"].values()}
            if diagnostic and not expected_tables.issubset(tables):
                continue
            counts = [sum(outcome == status for outcome in active["cases"].values())
                      for status in ("ok", "FAILED", "ignored")]
            if len(active["cases"]) != active["selected"] or counts != [int(summary[n]) for n in (2, 3, 4)]:
                raise ValueError("cargo test outer rows and completed counts disagree")
            if any(active["cases"].get(owner) != "ok" for owner in active["child_owners"]):
                raise ValueError("cargo test forwarded child output has no passing outer owner")
            active["child_owners"] = sorted(active["child_owners"])
            active.update(outcome=summary[1], passed=counts[0], failed=counts[1], ignored=counts[2])
            suites.append(active)
            active = None
            diagnostic = False
            tables = {}
            continue
        if diagnostic:
            continue
        if line.startswith("test result:"):
            raise ValueError("cargo test has a malformed or truncated outer summary")
        running = re.fullmatch(r"running (\d+) tests?", line)
        if running:
            if active:
                raise ValueError("cargo test has ambiguous overlapping outer suites")
            active = {"selected": int(running[1]), "cases": {}, "child_owners": set()}
            continue
        case = re.fullmatch(r"test (.+?)(?: - should panic)? \.\.\. (ok|FAILED|ignored)(?:, .*)?", line)
        if case:
            if not active or case[1] in active["cases"]:
                raise ValueError("cargo test row has no unique outer owner")
            active["cases"][case[1]] = case[2]
    if active or child_owner is not None or pending_case is not None or len(suites) != len(targets):
        raise ValueError("cargo test has missing or incomplete outer target reports")
    for suite, target in zip(suites, targets):
        suite["target"] = target
    return suites


def validate_cargo_test_evidence(command, evidence, required_tests=(), required_rows=()):
    """Require completed, non-vacuous Rust tests, including command-kind suites."""
    if not is_cargo_test(command):
        return
    if evidence.get("exit_code") != 0:
        raise ValueError("cargo test command did not exit successfully")
    if evidence.get("output_truncated"):
        raise ValueError("cargo test output was truncated; behavioral evidence is incomplete")
    suites = cargo_outer_suites(command, evidence)
    evidence["outer_suites"] = suites
    passed = sum(row["passed"] for row in suites)
    failed = sum(row["failed"] for row in suites)
    evidence["test_counts"] = {"passed": passed, "failed": failed,
                               "ignored": sum(row["ignored"] for row in suites),
                               "suites": len(suites)}
    passing_tests = sorted({name for suite in suites for name, status in suite["cases"].items() if status == "ok"})
    evidence["passing_tests"] = passing_tests
    if failed or any(row["outcome"] != "ok" for row in suites):
        raise ValueError("cargo test reported failing outer tests")
    if passed == 0:
        raise ValueError("cargo test executed zero passing tests; check the selection")
    missing = set(required_tests) - set(passing_tests)
    if missing:
        raise ValueError(f"cargo test did not pass the required behavioral cases: {sorted(missing)}")
    completed_rows = sorted(set(re.findall(
        r"^qa-scenario-pass: (\S+)$",
        evidence.get("stdout", "") + "\n" + evidence.get("stderr", ""), re.MULTILINE)))
    evidence["passing_rows"] = completed_rows
    missing_rows = set(required_rows) - set(completed_rows)
    if missing_rows:
        raise ValueError(f"cargo test did not complete required behavioral rows: {sorted(missing_rows)}")


def is_node_test(command):
    return (len(command) >= 2 and Path(command[0]).name == "node"
            and "--test" in command)


class NodeTestSkipped(ValueError):
    """Node evidence is otherwise valid but includes unavailable cases."""


def validate_node_test_evidence(command, evidence, required_cases=()):
    """Require named Node TAP cases to have actually executed and passed.

    A successful Node exit alone cannot establish that a browser measurement
    ran: a required case may be skipped (kit unavailable / launch failure
    converted to a skip) or absent (renamed/filtered). Mock cases in the same
    files execute either way, so only the named cases are measurement evidence.
    Populates executed/skipped/failed case lists on ``evidence`` before raising.
    """
    if not is_node_test(command):
        return
    output = evidence.get("stdout", "") + "\n" + evidence.get("stderr", "")
    executed, skipped, failed = [], [], []
    for raw in output.splitlines():
        match = re.match(r"^(ok|not ok) \d+ - (.+)$", raw.strip())
        if not match:
            continue
        name = match.group(2).strip()
        directive = None
        if " # " in name:
            name, directive = (part.strip() for part in name.split(" # ", 1))
        if match.group(1) == "not ok":
            failed.append(name)
        elif directive and directive.upper().startswith(("SKIP", "TODO")):
            skipped.append(name)
        else:
            executed.append(name)
    # Suite rows (e.g. a describe block) are not cases; required names are
    # leaf cases, so suite pass/fail is covered by its leaf rows and exit code.
    evidence["executed_cases"] = sorted(set(executed))
    evidence["skipped_cases"] = sorted(set(skipped))
    evidence["failed_cases"] = sorted(set(failed))
    summary = {}
    for key in ("tests", "pass", "fail", "skipped"):
        found = re.search(rf"^# {key} (\d+)$", output, re.MULTILINE)
        if found:
            summary[key] = int(found.group(1))
    if summary:
        evidence["node_test_counts"] = summary
    if evidence.get("exit_code") != 0:
        raise ValueError("node test command did not exit successfully")
    if evidence.get("output_truncated"):
        raise ValueError("node test output was truncated; behavioral evidence is incomplete")
    if failed or summary.get("fail"):
        raise ValueError(f"node test reported failing cases: {sorted(set(failed))}")
    missing = sorted(set(required_cases) - set(executed) - set(skipped))
    if missing:
        raise ValueError(f"node test did not execute the required browser cases: {missing}")
    skipped_required = sorted(set(required_cases) & set(skipped))
    if skipped_required:
        raise NodeTestSkipped(f"required browser case skipped: {skipped_required}")
    if skipped:
        raise NodeTestSkipped(f"node test skipped cases: {sorted(set(skipped))}")
    if not executed:
        raise ValueError("node test executed zero passing cases; check the selection")


def scenario_decision(inventory, results, candidate_id):
    verify_retained_evidence(results)
    failures = []
    for scenario in inventory["scenarios"]:
        if not scenario["required"]:
            continue
        if scenario.get("kind") == "coverage-gap":
            failures.append(f"{scenario['id']}: required coverage gap: {scenario.get('coverage_gap')}")
            continue
        if scenario.get("coverage_gaps"):
            failures.append(f"{scenario['id']}: required boundary coverage gaps: {scenario['coverage_gaps']}")
            continue
        rows = [row for row in results if row["scenario"] == scenario["id"]]
        if scenario.get("capability") == "browser":
            for row in rows:
                if row["outcome"] == "PASS" and not row.get("retained_evidence"):
                    row.update(outcome="FAIL", assertions=[],
                               retained_evidence_error="browser execution has no retained evidence manifest")
        observed = {item for row in rows for item in row.get("assertions", [])}
        required = set(scenario["assertions"])
        if not rows or any(row["outcome"] != "PASS" for row in rows):
            failures.append(f"{scenario['id']}: missing, failed, or unrun evidence")
        elif observed != required:
            failures.append(f"{scenario['id']}: assertions missing={sorted(required-observed)} unexpected={sorted(observed-required)}")
        elif any(row.get("candidate_id") != candidate_id for row in rows):
            failures.append(f"{scenario['id']}: mixed or stale candidate evidence")
        else:
            for case in scenario.get("retired_cases") or []:
                command = case.get("command") if isinstance(case, dict) else None
                if command and not any(row.get("command") == command for row in rows):
                    failures.append(
                        f"{scenario['id']}: retired case {case.get('retired')} has no executed command")
    for surface, reason in inventory.get("required_capability_gaps", {}).items():
        failures.append(f"{surface}: required capability gap: {reason}")
    return not failures, failures


def isolated_environment(temp: Path, host_env=None):
    keep = ["PATH", "USER", "LOGNAME", "LANG", "LC_ALL", "RUSTUP_TOOLCHAIN",
            "CARGO_BUILD_JOBS", "RUST_TEST_THREADS", "NEXTEST_TEST_THREADS"]
    host_env = os.environ if host_env is None else host_env
    env = {key: host_env[key] for key in keep if key in host_env}
    user_home = Path.home()
    env.update({"HOME": str(temp / "home"), "USERPROFILE": str(temp / "home"),
                "XDG_CONFIG_HOME": str(temp / "xdg"), "TMPDIR": str(temp / "tmp"),
                "CARGO_HOME": host_env.get("CARGO_HOME", str(user_home / ".cargo")),
                "RUSTUP_HOME": host_env.get("RUSTUP_HOME", str(user_home / ".rustup"))})
    for path in (temp / "home", temp / "xdg", temp / "tmp"):
        path.mkdir(parents=True, exist_ok=True)
    return env


def browser_environment(base: dict, playwright_browsers_path: Path | None,
                        browser_ld_library_path: str | None,
                        browser_fontconfig_file: Path | None = None,
                        playwright_module: Path | None = None):
    """Add only declared browser capability paths to the disposable child env."""
    env = dict(base)
    if playwright_module:
        env["PLAYWRIGHT_MODULE"] = str(playwright_module)
    if playwright_browsers_path:
        env["PLAYWRIGHT_BROWSERS_PATH"] = str(playwright_browsers_path)
    if browser_ld_library_path:
        env["LD_LIBRARY_PATH"] = browser_ld_library_path
    if browser_fontconfig_file:
        env["FONTCONFIG_FILE"] = str(browser_fontconfig_file)
    return env


# Install diagnostics keep only the newest lines of npm output and debug log.
# Registry URLs, addresses and credential-bearing lines are redacted before they
# reach the report, since a private registry can appear in any of them.
_INSTALL_TAIL_LINES = 12
_INSTALL_LINE_CHARS = 240
_INSTALL_LOG_READ_BYTES = 65_536
_INSTALL_CREDENTIAL = re.compile(
    r"(?i)authorization|cookie|_auth|token[=:\s]|password|passwd|secret|bearer|api[-_]?key")
_INSTALL_URL = re.compile(r"[A-Za-z][A-Za-z0-9+.-]*://[^\s'\"<>]+")
_INSTALL_ADDRESS = re.compile(r"\[[0-9A-Fa-f:.]+\]|\b(?:\d{1,3}\.){3}\d{1,3}\b")


def redacted_install_line(line: str) -> str:
    """Return one npm output line with URLs (and their userinfo and query) and addresses removed.

    A line that still names a credential after that is replaced whole, so the
    package name in an ordinary progress line survives the redaction.
    """
    line = _INSTALL_ADDRESS.sub("<address>", _INSTALL_URL.sub("<url>", line))
    if _INSTALL_CREDENTIAL.search(line):
        return "<redacted: credential-bearing line>"
    return line[:_INSTALL_LINE_CHARS]


_INSTALL_NOTICE = re.compile(r"(?i)^(?:SKIP:|DEFERRED:|skipping\b)")


def redacted_install_output(text: str) -> str:
    """Redact every line of raw npm output, keeping a capability notice's prefix.

    A notice whose line is replaced whole still opens with its `SKIP:`,
    `DEFERRED:` or `skipping` marker, so classification survives the redaction
    while no URL, address or credential-bearing text does."""
    lines = []
    for line in text.splitlines():
        if not line.strip():
            continue
        redacted = redacted_install_line(line)
        notice = _INSTALL_NOTICE.match(line)
        if notice and not _INSTALL_NOTICE.match(redacted):
            redacted = f"{notice.group(0)} {redacted}"
        lines.append(redacted)
    return "\n".join(lines)


def redact_install_evidence(install: dict) -> dict:
    """Apply the install redactor to the record in place, before any projection.

    The same dict is held by the local-command cleanup registry, so redacting
    here also covers `scratch_cleanup.unverified_commands`. Command identity,
    status and cleanup truth are untouched."""
    for field in ("stdout", "stderr"):
        install[field] = redacted_install_output(install.get(field) or "")
    return install


def install_last_progress(cache: Path, finished: float):
    """Describe the newest npm debug log: when it last advanced and its redacted tail."""
    try:
        newest = max(cache.glob("_logs/*.log"), key=lambda path: path.stat().st_mtime, default=None)
        if newest is None:
            return {"available": False, "reason": "npm wrote no debug log"}
        status = newest.stat()
        with newest.open("rb") as handle:
            handle.seek(max(0, status.st_size - _INSTALL_LOG_READ_BYTES))
            lines = handle.read().decode(errors="replace").splitlines()
    except OSError as error:
        return {"available": False, "reason": f"npm debug log unreadable: {error.strerror}"}
    if status.st_size > _INSTALL_LOG_READ_BYTES:
        lines = lines[1:]  # the first line may begin inside an earlier record
    return {"available": True, "log_bytes": status.st_size,
            "last_write_at": datetime.fromtimestamp(status.st_mtime, timezone.utc).isoformat(),
            "idle_seconds_at_finish": round(max(0.0, finished - status.st_mtime), 3),
            "lines": [redacted_install_line(line) for line in lines if line.strip()][-_INSTALL_TAIL_LINES:]}


def install_record(install: dict, cache: Path, duration_seconds: float, timeout_seconds: int):
    """Project one `npm ci` run into bounded, redacted report fields.

    The caller has already redacted `install` in place (`redact_install_evidence`),
    so its stdout and stderr hold only redacted lines and raw output is not kept on
    the in-memory record. The report gets the attribution (duration, timeout,
    outcome), the capability notices read from that redacted output (their
    `SKIP:`, `DEFERRED:` and `skipping` prefixes survive redaction), and redacted
    tails of its stdout, stderr and debug log.
    """
    def tail(text: str):
        return [redacted_install_line(line) for line in text.splitlines() if line.strip()][-_INSTALL_TAIL_LINES:]

    return {"command": install["command"], "started_at": install["started_at"],
            "duration_seconds": round(duration_seconds, 3), "timeout_seconds": timeout_seconds,
            "timed_out": install["timed_out"], "exit_code": install["exit_code"],
            "outcome": install["outcome"], "cleanup_verified": install["cleanup_verified"],
            "output_truncated": install["output_truncated"],
            "capability_notices": execution_notices(install),
            "stdout_tail": tail(install["stdout"]), "stderr_tail": tail(install["stderr"]),
            "last_progress": install_last_progress(cache, time.time())}


def website_build_evidence(repo: Path, temp: Path, env: dict, command, install_timeout=1800):
    """Install and build a scratch copy, leaving candidate dependencies untouched.

    `install_timeout` is the hard limit on `npm ci`; its record attributes that
    step's duration, outcome and timeout separately from the build.
    """
    root = temp / "website-validation"
    root.mkdir()
    shutil.copytree(repo / "website", root / "website",
                    ignore=shutil.ignore_patterns("node_modules", "dist", ".astro"))
    # The website imports the repository changelog one directory above its root.
    shutil.copyfile(repo / "CHANGELOG.md", root / "CHANGELOG.md")
    website_env = {**env, "npm_config_cache": str(root / "npm-cache"),
                   "ASTRO_TELEMETRY_DISABLED": "1"}
    started = time.monotonic()
    install = redact_install_evidence(observe_local_command(
        run(["npm", "--prefix", "website", "ci"], cwd=root, env=website_env, timeout=install_timeout)))
    preparation = install_record(install, root / "npm-cache", time.monotonic() - started, install_timeout)
    if preparation["outcome"] == "PASS":
        evidence = observe_local_command(run(command, cwd=root, env=website_env, timeout=1800))
    else:
        evidence = {"command": command, "exit_code": preparation["exit_code"],
                    "stdout": "", "stderr": "website dependency preparation failed; build not run",
                    "outcome": "FAIL", "cleanup_verified": preparation["cleanup_verified"]}
    evidence["preparation"] = preparation
    evidence["working_directory"] = str(root)
    return evidence


def inspect_browser_capability(playwright_module: Path, env: dict, repo: Path):
    probe = observe_local_command(run([
        "node", "--input-type=module", "-e",
        "import { pathToFileURL } from 'node:url'; "
        "const { chromium } = await import(pathToFileURL(process.argv[1]).href); "
        "const browser = await chromium.launch({ headless: true }); "
        "console.log(browser.version()); await browser.close();",
        str(playwright_module),
    ], cwd=repo, env=env, timeout=180))
    version = probe["stdout"].strip() if probe["exit_code"] == 0 else None
    return probe, version


def inspect_nested_sandbox_capability(capability, env, repo):
    """Probe the fixture operation itself, never infer availability from scenario errors."""
    if capability == "sandbox-apply":
        command = ["/usr/bin/sandbox-exec", "-p", "(version 1) (allow default)", "/usr/bin/true"]
    else:
        # Use the same TMPDIR and protected spellings as the Cargo fixtures.
        # All bytes are synthetic and stay under the disposable sweep root.
        command = [sys.executable, "-c", """
import errno, json, sys, tempfile
from pathlib import Path
denied = []
with tempfile.TemporaryDirectory(prefix="qa-protected-write-", dir=sys.argv[1]) as directory:
    for name in [".env", ".ENV.local", ".Orbit/state.json", ".orbit/private.json", ".Env.local", ".ENVRC"]:
        path = Path(directory) / name
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("synthetic capability probe\\n")
        except OSError as error:
            if error.errno not in (errno.EPERM, errno.EACCES):
                raise
            denied.append({"path": name, "errno": error.errno, "error": str(error)})
print(json.dumps({"denied": denied}))
sys.exit(77 if denied else 0)
""", env["TMPDIR"]]
    evidence = observe_local_command(run(command, cwd=repo, env=env))
    unavailable = False
    if capability == "sandbox-apply":
        unavailable = (evidence["exit_code"] == 71 and
                       "sandbox_apply: Operation not permitted" in evidence.get("stderr", ""))
    elif evidence["exit_code"] == 77:
        try:
            denied = json.loads(evidence["stdout"])["denied"]
            unavailable = bool(denied) and all(item["errno"] in (errno.EPERM, errno.EACCES)
                                               for item in denied)
        except (ValueError, KeyError, TypeError):
            pass
    # A timeout, truncated log or unverified cleanup is a probe failure, not
    # permission to conceal a harness defect as an unavailable capability.
    if (unavailable and not evidence.get("output_truncated")
            and evidence.get("cleanup_verified") is True):
        evidence["outcome"] = "NOT_RUN"
    else:
        finalize_result(evidence, [], "capability-probe")
    return {"capability": capability, **evidence}


_PROBE_REFUSED_EXIT = 77


def probe_process_observation():
    """Read the process table once, as cleanup supervision does.

    Exit 77 for a refused read. A failed, empty or truncated listing is a
    failed probe, never a missing capability."""
    try:
        table = _proc_snapshot()
    except ProcessObservationUnavailable as error:
        print(error, file=sys.stderr)
        refusals = (os.strerror(errno.EPERM), os.strerror(errno.EACCES))
        return _PROBE_REFUSED_EXIT if str(error).endswith(refusals) else 1
    if os.getpid() not in table:
        print("process listing omits the probe itself", file=sys.stderr)
        return 1
    return 0


def inspect_process_observation_capability():
    """Probe whether this environment allows process observation; None off macOS.

    A plain subprocess: the probe spawns nothing, and supervising it would need
    the very capability it asks about."""
    if platform.system() != "Darwin":
        return None
    command = [sys.executable, str(_HARNESS_PATH), "--probe-process-observation"]
    evidence = {"capability": "process-observation", "command": command, "exit_code": None,
                "stdout": "", "stderr": ""}
    try:
        completed = subprocess.run(command, capture_output=True, text=True, timeout=60)
        evidence.update(exit_code=completed.returncode, stdout=completed.stdout, stderr=completed.stderr)
    except (OSError, subprocess.TimeoutExpired) as error:
        evidence["stderr"] = str(error)
    evidence["outcome"] = {0: "PASS", _PROBE_REFUSED_EXIT: "NOT_RUN"}.get(evidence["exit_code"], "FAIL")
    return evidence


def scenario_sandbox_probe(scenario, temp, env, repo, probes):
    capability = {
        "definition-policy-boundary": "sandbox-apply",
        "distributed-drain-owner-roundtrip": "protected-fixture-write",
        "workflow-process-boundary": "protected-fixture-write",
    }.get(scenario)
    if platform.system() != "Darwin" or capability is None:
        return None
    if capability not in probes:
        probes[capability] = inspect_nested_sandbox_capability(capability, env, repo)
    return probes[capability]


def sandbox_capability_gate(scenario, command, candidate_id, probe):
    if probe is None or probe["outcome"] == "PASS":
        return None
    reason = f"{probe['capability']}: preflight {probe['outcome']}; scenario was not executed"
    result = {"scenario": scenario, "command": command, "exit_code": None,
              "stdout": "", "stderr": reason, "outcome": probe["outcome"],
              "assertions": [], "candidate_id": candidate_id, "capability_probe": probe}
    if probe["outcome"] == "NOT_RUN":
        result["missing_capabilities"] = [reason]
    return result


def add_result(results, scenario, evidence):
    evidence["scenario"] = scenario
    results.append(evidence)


def run_builtins(repo: Path, orbit_bin: str, temp: Path, env: dict, candidate_id: str):
    """Run the local built-in scenarios; return (results, halt_reason).

    A prerequisite step that fails stops the run with a reason, which the caller
    records on every scenario that was not reached.
    """
    results = []
    sandbox_probes = {}
    root = temp / "home/.orbit"
    work = temp / "workspace"
    other = temp / "other-workspace"
    for path in (work, other):
        path.mkdir()
        for argv in (["git", "init", "-q", "-b", "main"], ["git", "add", "README.md"]):
            if argv[1] == "add":
                (path / "README.md").write_text("fixture\n")
            evidence = observe_local_command(run(argv, cwd=path, env=env))
            if evidence["exit_code"] != 0:
                raise RuntimeError(f"fixture setup failed: {evidence}")
        evidence = observe_local_command(run(
            ["git", "-c", "user.name=Orbit QA", "-c", "user.email=qa@example.invalid",
             "commit", "-qm", "fixture"], cwd=path, env=env))
        if evidence["exit_code"] != 0:
            raise RuntimeError(f"fixture commit failed: {evidence}")

    def checked(scenario, argv, cwd, assertions, validator, *, accept_nonzero=False):
        probe = scenario_sandbox_probe(scenario, temp, env, repo, sandbox_probes)
        gated = sandbox_capability_gate(scenario, argv, candidate_id, probe)
        if gated is not None:
            results.append(gated)
            return None
        evidence = observe_local_command(run(argv, cwd=cwd, env=env))
        if probe is not None:
            evidence["capability_probe"] = probe
        failure = None
        try:
            validator(evidence)
        except (AssertionError, KeyError, OSError, TypeError, ValueError) as error:
            failure = str(error)
        add_result(results, scenario, finalize_result(evidence, assertions, candidate_id, failure,
                                                       accept_nonzero=accept_nonzero))
        return evidence if failure is None else None

    def succeeds(evidence):
        if evidence["exit_code"] != 0:
            raise ValueError(f"command exited {evidence['exit_code']}")

    initialized = checked("isolated-cli-lifecycle",
            [orbit_bin, "init", "--non-interactive", "--skip-host-prerequisites",
             "--machine-name", "qa-machine", "--task-prefix", "QAF"],
            temp, ["global-init-persists-isolated-root"], succeeds)
    if initialized is None:
        return results, "disposable global init failed; later built-in scenarios depend on its isolated root"
    checked("isolated-cli-lifecycle", [orbit_bin, "workspace", "init", "--name", "qa-primary"],
            work, ["workspace-init-registers-primary"], succeeds)
    checked("workspace-boundary", [orbit_bin, "workspace", "init", "--name", "qa-other"],
            other, ["second-workspace-isolated"], succeeds)

    def primary_workspace(evidence):
        body = parse_json(evidence, "workspace show")
        observed = Path(body["checkout"]["repo_root"]).resolve()
        if observed != work.resolve():
            raise ValueError(f"wrong workspace: expected {work.resolve()}, got {observed}")

    checked("workspace-boundary",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "workspace", "show", "--format", "json"],
            other, ["explicit-selector-wins-over-cwd"], primary_workspace)

    destination = work / ".orbit/auto_tasks/qa-full-sweep.yaml"
    destination.parent.mkdir(parents=True, exist_ok=True)
    # Exercise auto-task registration without requiring the operator's ignored,
    # workspace-local sign-off definition to exist on the testing machine.
    destination.write_text("""schemaVersion: 1
name: qa-full-sweep
description: Disposable registration and manual mint fixture
enabled: false
schedule:
  cron: 0 0 * * *
template:
  title: Perform complete pre-release Orbit QA sign-off
  description: Verify disposable fixture registration and manual minting.
  acceptance_criteria: [Fixture task persists]
  task_type: chore
  complexity: low
  priority: low
  status: backlog
dedupe: skip_if_open
created_by: human
created_at: 2026-01-01T00:00:00Z
updated_by: human
updated_at: 2026-01-01T00:00:00Z
""")

    def task_added(evidence):
        body = parse_json(evidence, "task add")
        if body.get("title") != "QA behavioral fixture" or not body.get("id", "").startswith("QAF-"):
            raise ValueError("task add did not return the requested persisted task")

    task = checked("isolated-cli-lifecycle",
                   [orbit_bin, "--root", str(root), "--workspace", str(work), "task", "add",
                    "--title", "QA behavioral fixture", "--description", "unique qa search marker",
                    "--complexity", "low", "--status", "backlog",
                    "--acceptance-criteria", "fixture round trip", "--json"], work,
                   ["task-add-returns-requested-fields"], task_added)
    if task is None:
        return results, "disposable task add failed; later built-in scenarios depend on the fixture task"
    task_id = json.loads(task["stdout"])["id"]
    payload = work / "qa-artifact.txt"
    payload.write_text("qa evidence payload\n")

    def shown(evidence):
        body = parse_json(evidence, "task show")
        if body.get("id") != task_id or body.get("title") != "QA behavioral fixture":
            raise ValueError("task show did not read back the created task")
        if body.get("acceptance_criteria") != ["fixture round trip"]:
            raise ValueError("task acceptance criteria changed during round trip")

    checked("isolated-cli-lifecycle",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "task", "show", task_id, "--json"],
            work, ["task-show-round-trips-payload"], shown)
    checked("isolated-cli-lifecycle",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "task", "artifact", "put",
             task_id, str(payload), "--path", "qa/evidence.txt", "--model", "codex", "--json"],
            work, ["artifact-put-mutates-task"], lambda evidence: parse_json(evidence, "artifact put"))

    def artifact_read(evidence):
        if evidence["exit_code"] != 0 or evidence["stdout"] != "qa evidence payload\n":
            raise ValueError("artifact get did not return exact persisted bytes")

    checked("isolated-cli-lifecycle",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "task", "artifact", "get",
             task_id, "qa/evidence.txt"], work, ["artifact-get-round-trips-exact-content"], artifact_read)

    def listed(evidence):
        body = parse_json(evidence, "task list")
        rows = body if isinstance(body, list) else body.get("items", body.get("tasks", []))
        if task_id not in {row.get("id") for row in rows}:
            raise ValueError("task list omitted the created task")

    checked("isolated-cli-lifecycle",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "task", "list", "--limit", "20", "--json"],
            work, ["task-list-contains-created-task"], listed)

    def refused(evidence):
        if type(evidence["exit_code"]) is not int or evidence["exit_code"] == 0:
            raise ValueError("command did not complete with a nonzero refusal status")

    checked("workspace-boundary",
            [orbit_bin, "--root", str(root), "--workspace", str(other), "task", "show", task_id, "--json"],
            other, ["cross-workspace-task-read-refused"], refused, accept_nonzero=True)

    config_path = work / ".orbit/config.toml"
    config_set = checked("config-transaction",
                         [orbit_bin, "--root", str(root), "--workspace", str(work), "config", "set",
                          "workflow.base_branch", "qa-candidate", "--fresh"], work,
                         ["supported-setting-persists"], succeeds)
    if config_set is None:
        return results, "disposable config set failed; later built-in scenarios depend on the persisted setting"

    def config_readback(evidence):
        body = parse_json(evidence, "config get")
        if body.get("key") != "workflow.base_branch" or body.get("value") != "qa-candidate":
            raise ValueError("config get did not return the exact persisted value")
        if body.get("scope") != "workspace" or Path(body.get("path", "")).resolve() != config_path.resolve():
            raise ValueError("config get read from the wrong scope or path")

    checked("config-transaction",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "config", "get",
             "workflow.base_branch", "--scope", "workspace", "--format", "json"], work,
            ["exact-setting-readback"], config_readback)
    config_before_invalid = config_path.read_bytes()

    def invalid_config_refused(evidence):
        refused(evidence)
        if config_path.read_bytes() != config_before_invalid:
            raise ValueError("invalid config write changed config.toml bytes")

    checked("config-transaction",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "config", "set",
             "execution.codex.sandbox", "not-a-real-mode"], work,
            ["invalid-setting-refused-without-byte-change"], invalid_config_refused,
            accept_nonzero=True)

    identity_path = root / "config.toml"
    registry_path = root / "workspaces.json"

    def machine_identity(evidence):
        body = parse_json(evidence, "config show")
        settings = body.get("settings", {})
        if settings.get("machine.name") != "qa-machine" or settings.get("machine.task_prefix") != "QAF":
            raise ValueError("config show did not return the initialized identity")
        machine_id = settings.get("machine.id")
        if not isinstance(machine_id, str) or not machine_id.startswith("hm_"):
            raise ValueError("config show returned an invalid stable machine.id")

    initial_machine = checked("machine-identity-transaction",
                              [orbit_bin, "--root", str(root), "--workspace", str(work),
                               "config", "show", "--scope", "global", "--format", "json"],
                              work, ["initialized-identity-readback"], machine_identity)
    initial_machine_id = (
        json.loads(initial_machine["stdout"])["settings"]["machine.id"] if initial_machine else None
    )
    checked("machine-identity-transaction",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "config", "set",
             "--global", "machine.name", "qa-renamed"], work,
            ["supported-rename-updates-the-machine-name"], succeeds)

    def renamed_identity(evidence):
        body = parse_json(evidence, "renamed config show")
        settings = body.get("settings", {})
        if settings.get("machine.id") != initial_machine_id or settings.get("machine.name") != "qa-renamed":
            raise ValueError("rename changed stable identity or failed machine.name readback")

    checked("machine-identity-transaction",
            [orbit_bin, "--root", str(root), "--workspace", str(work),
             "config", "show", "--scope", "global", "--format", "json"], work,
            ["rename-preserves-machine-id-and-reads-back"], renamed_identity)
    identity_before_invalid = identity_path.read_bytes()
    registry_before_invalid = registry_path.read_bytes()

    def invalid_identity_refused(evidence):
        refused(evidence)
        if (identity_path.read_bytes() != identity_before_invalid
                or registry_path.read_bytes() != registry_before_invalid):
            raise ValueError("refused machine edit changed identity or registry bytes")

    # `machine.id` and `machine.task_prefix` are read-only, a workspace layer
    # may not carry `[machine]` at all, and a malformed name is refused — each
    # without touching a byte of either file.
    checked("machine-identity-transaction",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "config", "set",
             "--global", "machine.id", "hm_forged"], work,
            ["immutable-machine-id-refused-without-mutation"],
            invalid_identity_refused, accept_nonzero=True)
    checked("machine-identity-transaction",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "config", "set",
             "--global", "machine.task_prefix", "ZZ"], work,
            ["immutable-task-prefix-refused-without-mutation"],
            invalid_identity_refused, accept_nonzero=True)
    checked("machine-identity-transaction",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "config", "set",
             "machine.name", "workspace-scoped"], work,
            ["workspace-scoped-machine-key-refused-without-mutation"],
            invalid_identity_refused, accept_nonzero=True)
    checked("machine-identity-transaction",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "config", "set",
             "--global", "machine.name", "invalid/name"], work,
            ["invalid-rename-refused-without-mutation"],
            invalid_identity_refused, accept_nonzero=True)

    log_path = temp / "qa-unified-log.jsonl"
    selected_event = {
        "timestamp": "2026-09-10T01:02:03.000000000Z", "level": "INFO",
        "target": "orbit.qa.selected", "fields": {"message": "qa exact record", "case": 12062},
    }
    ignored_event = {
        "timestamp": "2026-09-10T01:02:04.000000000Z", "level": "DEBUG",
        "target": "orbit.qa.ignored", "fields": {"message": "must not be selected"},
    }
    log_path.write_text("\n".join([json.dumps(ignored_event), "not-json", json.dumps(selected_event)]) + "\n")

    def exact_log_record(evidence):
        succeeds(evidence)
        lines = [json.loads(line) for line in evidence["stdout"].splitlines() if line.strip()]
        if lines != [selected_event]:
            raise ValueError(f"log tail selected the wrong records: {lines!r}")

    checked("unified-log-selection",
            [orbit_bin, "--root", str(root), "log", "tail", "-n", "10", "--target",
             "orbit.qa.selected", "--level", "info", "--path", str(log_path), "--format", "ndjson"],
            work, ["exact-filtered-unified-record"], exact_log_record)

    def empty_log_selection(evidence):
        succeeds(evidence)
        if evidence["stdout"] != "":
            raise ValueError("negative log filter returned a record")

    checked("unified-log-selection",
            [orbit_bin, "--root", str(root), "log", "tail", "-n", "10", "--target",
             "orbit.qa.absent", "--path", str(log_path), "--format", "ndjson"], work,
            ["nonmatching-and-malformed-records-are-excluded"], empty_log_selection)

    migration_root = temp / "migration-root"
    migration_init = checked(
        "migration-lifecycle",
        [orbit_bin, "--root", str(migration_root), "init", "--non-interactive",
         "--skip-host-prerequisites", "--machine-name", "qa-migration", "--task-prefix", "QAM"],
        temp, ["disposable-migration-fixture-initialized"], succeeds,
    )
    if migration_init is None:
        return results, "disposable migration-root init failed; later built-in scenarios depend on it"
    migration_marker = migration_root / "state/layout.version"
    migration_marker.parent.mkdir(parents=True, exist_ok=True)
    migration_marker.write_text("1\n")
    migration_before = migration_marker.read_bytes()

    def pending_migration(evidence):
        refused(evidence)
        if "migration(s) pending" not in evidence.get("stderr", ""):
            raise ValueError("dry-run did not report pending migrations")
        if migration_marker.read_bytes() != migration_before:
            raise ValueError("migration dry-run changed the legacy marker")

    checked("migration-lifecycle",
            [orbit_bin, "--root", str(migration_root), "migrate", "--dry-run", "--json"],
            temp, ["legacy-dry-run-reports-pending-without-mutation"], pending_migration,
            accept_nonzero=True)

    def adopted_isolated_authority(evidence):
        # An explicit-root data directory records no authority on init. Adoption
        # is the supported way to name the isolated root; it must not migrate.
        body = parse_json(evidence, "authority adoption")
        record = body.get("workspace_authority")
        if not isinstance(record, dict):
            raise ValueError("authority adoption returned no workspace_authority record")
        if record.get("recorded") is not True or record.get("evidence") != "explicit_root":
            raise ValueError("migration fixture did not record its isolated explicit-root authority")
        authority = record.get("authority")
        orbit_dir = record.get("orbit_dir")
        isolated = migration_root.resolve()
        if (not isinstance(authority, str) or not isinstance(orbit_dir, str)
                or Path(authority).resolve() != isolated or Path(orbit_dir).resolve() != isolated):
            raise ValueError("adoption recorded a workspace or authority other than the isolated root")
        if record.get("layout_version") != 1 or migration_marker.read_bytes() != migration_before:
            raise ValueError("authority adoption migrated or changed the legacy marker")

    checked("migration-lifecycle",
            [orbit_bin, "--root", str(migration_root), "migrate", "--adopt-authority",
             str(migration_root), "--json"],
            temp, ["isolated-explicit-root-authority-adopted"], adopted_isolated_authority)

    def applied_migration(evidence):
        body = parse_json(evidence, "confirmed migration")
        layout = body.get("layout", {})
        if body.get("up_to_date") is not True or layout.get("current") != layout.get("supported"):
            raise ValueError("confirmed migration did not reach the supported layout")
        applied = body.get("applied_layout", [])
        if not applied or applied[0].get("version") != 2:
            raise ValueError("confirmed migration did not report the known legacy transition")

    checked("migration-lifecycle",
            [orbit_bin, "--root", str(migration_root), "migrate", "--confirm", "--json"],
            temp, ["confirmed-migration-applies-known-legacy-state"], applied_migration)

    def idempotent_migration(evidence):
        body = parse_json(evidence, "repeated migration")
        if body.get("up_to_date") is not True or body.get("applied_layout") != []:
            raise ValueError("repeated migration was not idempotent")

    checked("migration-lifecycle",
            [orbit_bin, "--root", str(migration_root), "migrate", "--confirm", "--json"],
            temp, ["repeated-migration-is-idempotent"], idempotent_migration)
    migration_marker.write_text("99\n")
    newer_before = migration_marker.read_bytes()
    migration_identity_path = migration_root / "config.toml"
    migration_identity_before = migration_identity_path.read_bytes()

    def newer_migration_refused(evidence):
        refused(evidence)
        if "newer" not in evidence.get("stderr", ""):
            raise ValueError("newer migration refusal did not explain the incompatibility")
        if (migration_marker.read_bytes() != newer_before
                or migration_identity_path.read_bytes() != migration_identity_before):
            raise ValueError("newer migration refusal changed marker or machine identity bytes")

    checked("migration-lifecycle",
            [orbit_bin, "--root", str(migration_root), "migrate", "--dry-run", "--json"],
            temp, ["newer-state-refused-without-mutation"], newer_migration_refused,
            accept_nonzero=True)

    def auto_task_show(evidence):
        body = parse_json(evidence, "auto-task show")
        if body.get("name") != "qa-full-sweep" or body.get("enabled") is not False:
            raise ValueError("manual full sweep registration is missing or enabled")

    checked("auto-task-registration-mint",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "auto-task", "show",
             "qa-full-sweep", "--format", "json"], work,
            ["definition-is-present-and-disabled"], auto_task_show)

    def minted(evidence):
        body = parse_json(evidence, "auto-task mint")
        if not body.get("id") or body.get("title") != "[auto-task] Perform complete pre-release Orbit QA sign-off":
            raise ValueError("manual mint did not create the declared task")

    checked("auto-task-registration-mint",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "auto-task", "mint",
             "qa-full-sweep", "--json"], work, ["manual-mint-persists-declared-task"], minted)

    def catalog(evidence):
        body = parse_json(evidence, "job list")
        rows = body if isinstance(body, list) else body.get("items", [])
        names = {row.get("name") or row.get("id") or row.get("job_id") for row in rows}
        expected = {"task_pilot_pipeline", "worktree_gc_pipeline", "task_publication_pipeline"}
        if not expected.issubset(names):
            raise ValueError(f"job catalog missing {sorted(expected-names)}")
    checked("workflow-definition-boundary",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "job", "list", "--format", "json"],
            work, ["job-catalog-returns-structured-installed-definitions"], catalog)

    def step_activities(evidence):
        body = parse_json(evidence, "job show")
        if "activity:prepare_task_pilot" not in json.dumps(body.get("steps")):
            raise ValueError("job show does not name the activity its steps run")
    checked("workflow-definition-boundary",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "job", "show",
             "task_pilot_pipeline", "--format", "json"],
            work, ["job-show-names-step-activities"], step_activities)

    def publication_activity(evidence):
        body = parse_json(evidence, "publication job show")
        if "activity:task_publication" not in json.dumps(body.get("steps")):
            raise ValueError("publication job does not name its deterministic activity")
    checked("workflow-definition-boundary",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "job", "show",
             "task_publication_pipeline", "--format", "json"],
            work, ["publication-job-names-task-publication-activity"], publication_activity)

    def search_result(evidence):
        body = parse_json(evidence, "search")
        encoded = json.dumps(body)
        if task_id not in encoded or "QA behavioral fixture" not in encoded:
            raise ValueError("lexical search did not return the created task")

    checked("search-observability-boundary",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "search",
             "unique qa search marker", "--kind", "task", "--json"], work,
            ["search-returns-created-task"], search_result)

    def friction_added(evidence):
        body = parse_json(evidence, "friction add")
        if "qa isolated friction marker" not in json.dumps(body):
            raise ValueError("friction add did not return persisted marker")

    checked("search-observability-boundary",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "friction", "add",
             "--title", "QA friction", "--body", "qa isolated friction marker", "--model", "codex", "--json"],
            work, ["friction-add-persists-record"], friction_added)
    checked("search-observability-boundary",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "tool", "run", "orbit.task.show",
             "--input", json.dumps({"id":task_id,"model":"codex"}), "--format", "json"],
            work, [], lambda evidence: parse_json(evidence, "tool task.show"))

    def reindex_stats(evidence):
        body = parse_json(evidence, "search reindex")
        # The isolated workspace contains the seeded task with nonempty text.
        # Counts are usize fields, so booleans and coercible strings are invalid.
        if (not isinstance(body, dict)
                or any(type(body.get(key)) is not int for key in ("tasks", "chunks"))
                or body["tasks"] < 1 or body["chunks"] < body["tasks"]):
            raise ValueError("search reindex did not report positive task/chunk statistics for seeded data")

    checked("search-observability-boundary",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "search", "reindex", "--json"],
            work, ["search-reindex-reports-chunks"], reindex_stats)
    checked("search-observability-boundary",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "doctor", "--json"],
            work, ["doctor-reports-isolated-workspace-health"], lambda evidence: parse_json(evidence, "doctor"))

    for command, assertion in ((["tool", "list", "--format", "json"], "tool-definitions-are-structured"),
                               (["plugin", "list", "--format", "json"], "plugin-inventory-is-structured")):
        checked("definition-policy-boundary",
                [orbit_bin, "--root", str(root), "--workspace", str(work), *command], work,
                [assertion], lambda evidence, assertion=assertion: parse_json(evidence, assertion))

    plugin_source = temp / "qa-plugin"
    # A plugin source keeps its plugin in `.orbit-plugin/`, the only tree installed.
    plugin_root = plugin_source / ".orbit-plugin"
    (plugin_root / "bin").mkdir(parents=True)
    backend = plugin_root / "bin/backend.sh"
    backend.write_text("#!/bin/sh\ninput=$(cat)\nprintf '{\"ok\":true,\"output\":{\"echo\":%s}}\\n' \"$input\"\n")
    backend.chmod(0o755)
    (plugin_root / "plugin.yaml").write_text("""schemaVersion: 2
kind: Plugin
metadata:
  name: qashapes
  version: 0.1.0
  description: Isolated QA command group.
spec:
  backend:
    type: exec
    command: bin/backend.sh
  tools:
    - name: recommend
      description: Echo schema-derived input.
      execution_kind: read_only
      mcp_scope: workspace
      input_schema:
        type: object
        properties:
          query: { type: string }
          max_depth: { type: integer }
          tags: { type: array, items: { type: string } }
      cli:
        positional: [query]
""")
    plugin_base = [orbit_bin, "--root", str(root), "--workspace", str(work)]
    added = checked("definition-policy-boundary",
                    [*plugin_base, "plugin", "add", str(plugin_source)], work, [], succeeds)
    enabled = (checked("definition-policy-boundary",
                       [*plugin_base, "plugin", "enable", "qashapes"], work, [], succeeds)
               if added else None)
    if enabled:
        plugin_input = {"query": "leakage", "max_depth": 3, "tags": ["rust", "cli"]}
        operator_env = {**env, "ORBIT_OPERATOR": "1"}
        group = observe_local_command(run(
            [*plugin_base, "qashapes", "recommend", "leakage", "--max-depth", "3",
             "--tags", "rust", "--tags", "cli", "--format", "json"],
            cwd=work, env=operator_env))
        tool = observe_local_command(run(
            [*plugin_base, "tool", "run", "qashapes.recommend", "--input",
             json.dumps(plugin_input), "--format", "json"], cwd=work, env=operator_env))
        probe = scenario_sandbox_probe("definition-policy-boundary", temp, env, repo, sandbox_probes)
        if probe is not None:
            group["capability_probe"] = tool["capability_probe"] = probe
        failure = None
        try:
            group_body = parse_json(group, "plugin command group")
            tool_body = parse_json(tool, "plugin tool run")
            if group_body != tool_body or group_body.get("echo", {}).get("input") != plugin_input:
                raise ValueError("plugin command group and tool run returned different behavior")
        except (AttributeError, TypeError, ValueError) as error:
            failure = str(error)
        add_result(results, "definition-policy-boundary",
                   finalize_result(tool, [], candidate_id))
        add_result(results, "definition-policy-boundary",
                   finalize_result(group,
                                   ["plugin-derived-command-groups-match-tool-run"] if failure is None else [],
                                   candidate_id, failure))

    def fs_access(evidence):
        body = parse_json(evidence, "doctor fs-access")
        if body.get("read", {}).get("allowed") is not True or body.get("modify", {}).get("allowed") is not False:
            raise ValueError("implementer must read but not modify the workspace task store")
    checked("definition-policy-boundary",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "doctor", "fs-access",
             "implementer", ".orbit/tasks/x", "--json"], work,
            ["doctor-fs-access-dry-runs-profile"], fs_access)

    def providers(evidence):
        rows = parse_json(evidence, "doctor providers")
        if not rows or any("sandbox" not in row or "cli_available" not in row for row in rows):
            raise ValueError("doctor providers must report each executor's CLI and sandbox")
    checked("definition-policy-boundary",
            [orbit_bin, "--root", str(root), "--workspace", str(work), "doctor", "providers",
             "--format", "json"], work,
            ["doctor-providers-report-executor-sandbox"], providers)

    initialize = {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"qa","version":"1"}}}
    requests = [initialize,
        {"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}},
        {"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"orbit_workspace_list","arguments":{}}},
        {"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"orbit_task_show","arguments":{"id":task_id,"workspace":str(work),"model":"codex"}}},
        {"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"orbit_task_show","arguments":{"id":task_id,"workspace":str(other),"model":"codex"}}}]
    mcp_evidence = observe_local_command(run(
        [orbit_bin, "mcp", "serve", "--workspace", str(work)], cwd=work,
        env=env, input_text="".join(json.dumps(item)+"\n" for item in requests),
        timeout=30))
    failure = None
    try:
        responses = {}
        for line in mcp_evidence["stdout"].splitlines():
            if not line.strip():
                continue
            body = json.loads(line)
            if not isinstance(body, dict) or body.get("jsonrpc") != "2.0":
                raise ValueError("MCP response is not a JSON-RPC 2.0 envelope")
            response_id = body.get("id")
            if (type(response_id) is not int or response_id not in range(1, 6)
                    or response_id in responses
                    or ("result" in body) == ("error" in body)):
                raise ValueError("MCP response has an invalid/duplicate id or result/error envelope")
            responses[response_id] = body
        if set(responses) != set(range(1, 6)):
            raise ValueError("MCP did not respond to every request")
        for response_id in range(1, 5):
            body = responses[response_id]
            if "error" in body or not isinstance(body["result"], dict) or body["result"].get("isError"):
                raise ValueError(f"MCP request {response_id} failed")
        negotiated = responses[1]["result"]
        capabilities = negotiated.get("capabilities")
        if (negotiated.get("protocolVersion") != initialize["params"]["protocolVersion"]
                or not isinstance(capabilities, dict)
                or not isinstance(capabilities.get("tools"), dict)):
            raise ValueError("MCP initialize did not negotiate the supported protocol and tools capability")
        tool_names = {tool["name"] for tool in responses[2]["result"]["tools"]}
        if "orbit_task_show" not in tool_names:
            raise ValueError("tools/list omitted orbit_task_show")
        task_payload = responses[4]["result"].get("structuredContent")
        if (not isinstance(task_payload, dict) or task_payload.get("id") != task_id
                or task_payload.get("title") != "QA behavioral fixture"
                or task_payload.get("acceptance_criteria") != ["fixture round trip"]):
            raise ValueError("MCP task.show did not return the bound task payload")
        refusal = responses[5]
        if "error" in refusal:
            error = refusal["error"]
            if (not isinstance(error, dict) or type(error.get("code")) is not int
                    or not isinstance(error.get("message"), str) or not error["message"]):
                raise ValueError("MCP cross-workspace response is not an RPC refusal")
        else:
            refusal_payload = refusal["result"].get("structuredContent")
            if (refusal["result"].get("isError") is not True
                    or not isinstance(refusal_payload, dict)
                    or not isinstance(refusal_payload.get("code"), str) or not refusal_payload["code"]
                    or not isinstance(refusal_payload.get("message"), str) or not refusal_payload["message"]):
                raise ValueError("MCP cross-workspace task.show was not a structured refusal")
        workspace_names = {item.get("name") for item in responses[3]["result"]["structuredContent"]["workspaces"]}
        if "qa-primary" not in workspace_names:
            raise ValueError("MCP workspace.list omitted the bound workspace")
    except (AttributeError, KeyError, TypeError, ValueError, json.JSONDecodeError) as error:
        failure = str(error)
    add_result(results, "mcp-wire-boundary", finalize_result(mcp_evidence,
        ["initialize-negotiates-jsonrpc", "tools-list-is-structured", "workspace-list-returns-bound-checkout",
         "task-show-round-trips-over-mcp", "cross-workspace-mcp-read-refused"], candidate_id, failure))

    add_result(results, "dashboard-api-boundary",
               dashboard_api_boundary(orbit_bin, root, work, env, task_id, candidate_id))
    return results, None


# The dashboard builtin's client. It runs as one supervised command, so the
# server, any descendant and both output pipes get the same bounded wait,
# group sweep and descendant settlement as every other command (run()). The
# server inherits the command's output; the responses come back on one
# marked line.
_DASHBOARD_PROBE = r"""import json, subprocess, sys, time, urllib.request
orbit, root, port, ready_seconds = sys.argv[1:5]
base = f"http://127.0.0.1:{port}"
web = subprocess.Popen([orbit, "--root", root, "web", "serve", "--host", "127.0.0.1",
                        "--port", port, "--no-open"], stdin=subprocess.DEVNULL)
answer = None
try:
    deadline = time.monotonic() + float(ready_seconds)
    while answer is None and web.poll() is None and time.monotonic() < deadline:
        try:
            with urllib.request.urlopen(base + "/healthz", timeout=1) as reply:
                health = {"status": reply.status, "body": reply.read().decode()}
            workspaces = json.loads(urllib.request.urlopen(base + "/api/workspaces", timeout=1).read())
            tasks = json.loads(urllib.request.urlopen(base + "/api/tasks", timeout=1).read())
            answer = {"health": health, "workspaces": workspaces, "tasks": tasks}
        except (OSError, ValueError):
            time.sleep(.1)
finally:
    web.terminate()
    try:
        web.wait(timeout=5)
    except subprocess.TimeoutExpired:
        web.kill()
        web.wait(timeout=5)
print("qa-dashboard-responses: " + json.dumps(answer), flush=True)
raise SystemExit(0 if answer is not None else 1)
"""
_DASHBOARD_READY_SECONDS = 20


def check_dashboard_answer(answer, work, task_id, home=None):
    """Judge each dashboard response against its own contract.

    Readiness is a 200 whose body is exactly `ok`. The workspace listing is an
    array of rows and one row's `root` is the bound checkout, as the server
    renders it (home-abbreviated to `~`). The task listing is an envelope whose
    `items` holds a row with the persisted task ID. An identifier that appears
    only in some other field earns nothing."""
    health = answer.get("health")
    if not isinstance(health, dict) or health.get("status") != 200 or health.get("body") != "ok":
        raise ValueError("dashboard /healthz is not a 200 ready response")
    accepted = {str(work)}
    if home:
        home_path = Path(home).resolve()
        if work == home_path:
            accepted.add("~")
        elif home_path in work.parents:
            accepted.add(f"~/{work.relative_to(home_path)}")
    workspaces = answer.get("workspaces")
    if (not isinstance(workspaces, list)
            or not any(isinstance(row, dict) and row.get("root") in accepted for row in workspaces)):
        raise ValueError("workspace API has no row rooted at the bound checkout")
    tasks = answer.get("tasks")
    items = tasks.get("items") if isinstance(tasks, dict) else None
    if (not isinstance(items, list)
            or not any(isinstance(row, dict) and row.get("id") == task_id for row in items)):
        raise ValueError("task API has no row for the persisted task")


def dashboard_api_boundary(orbit_bin, root, work, env, task_id, candidate_id, *, port=None):
    """Serve the candidate dashboard and read its health, workspace and task APIs.

    Returns the dashboard-api-boundary row. Teardown is the shared bounded
    supervision: a server or descendant that keeps an output pipe, survives
    the group sweep or cannot be observed leaves cleanup unverified, and the
    row cannot pass."""
    web_assertions = ["healthz-is-ready", "workspace-api-identifies-bound-checkout",
                      "task-api-reads-persisted-task"]
    if port is None:
        try:
            with socket.socket() as sock:
                sock.bind(("127.0.0.1", 0))
                port = sock.getsockname()[1]
        except OSError as error:
            evidence = {"command": ["bind", "127.0.0.1"], "exit_code": None,
                        "stdout": "", "stderr": str(error), "cleanup_verified": True}
            return finalize_result(evidence, web_assertions, candidate_id, "loopback listener unavailable")
    evidence = observe_local_command(run(
        [sys.executable, "-c", _DASHBOARD_PROBE, orbit_bin, str(root), str(port),
         str(_DASHBOARD_READY_SECONDS)],
        cwd=work, env=env, timeout=_DASHBOARD_READY_SECONDS + 40))
    evidence["requests"] = ["GET", "/healthz", "GET", "/api/workspaces", "GET", "/api/tasks"]
    failure = None
    try:
        marked = [line for line in evidence["stdout"].splitlines()
                  if line.startswith("qa-dashboard-responses: ")]
        answer = json.loads(marked[-1].split(": ", 1)[1]) if marked else None
        if not isinstance(answer, dict):
            raise ValueError("dashboard did not become ready")
        check_dashboard_answer(answer, Path(work).resolve(), task_id, env.get("HOME"))
    except (ValueError, json.JSONDecodeError) as error:
        failure = str(error)
    return finalize_result(evidence, web_assertions, candidate_id, failure)


def validate_hosted_macos_evidence(body, scenario, candidate, repo, *, source_files=None):
    """Check a native certificate's content against candidate files.

    Reads a checkout or an explicit repository-path mount map. This checks
    what the certificate says, never where it came from: producer fields,
    transcripts and source hashes are all writable by whoever wrote the file,
    and a source hash proves content, not execution origin. A certificate
    earns credit only through owner-recorded artifact authority for its exact
    digest (see native_certificate_claim and the readiness adapter)."""
    if body.get("evidence_type") != "orbit-macos-platform" or body.get("platform") != "macos":
        raise ValueError("hosted evidence has the wrong type or platform")
    if candidate.get("status"):
        raise ValueError("hosted evidence requires a clean exact-checkout candidate")
    if body.get("source_revision") != candidate.get("head"):
        raise ValueError("hosted evidence is stale or for a different checkout")
    if body.get("command") != scenario.get("command"):
        raise ValueError("hosted evidence command does not match the required check")
    if body.get("outcome") != "PASS":
        raise ValueError("hosted evidence check failed or was not run")
    if body.get("assertions") != scenario.get("assertions"):
        raise ValueError("hosted evidence assertions are missing or unexpected")

    producer = body.get("producer", {})
    required_producer = ["repository", "run_id", "run_attempt", "workflow_ref", "workflow_sha"]
    if producer.get("system") != "github-actions" or any(not producer.get(key) for key in required_producer):
        raise ValueError("hosted evidence lacks its GitHub Actions producer fields")
    if not str(producer["run_id"]).isdigit() or not str(producer["run_attempt"]).isdigit():
        raise ValueError("hosted evidence has invalid GitHub Actions run identity")
    if ".github/workflows/ci-macos.yml@" not in str(producer["workflow_ref"]):
        raise ValueError("hosted evidence came from the wrong workflow")
    if not re.fullmatch(r"[0-9a-f]{40}", str(producer["workflow_sha"])):
        raise ValueError("hosted evidence has an invalid workflow revision")

    expected_identity = {
        path: hashlib.sha256(
            (source_files[path] if source_files is not None else repo / path).read_bytes()
        ).hexdigest()
        for path in [
            "scripts/ci/check-ci-macos.sh", "scripts/qa/qa-full-sweep-inventory.json",
            "scripts/qa/test-qa-full-sweep.py", ".github/workflows/ci-macos.yml",
        ]
    }
    if body.get("source_identity") != expected_identity:
        raise ValueError("hosted evidence source identity does not match the checkout")
    workflow_path = source_files[".github/workflows/ci-macos.yml"] if source_files is not None else None
    validate_native_execution(body.get("execution", []), repo, candidate["head"],
                              workflow_path=workflow_path)


def native_required_commands(repo, *, workflow_path=None):
    commands = []
    workflow = workflow_path if workflow_path is not None else repo / ".github/workflows/ci-macos.yml"
    for line in workflow.read_text().splitlines():
        if line.lstrip().startswith("#") or "--record-native-command " not in line:
            continue
        tokens = shlex.split(line.split("# check-ci-macos:")[0])
        commands.append(tokens[tokens.index("--record-native-command") + 1:])
    if not commands:
        raise ValueError("macOS workflow has no recorded execution commands")
    return commands


def native_execution_refused(evidence):
    """A native certificate needs verified cleanup.

    Exit 0 stays on the record and is not acceptance by itself. A missing
    cleanup flag is the same refusal as an explicit false.
    """
    return not isinstance(evidence, dict) or evidence.get("cleanup_verified") is not True


def native_shell_status(evidence):
    """Status a native workflow step returns for one retained record.

    Unknown status and unverified cleanup fail the step. A nonzero command
    status is returned unchanged. The record keeps the original exit code
    and output either way.
    """
    code = evidence.get("exit_code")
    if type(code) is not int or (code == 0 and native_execution_refused(evidence)):
        return 1
    return code


def validate_native_execution(records, repo, head, *, workflow_path=None):
    expected = native_required_commands(repo, workflow_path=workflow_path)
    if sorted(json.dumps(row.get("command")) for row in records) != sorted(json.dumps(cmd) for cmd in expected):
        raise ValueError("macOS evidence does not record every exact required execution command")
    for row in records:
        if row.get("source_revision") != head or row.get("exit_code") != 0:
            raise ValueError("macOS execution failed or names a different revision")
        if native_execution_refused(row):
            raise ValueError("macOS execution cleanup was not verified")
        if row.get("source_status") != [] or row.get("source_stable") is not True:
            raise ValueError("macOS execution requires a clean source candidate stable through each command")
        if execution_notices(row):
            raise ValueError("macOS execution self-skipped: " + "; ".join(execution_notices(row)))
        command = row["command"]
        if row.get("executed_command") != native_execution_command(command):
            raise ValueError("macOS evidence does not retain the actual execution arguments")
        validate_cargo_test_evidence(command[command.index("cargo"):], row)


def native_execution_command(command):
    # Wrapper options and delimiters belong to the prefix, not to Cargo or
    # libtest. Normalize only the arguments following the cargo test boundary.
    cargo_args = command.index("cargo") + 2
    prefix = list(command[:cargo_args])
    executed = list(command[cargo_args:])
    if "--list" in executed or "--no-run" in executed:
        raise ValueError("native execution cannot use a listing or compile-only command")
    if "--" not in executed:
        executed.append("--")
    # Interleaved child output has no trustworthy suite ownership. Libtest
    # still retains every success/failure diagnostic with --show-output.
    separator = executed.index("--")
    executed = executed[:separator + 1] + [flag for flag in executed[separator + 1:] if flag != "--nocapture"]
    if "--show-output" not in executed:
        executed.append("--show-output")
    return prefix + executed


def record_native_execution(command, repo, directory):
    """Run one workflow command and retain its actual output for the emitter."""
    if not directory or "cargo" not in command or command[command.index("cargo") + 1] != "test":
        raise ValueError("native execution requires an evidence directory and cargo test command")
    executed = native_execution_command(command)
    source = candidate_source(repo)
    evidence = run(executed, cwd=repo, env=dict(os.environ), timeout=1800)
    evidence["executed_command"] = executed
    evidence["command"] = command
    evidence["source_revision"] = source["head"]
    evidence["source_status"] = source["status"]
    evidence["source_stable"] = candidate_source(repo)["candidate_id"] == source["candidate_id"]
    directory.mkdir(parents=True, exist_ok=True)
    digest = hashlib.sha256(json.dumps(command).encode()).hexdigest()
    with (directory / f"{digest}.json").open("x") as stream:
        json.dump(evidence, stream, indent=2)
    print(evidence.get("stdout", ""), end="")
    print(evidence.get("stderr", ""), end="", file=sys.stderr)
    # SystemExit(None) means shell success. Retain the command's own status in
    # the record, and fail the workflow step when supervision cannot verify
    # cleanup, including when that status is 0.
    return native_shell_status(evidence)


def signal_identity_self_test():
    """Signals reach only the observed incarnation; every identity here is mocked."""
    from unittest import mock

    with tempfile.TemporaryDirectory(prefix="orbit-qa-signal-identity-") as directory:
        temp = Path(directory)
        # Deterministic PID-reuse regression: the incarnation changes
        # between identity observation and signaling. No numeric signal
        # may reach the replacement. An unchanged Linux identity is
        # signalled only through the pidfd bound to that incarnation.
        # Non-Linux has no identity-bound handle: the same fixture sends
        # nothing and reports the signal unsupported, even if pidfd APIs
        # are patched onto the process.
        host_signal = _pidfd_supported()
        fake_pid = 424242
        original_info = {"pid": fake_pid, "ppid": 1, "pgrp": fake_pid, "sid": fake_pid,
                         "starttime": 11, "state": "S", "cwd": str(temp), "cmdline": "worker"}
        replacement_info = {**original_info, "starttime": 22, "cwd": "/unrelated"}

        def sequenced_identity(infos):
            calls = {"count": 0}

            def fake_identity(_pid):
                index = min(calls["count"], len(infos) - 1)
                calls["count"] += 1
                return infos[index]

            return fake_identity

        def assert_direct_identity(label, infos, platform_override, expected, expected_sends):
            sent = []
            killed = []
            patches = [
                mock.patch.dict(globals(), {"_proc_identity": sequenced_identity(infos)}),
                mock.patch.object(os, "pidfd_open", return_value=9999, create=True),
                mock.patch.object(signal, "pidfd_send_signal",
                                  side_effect=lambda fd, sig: sent.append((fd, sig)), create=True),
                mock.patch.object(os, "kill", side_effect=lambda pid, sig: killed.append((pid, sig))),
            ]
            if platform_override is not None:
                patches.append(mock.patch("sys.platform", platform_override))
            started = []
            try:
                for patch in patches:
                    patch.start()
                    started.append(patch)
                confirmed = _signal_confirmed(original_info, signal.SIGTERM)
            finally:
                for patch in reversed(started):
                    patch.stop()
            if confirmed is not expected or killed or len(sent) != expected_sends:
                raise AssertionError(
                    f"{label} identity signal: confirmed={confirmed} killed={killed} sent={sent}")

        assert_direct_identity("replacement", [original_info, replacement_info], None, False, 0)
        assert_direct_identity(
            "unchanged", [original_info, original_info], None, host_signal, 1 if host_signal else 0)
        # Patched pidfd APIs must not make a non-Linux host signal.
        assert_direct_identity(
            "unchanged-unsupported", [original_info, original_info], "darwin", False, 0)

        # Run the embedded supervisor head in a child so its subreaper
        # prctl and signal handlers stay out of this process.
        supervisor_driver = (
            "import json, os, signal, sys\n"
            "mode = sys.argv[1]\n"
            "head = sys.argv[2]\n"
            "sys.argv = ['supervisor', '-1', '-1', '[]']\n"
            "ns = {'__name__': 'qa-supervisor-fixture'}\n"
            "exec(head, ns)\n"
            "original = {'pid': 424242, 'ppid': 1, 'pgrp': 424242, 'sid': 424242,"
            " 'starttime': 11, 'state': 'S', 'cwd': '/root', 'cmdline': 'worker'}\n"
            "replacement = {**original, 'starttime': 22, 'cwd': '/unrelated'}\n"
            "infos = [original, replacement] if mode == 'replacement' else [original, original]\n"
            "calls = {'count': 0}\n"
            "def fake_identity(_pid):\n"
            "    index = min(calls['count'], len(infos) - 1)\n"
            "    calls['count'] += 1\n"
            "    return infos[index]\n"
            "ns['identity'] = fake_identity\n"
            "sent = []\n"
            "killed = []\n"
            "os.pidfd_open = lambda pid, flags: 9999\n"
            "signal.pidfd_send_signal = lambda fd, sig: sent.append((fd, sig))\n"
            "os.kill = lambda pid, sig: killed.append((pid, sig))\n"
            "if mode == 'unchanged-darwin':\n"
            "    sys.platform = 'darwin'\n"
            "confirmed = ns['signal_confirmed'](original, signal.SIGTERM)\n"
            "print(json.dumps({'confirmed': confirmed, 'killed': killed, 'sent': sent}))\n")
        supervisor_head = _PROCESS_SUPERVISOR.split("def reap(", 1)[0]
        for label, mode, expected, expected_sends in (
                ("replacement", "replacement", False, 0),
                ("unchanged", "unchanged", host_signal, 1 if host_signal else 0),
                ("unchanged-unsupported", "unchanged-darwin", False, 0)):
            completed = subprocess.run(
                [sys.executable, "-c", supervisor_driver, mode, supervisor_head],
                capture_output=True, text=True, timeout=10)
            if completed.returncode != 0:
                raise AssertionError(f"supervisor {label} driver failed: {completed.stderr}")
            observed = json.loads(completed.stdout.strip().splitlines()[-1])
            if (observed.get("confirmed") is not expected or observed.get("killed")
                    or len(observed.get("sent") or []) != expected_sends):
                raise AssertionError(f"supervisor {label} identity signal: {observed}")

        settle_killed = []
        settle_sent = []
        with (mock.patch.dict(globals(), {
                "_proc_identity": sequenced_identity([original_info, replacement_info]),
                "_proc_snapshot": lambda: {fake_pid: original_info}}),
              mock.patch.object(os, "pidfd_open", return_value=9999, create=True),
              mock.patch.object(signal, "pidfd_send_signal",
                                side_effect=lambda fd, sig: settle_sent.append((fd, sig)), create=True),
              mock.patch.object(os, "kill", side_effect=lambda pid, sig: settle_killed.append((pid, sig)))):
            identity_settlement = settle_detached_workers_under(temp, deadline_s=0.2, kill_grace_s=0.2)
        identity_workers = identity_settlement.get("workers") or []
        if (settle_killed or settle_sent or len(identity_workers) != 1
                or identity_workers[0].get("starttime") != 11
                or identity_workers[0].get("exited") is not True):
            raise AssertionError(
                f"replacement incarnation was signalled or misrecorded: "
                f"killed={settle_killed} sent={settle_sent} settlement={identity_settlement}")

        def assert_unchanged_settlement(case_name, platform_override, supported):
            sent = []
            killed = []
            patches = [
                mock.patch.dict(globals(), {
                    "_proc_identity": sequenced_identity([original_info, original_info]),
                    "_proc_snapshot": lambda: {fake_pid: original_info},
                }),
                mock.patch.object(os, "pidfd_open", return_value=9999, create=True),
                mock.patch.object(signal, "pidfd_send_signal",
                                  side_effect=lambda fd, sig: sent.append((fd, sig)), create=True),
                mock.patch.object(os, "kill",
                                  side_effect=lambda pid, sig: killed.append((pid, sig))),
            ]
            if platform_override is not None:
                patches.append(mock.patch("sys.platform", platform_override))
            started = []
            try:
                for patch in patches:
                    patch.start()
                    started.append(patch)
                settlement = settle_detached_workers_under(
                    temp, deadline_s=0.2, kill_grace_s=0.2)
            finally:
                for patch in reversed(started):
                    patch.stop()
            workers = settlement.get("workers") or []
            available = settlement.get("identity_signal_available")
            exited = bool(workers) and workers[0].get("exited") is True
            if supported:
                honest = (
                    available is True and sent and not killed and not exited
                    and len(workers) == 1 and workers[0].get("starttime") == 11
                    and all(item[0] == 9999 for item in sent))
            else:
                honest = (
                    available is False and not sent and not killed and not exited
                    and len(workers) == 1 and workers[0].get("starttime") == 11)
            if not honest:
                raise AssertionError(
                    f"{case_name} identity settlement: available={available} "
                    f"killed={killed} sent={sent} workers={workers}")

        assert_unchanged_settlement(
            "settle-signal-identity-unchanged", None, host_signal)
        assert_unchanged_settlement(
            "settle-signal-identity-unchanged-unsupported", "darwin", False)


def process_self_test():
    from unittest import mock

    with tempfile.TemporaryDirectory(prefix="orbit-qa-process-self-test-") as directory:
        temp = Path(directory)
        env = isolated_environment(temp)
        success = run([sys.executable, "-c", "import sys; print('done'); sys.stderr.write('diagnostic')"],
                      cwd=temp, env=env)
        if success["exit_code"] != 0 or success["stdout"] != "done\n" or success["stderr"] != "diagnostic":
            raise AssertionError(f"supervised success lost output/status: {success}")
        failed = run([sys.executable, "-c", "raise SystemExit(7)"], cwd=temp, env=env)
        if failed["exit_code"] != 7 or failed["outcome"] != "FAIL":
            raise AssertionError("supervised failure was reported as success")
        lost = run([sys.executable, "-c",
                    "import os,signal,time; os.kill(os.getppid(),signal.SIGKILL); time.sleep(10)"],
                   cwd=temp, env=env, timeout=3)
        if lost["outcome"] != "FAIL" or lost["exit_code"] is not None:
            raise AssertionError("lost supervisor was reported as success")
        missing = run([str(temp / "missing-command")], cwd=temp, env=env)
        if missing["outcome"] != "FAIL" or not missing["stderr"]:
            raise AssertionError("failed command start was reported as success")
        stdin = run([sys.executable, "-c", "import sys; print(sys.stdin.read())"],
                    cwd=temp, env=env, input_text="wire input")
        if stdin["stdout"] != "wire input\n":
            raise AssertionError("supervisor did not preserve command stdin")
        blocked_input = run([sys.executable, "-c", "import time; time.sleep(10)"],
                            cwd=temp, env=env, input_text="x" * 2_000_000, timeout=.2)
        if blocked_input["exit_code"] is not None or blocked_input["outcome"] != "FAIL":
            raise AssertionError("blocked stdin escaped the command timeout")
        large = run([sys.executable, "-c",
                     "import sys; sys.stdout.write('界'*700000+'終'); sys.stderr.write('e'*2000000)"],
                    cwd=temp, env=env)
        if (large["exit_code"] != 0 or not large["output_truncated"]
                or not large["stdout"].endswith("終") or len(large["stderr"]) != _OUTPUT_LIMIT
                or len(large["stdout"]) > _OUTPUT_LIMIT):
            raise AssertionError("streamed output was not bounded or lost its Unicode tail")
        marker = temp / "grandchild-survived"
        child = "import time; from pathlib import Path; time.sleep(2); Path(" + repr(str(marker)) + ").write_text('survived')"
        parent = "import subprocess,sys,time; subprocess.Popen([sys.executable,'-c'," + repr(child) + "]); print('spawned',flush=True); time.sleep(20)"
        timed_out = run([sys.executable, "-c", parent], cwd=temp, env=env, timeout=1)
        if timed_out["exit_code"] is not None or timed_out["outcome"] != "FAIL" or "spawned" not in timed_out["stdout"]:
            raise AssertionError("timeout cleanup fixture did not start or was reported as success")
        # A clean parent exit must sweep inherited-pipe descendants too.
        completed_parent = parent.replace("time.sleep(20)", "raise SystemExit(0)")
        clean = run([sys.executable, "-c", completed_parent], cwd=temp, env=env, timeout=3)
        if clean["exit_code"] != 0:
            raise AssertionError("clean parent with pipe-inheriting descendant did not complete")
        with mock.patch("os.killpg", side_effect=PermissionError("fixture signal refusal")):
            refused = run([sys.executable, "-c", parent], cwd=temp, env=env, timeout=.5)
        if refused["outcome"] != "FAIL" or refused["cleanup_verified"]:
            raise AssertionError("refused group cleanup was reported as verified or successful")
        original_wait = subprocess.Popen.wait
        waits = []

        def expired_first_reap(process, timeout=None):
            waits.append(timeout)
            if len(waits) == 1:
                raise subprocess.TimeoutExpired(process.args, timeout)
            return original_wait(process, timeout=timeout)

        with (mock.patch.object(subprocess.Popen, "wait", expired_first_reap),
              mock.patch.object(subprocess.Popen, "kill", side_effect=PermissionError("fixture direct kill refusal"))):
            expired = run([sys.executable, "-c", "print('complete')"], cwd=temp, env=env)
        if (expired["outcome"] != "FAIL" or expired["cleanup_verified"]
                or any(value is None for value in waits) or "supervisor direct kill failed" not in expired["stderr"]):
            raise AssertionError("reap deadline did not retain a bounded, unverified failure")
        time.sleep(2.1)
        if marker.exists():
            raise AssertionError("supervised command left a grandchild after timeout or clean exit")

        started = temp / "owner-started"
        crashed_marker = temp / "owner-crash-grandchild"
        crash_child = "from pathlib import Path; import time; Path(" + repr(str(started)) + ").write_text('started'); time.sleep(2); Path(" + repr(str(crashed_marker)) + ").write_text('survived')"
        crash_parent = "import subprocess,sys,time; subprocess.Popen([sys.executable,'-c'," + repr(crash_child) + "]); time.sleep(20)"
        launcher = ("import importlib.util; from pathlib import Path; "
                    "s=importlib.util.spec_from_file_location('qa'," + repr(str(Path(__file__).resolve())) + "); "
                    "q=importlib.util.module_from_spec(s); s.loader.exec_module(q); "
                    "q.run([" + repr(sys.executable) + ",'-c'," + repr(crash_parent) + "],cwd=Path(" + repr(str(temp)) + "),env=q.isolated_environment(Path(" + repr(str(temp)) + ")),timeout=20)")
        owner = subprocess.Popen([sys.executable, "-c", launcher], env=env,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 5
            while not started.exists() and owner.poll() is None and time.monotonic() < deadline:
                time.sleep(.02)
            if not started.exists():
                raise AssertionError("owner-crash fixture did not start")
            owner.kill()
            owner.wait(timeout=5)
            time.sleep(2.1)
            if crashed_marker.exists():
                raise AssertionError("QA owner's death left a command running")
        finally:
            if owner.poll() is None:
                owner.kill()
                owner.wait(timeout=5)

        # The submitting fixture is this held setsid worker. Exit is the process
        # identity disappearing; the short sleeps below only yield the scheduler.
        ownership_cases = []

        def marker_values(path):
            values = {}
            if path.exists():
                for line in path.read_text().splitlines():
                    if "=" in line:
                        key, value = line.split("=", 1)
                        values[key] = value
            return values

        def release_fifo(path):
            deadline = time.monotonic() + 5
            while True:
                try:
                    descriptor = os.open(path, os.O_WRONLY | os.O_NONBLOCK)
                except OSError as error:
                    if error.errno == errno.ENXIO and time.monotonic() < deadline:
                        time.sleep(0.02)
                        continue
                    raise
                try:
                    os.write(descriptor, b"x")
                finally:
                    os.close(descriptor)
                return

        def wait_until(predicate, limit_s, failure):
            deadline = time.monotonic() + limit_s
            while time.monotonic() < deadline:
                if predicate():
                    return
                time.sleep(0.02)
            raise AssertionError(failure)

        try:
            complete_root = Path(env["TMPDIR"]) / "complete-root"
            complete_root.mkdir()
            complete_ready = Path(env["TMPDIR"]) / "complete-ready"
            complete = run([sys.executable, "-c", _HELD_WORKER, str(complete_root),
                            str(Path(env["TMPDIR"]) / "complete-release"), str(complete_ready),
                            "complete"], cwd=temp, env=env, timeout=15)
            complete_marker = marker_values(complete_ready)
            complete_pid = int(complete_marker["pid"])
            complete_info = _proc_identity(complete_pid)
            complete_workers = [worker for worker in complete.get("detached_workers") or []
                                if worker.get("pid") == complete_pid]
            if (complete["exit_code"] != 0 or not complete["cleanup_verified"]
                    or complete_marker.get("fixture") != "qa-held-worker"
                    or complete_marker.get("root_held") != "1"
                    or complete_marker.get("mode") != "complete"
                    or (complete_info is not None and "qa-held-worker" in complete_info.get("cmdline", ""))
                    or len(complete_workers) > 1
                    or any(worker.get("exited") is not True for worker in complete_workers)):
                raise AssertionError(
                    f"completion did not keep the root through worker exit: {complete_marker} {complete}")
            if sys.platform.startswith("linux") and complete.get("subreaper") is not True:
                raise AssertionError(f"Linux supervisor did not become a subreaper: {complete}")
            ownership_cases.append({"name": "completion", "pid": complete_pid,
                                    "cwd": complete_marker.get("cwd"), "root": str(complete_root),
                                    "root_held": True, "exited": True,
                                    "cleanup_verified": complete["cleanup_verified"],
                                    "subreaper": complete.get("subreaper"),
                                    "detached_workers": complete_workers})

            ignore_script = (
                "import os, signal, sys\n"
                "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
                "open(sys.argv[2], 'w').write("
                "'fixture=qa-held-worker\\npid=%s\\nwaiting=1\\nmode=ignore-term\\n' % os.getpid())\n"
                "while True:\n"
                "    signal.pause()\n")

            if _pidfd_supported():
                hold_root = Path(env["TMPDIR"]) / "cancel-hold-root"
                hold_root.mkdir()
                hold_ready = Path(env["TMPDIR"]) / "cancel-hold-ready"
                hold_release = Path(env["TMPDIR"]) / "cancel-hold-release"
                os.mkfifo(hold_release)
                hold_box = {}

                def run_hold():
                    hold_box["evidence"] = run(
                        [sys.executable, "-c", _HELD_WORKER, str(hold_root), str(hold_release),
                         str(hold_ready), "cancel-hold"], cwd=temp, env=env, timeout=15)

                hold_thread = threading.Thread(target=run_hold)
                hold_thread.start()
                try:
                    wait_until(lambda: marker_values(hold_ready).get("root_held") == "1", 8,
                               "cancellation did not retain the worker and root")
                    hold_marker = marker_values(hold_ready)
                    hold_pid = int(hold_marker["pid"])
                    hold_info = _proc_identity(hold_pid)
                    if (not hold_thread.is_alive() or hold_info is None or hold_info.get("state") == "Z"
                            or not hold_root.exists() or hold_info.get("pgrp") != hold_pid
                            or "qa-held-worker" not in hold_info.get("cmdline", "")
                            or not _cwd_under(hold_info.get("cwd"), hold_root)):
                        raise AssertionError(
                            f"held worker was not alive inside the root: {hold_marker} {hold_info}")
                    observed_hold = {"pid": hold_pid, "pgid": hold_info.get("pgrp"),
                                     "sid": hold_info.get("sid"), "ppid": hold_info.get("ppid"),
                                     "cwd": hold_info.get("cwd"), "cmdline": hold_info.get("cmdline"),
                                     "starttime": hold_info.get("starttime"),
                                     "root_held_while_alive": True, "root": str(hold_root)}
                    release_fifo(hold_release)
                    hold_thread.join(timeout=12)
                    if hold_thread.is_alive():
                        raise AssertionError("cancellation did not finish after the worker was released")
                    hold_evidence = hold_box.get("evidence") or {}
                    matched = [worker for worker in hold_evidence.get("detached_workers") or []
                               if worker.get("pid") == hold_pid
                               and worker.get("starttime") == hold_info["starttime"]]
                    if (hold_evidence.get("exit_code") != 0 or not hold_evidence.get("cleanup_verified")
                            or _proc_alive(hold_pid, hold_info["starttime"]) or len(matched) != 1
                            or matched[0].get("exited") is not True or matched[0].get("pgid") != hold_pid
                            or "qa-held-worker" not in matched[0].get("cmdline", "")):
                        raise AssertionError(
                            f"cancellation did not record the worker exit: {hold_evidence}")
                    if sys.platform.startswith("linux") and hold_evidence.get("subreaper") is not True:
                        raise AssertionError("cancellation supervisor was not a subreaper")
                    ownership_cases.append({"name": "cancellation", "observed_alive": observed_hold,
                                            "exited": True, "cleanup_verified": True,
                                            "record": matched[0], "root": str(hold_root)})
                finally:
                    if hold_thread.is_alive():
                        try:
                            release_fifo(hold_release)
                        except OSError:
                            pass
                        hold_thread.join(timeout=12)

                unwind_root = Path(env["TMPDIR"]) / "unwind-root"
                unwind_root.mkdir()
                unwind_ready = Path(env["TMPDIR"]) / "unwind-ready"
                unwind_observed = {}
                real_select = select.select
                raised = {"done": False}

                def mocked_select(read_fds, write_fds, except_fds, timeout=None):
                    if not raised["done"]:
                        def ready_waiting():
                            values = marker_values(unwind_ready)
                            if values.get("waiting") == "1" and values.get("pid"):
                                unwind_observed["marker"] = values
                                return True
                            return False
                        # The predicate returns as soon as the worker reports ready. The
                        # launcher stays alive in "cancel-parent-live" mode, so the
                        # waiting marker remains until this interrupt instead of being
                        # overwritten by the supervisor's reap within the poll interval.
                        wait_until(ready_waiting, 60, "unwind worker did not become ready")
                        unwind_observed["info"] = _proc_identity(int(unwind_observed["marker"]["pid"]))
                        raised["done"] = True
                        raise KeyboardInterrupt
                    return real_select(read_fds, write_fds, except_fds, timeout)

                unwind_raised = False
                try:
                    with mock.patch("select.select", side_effect=mocked_select):
                        run([sys.executable, "-c", _HELD_WORKER, str(unwind_root),
                             str(Path(env["TMPDIR"]) / "unwind-release"), str(unwind_ready),
                             "cancel-parent-live"],
                            cwd=temp, env=env, timeout=15)
                except KeyboardInterrupt:
                    unwind_raised = True
                unwind_marker = marker_values(unwind_ready)
                unwind_info = unwind_observed.get("info")
                if (not unwind_raised or unwind_marker.get("root_held") != "1" or not unwind_root.exists()
                        or unwind_info is None
                        or _proc_alive(int(unwind_marker["pid"]), unwind_info["starttime"])):
                    raise AssertionError(
                        f"unwind left the worker or dropped the root: {unwind_marker} {unwind_info}")
                ownership_cases.append({"name": "unwind", "pid": int(unwind_marker["pid"]),
                                        "pgid": unwind_info.get("pgrp"), "sid": unwind_info.get("sid"),
                                        "cwd": unwind_info.get("cwd"), "cmdline": unwind_info.get("cmdline"),
                                        "starttime": unwind_info.get("starttime"), "root": str(unwind_root),
                                        "root_held": True, "exited": True})

                death_root = Path(env["TMPDIR"]) / "owner-death-root"
                death_root.mkdir()
                death_ready = Path(env["TMPDIR"]) / "owner-death-ready"
                death_release = Path(env["TMPDIR"]) / "owner-death-release"
                launcher = ("import importlib.util; from pathlib import Path; "
                            "s=importlib.util.spec_from_file_location('qa',"
                            + repr(str(Path(__file__).resolve())) + "); "
                            "q=importlib.util.module_from_spec(s); s.loader.exec_module(q); "
                            "q.run([" + repr(sys.executable) + ",'-c',q._HELD_WORKER,"
                            + repr(str(death_root)) + "," + repr(str(death_release)) + ","
                            + repr(str(death_ready)) + ",'cancel-parent-live'],cwd=Path(" + repr(str(temp))
                            + "),env=q.isolated_environment(Path(" + repr(str(temp)) + ")),timeout=20)")
                death_owner = subprocess.Popen([sys.executable, "-c", launcher], env=env,
                                               stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                death_info = {}
                try:
                    def death_started():
                        if death_owner.poll() is not None:
                            return False
                        values = marker_values(death_ready)
                        if values.get("waiting") != "1":
                            return False
                        info = _proc_identity(int(values["pid"]))
                        if info is None or info.get("state") == "Z":
                            return False
                        death_info["info"] = info
                        return True
                    try:
                        wait_until(death_started, 8, "owner-death worker did not start")
                    except AssertionError:
                        output, errors = death_owner.communicate(timeout=2)
                        raise AssertionError(
                            f"owner-death worker did not start: {output!r} {errors!r}") from None
                    death_owner.kill()
                    death_owner.wait(timeout=5)
                    wait_until(lambda: marker_values(death_ready).get("root_held") == "1"
                               and not _proc_alive(death_info["info"]["pid"], death_info["info"]["starttime"]),
                               8, "owner death left the detached worker running")
                    if not death_root.exists():
                        raise AssertionError("owner death removed the worker root before exit was observed")
                    ownership_cases.append({"name": "owner-death", "pid": death_info["info"]["pid"],
                                            "pgid": death_info["info"].get("pgrp"),
                                            "sid": death_info["info"].get("sid"),
                                            "cwd": death_info["info"].get("cwd"),
                                            "cmdline": death_info["info"].get("cmdline"),
                                            "starttime": death_info["info"].get("starttime"),
                                            "root": str(death_root), "root_held": True, "exited": True})
                finally:
                    if death_owner.poll() is None:
                        death_owner.kill()
                        death_owner.wait(timeout=5)

                settle_root = Path(env["TMPDIR"]) / "settle-root"
                settle_root.mkdir()
                settle_ready = Path(env["TMPDIR"]) / "settle-ready"
                settle_release = Path(env["TMPDIR"]) / "settle-release"
                os.mkfifo(settle_release)
                settle_script = r"""# qa-held-worker
import os, signal, sys
root, release, ready = sys.argv[1:4]
def finish(_signum, _frame):
    open(ready, "w").write(
        "fixture=qa-held-worker\npid=%s\nroot_held=%s\ncwd=%s\nmode=settle\n"
        % (os.getpid(), int(os.path.isdir(root)), os.getcwd()))
    fd = os.open(release, os.O_RDONLY)
    os.read(fd, 1)
    os.close(fd)
    raise SystemExit(0)
signal.signal(signal.SIGTERM, finish)
open(ready, "w").write("fixture=qa-held-worker\npid=%s\nwaiting=1\nmode=settle\n" % os.getpid())
while True:
    signal.pause()
"""
                settle_proc = subprocess.Popen(
                    [sys.executable, "-c", settle_script, str(settle_root), str(settle_release),
                     str(settle_ready)],
                    cwd=settle_root, start_new_session=True, stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                settle_box = {}
                try:
                    wait_until(lambda: marker_values(settle_ready).get("waiting") == "1", 5,
                               "direct settle worker did not start")

                    def run_settle():
                        settle_box["settlement"] = settle_detached_workers_under(settle_root)

                    settle_thread = threading.Thread(target=run_settle)
                    settle_thread.start()
                    try:
                        wait_until(lambda: marker_values(settle_ready).get("root_held") == "1", 8,
                                   "direct settlement did not signal the worker while the root existed")
                        settle_info = _proc_identity(settle_proc.pid)
                        if (not settle_thread.is_alive() or settle_proc.poll() is not None
                                or not settle_root.exists() or settle_info is None
                                or settle_info.get("state") == "Z" or settle_info.get("pgrp") != settle_proc.pid
                                or "qa-held-worker" not in settle_info.get("cmdline", "")):
                            raise AssertionError(
                                f"direct settle worker was not held alive: {settle_info}")
                        release_fifo(settle_release)
                        settle_thread.join(timeout=8)
                        if settle_thread.is_alive():
                            raise AssertionError("direct settlement did not observe worker exit")
                        settle_workers = (settle_box.get("settlement") or {}).get("workers") or []
                        if (len(settle_workers) != 1 or settle_workers[0].get("pid") != settle_proc.pid
                                or settle_workers[0].get("exited") is not True):
                            raise AssertionError(f"direct settlement record: {settle_workers}")
                        settle_proc.wait(timeout=5)
                        if _proc_alive(settle_proc.pid, settle_info["starttime"]):
                            raise AssertionError("direct settle worker still alive")
                        ownership_cases.append({"name": "scratch-root-settlement",
                                                "pid": settle_proc.pid, "pgid": settle_info.get("pgrp"),
                                                "sid": settle_info.get("sid"), "cwd": settle_info.get("cwd"),
                                                "cmdline": settle_info.get("cmdline"),
                                                "starttime": settle_info.get("starttime"),
                                                "root": str(settle_root), "root_held_while_alive": True,
                                                "exited": True, "record": settle_workers[0]})
                    finally:
                        if settle_thread.is_alive():
                            try:
                                release_fifo(settle_release)
                            except OSError:
                                pass
                            settle_thread.join(timeout=8)
                finally:
                    if settle_proc.poll() is None:
                        try:
                            os.kill(settle_proc.pid, signal.SIGKILL)
                        except OSError:
                            pass
                        settle_proc.wait(timeout=5)

                # A SIGTERM-ignoring setsid worker must be observed actually
                # exited (identity gone at return, with no intervening sleep)
                # before settle returns, on both the direct settlement path
                # and the supervisor reap path.
                ignore_root = Path(env["TMPDIR"]) / "settle-ignore-term-root"
                ignore_root.mkdir()
                ignore_ready = Path(env["TMPDIR"]) / "settle-ignore-term-ready"
                ignore_proc = subprocess.Popen(
                    [sys.executable, "-c", ignore_script, str(ignore_root), str(ignore_ready)],
                    cwd=ignore_root, start_new_session=True, stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                try:
                    wait_until(lambda: marker_values(ignore_ready).get("waiting") == "1", 5,
                               "SIGTERM-ignoring settle worker did not start")
                    ignore_info = _proc_identity(ignore_proc.pid)
                    if ignore_info is None or ignore_info.get("pgrp") != ignore_proc.pid:
                        raise AssertionError(f"SIGTERM-ignoring settle worker not setsid: {ignore_info}")
                    ignore_settlement = settle_detached_workers_under(
                        ignore_root, deadline_s=1, kill_grace_s=5)
                    if _proc_alive(ignore_proc.pid, ignore_info["starttime"]):
                        raise AssertionError("settle returned before SIGKILLed worker exited")
                    ignore_workers = ignore_settlement.get("workers") or []
                    if (len(ignore_workers) != 1 or ignore_workers[0].get("pid") != ignore_proc.pid
                            or ignore_workers[0].get("exited") is not True):
                        raise AssertionError(f"SIGTERM-ignoring settle record: {ignore_workers}")
                    ignore_proc.wait(timeout=5)
                    ownership_cases.append({"name": "settle-ignore-term",
                                            "pid": ignore_proc.pid, "pgid": ignore_info.get("pgrp"),
                                            "sid": ignore_info.get("sid"), "cwd": ignore_info.get("cwd"),
                                            "cmdline": ignore_info.get("cmdline"),
                                            "starttime": ignore_info.get("starttime"),
                                            "root": str(ignore_root), "exited": True,
                                            "record": ignore_workers[0]})
                finally:
                    if ignore_proc.poll() is None:
                        try:
                            os.kill(ignore_proc.pid, signal.SIGKILL)
                        except OSError:
                            pass
                        ignore_proc.wait(timeout=5)

            else:
                # Production refuses identity-bound signals on this host. A live
                # setsid worker is discovered, not signalled, and stays not exited.
                unsupported_root = Path(env["TMPDIR"]) / "unsupported-signal-root"
                unsupported_root.mkdir()
                unsupported_ready = Path(env["TMPDIR"]) / "unsupported-signal-ready"
                unsupported_proc = subprocess.Popen(
                    [sys.executable, "-c", ignore_script, str(unsupported_root), str(unsupported_ready)],
                    cwd=unsupported_root, start_new_session=True, stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                try:
                    wait_until(lambda: marker_values(unsupported_ready).get("waiting") == "1", 5,
                               "unsupported-signal worker did not start")
                    unsupported_info = _proc_identity(unsupported_proc.pid)
                    if (unsupported_info is None
                            or unsupported_info.get("pgrp") != unsupported_proc.pid
                            or "qa-held-worker" not in unsupported_info.get("cmdline", "")):
                        raise AssertionError(
                            f"non-Linux discovery did not see the held worker: {unsupported_info}")
                    unsupported_settlement = settle_detached_workers_under(
                        unsupported_root, deadline_s=0.3, kill_grace_s=0.3)
                    unsupported_workers = unsupported_settlement.get("workers") or []
                    if (unsupported_settlement.get("identity_signal_available") is not False
                            or unsupported_proc.poll() is not None
                            or len(unsupported_workers) != 1
                            or unsupported_workers[0].get("pid") != unsupported_proc.pid
                            or unsupported_workers[0].get("exited") is not False):
                        raise AssertionError(
                            "unsupported identity signaling was not honest: "
                            f"poll={unsupported_proc.poll()} settlement={unsupported_settlement}")
                    ownership_cases.append({
                        "name": "unsupported-identity-settlement",
                        "pid": unsupported_proc.pid, "signaled": False, "exited": False,
                        "identity_signal_available": False,
                        "record": unsupported_workers[0]})
                finally:
                    if unsupported_proc.poll() is None:
                        try:
                            os.kill(unsupported_proc.pid, signal.SIGKILL)
                        except OSError:
                            pass
                        unsupported_proc.wait(timeout=5)

            # An identity that survives the bounded grace stays exited=False.
            stuck_root = Path(env["TMPDIR"]) / "settle-stuck-root"
            stuck_root.mkdir()
            stuck_ready = Path(env["TMPDIR"]) / "settle-stuck-ready"
            stuck_proc = subprocess.Popen(
                [sys.executable, "-c", ignore_script, str(stuck_root), str(stuck_ready)],
                cwd=stuck_root, start_new_session=True, stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                wait_until(lambda: marker_values(stuck_ready).get("waiting") == "1", 5,
                           "stuck settle worker did not start")
                with mock.patch.dict(globals(), {"_proc_state": lambda _pid, _starttime: "alive"}):
                    stuck_settlement = settle_detached_workers_under(
                        stuck_root, deadline_s=0.2, kill_grace_s=0.3)
                stuck_workers = stuck_settlement.get("workers") or []
                if (len(stuck_workers) != 1 or stuck_workers[0].get("pid") != stuck_proc.pid
                        or stuck_workers[0].get("exited") is not False):
                    raise AssertionError(f"surviving worker was not fail-closed: {stuck_workers}")
            finally:
                if stuck_proc.poll() is None:
                    try:
                        os.kill(stuck_proc.pid, signal.SIGKILL)
                    except OSError:
                        pass
                stuck_proc.wait(timeout=5)

            if _pidfd_supported():
                reap_root = Path(env["TMPDIR"]) / "reap-ignore-term-root"
                reap_root.mkdir()
                reap_ready = Path(env["TMPDIR"]) / "reap-ignore-term-ready"
                reap_evidence = run(
                    [sys.executable, "-c", _HELD_WORKER, str(reap_root),
                     str(Path(env["TMPDIR"]) / "reap-ignore-term-release"), str(reap_ready),
                     "ignore-term"], cwd=temp, env=env, timeout=30)
                reap_marker = marker_values(reap_ready)
                reap_pid = int(reap_marker["pid"]) if reap_marker.get("pid") else None
                reap_workers = [worker for worker in reap_evidence.get("detached_workers") or []
                                if worker.get("pid") == reap_pid]
                if (reap_evidence.get("exit_code") != 0 or not reap_evidence.get("cleanup_verified")
                        or reap_marker.get("mode") != "ignore-term" or len(reap_workers) != 1
                        or reap_workers[0].get("exited") is not True
                        or _proc_alive(reap_pid, reap_workers[0].get("starttime"))):
                    raise AssertionError(
                        f"supervisor reap did not observe SIGTERM-ignoring worker exit: {reap_evidence}")
                ownership_cases.append({"name": "reap-ignore-term", "pid": reap_pid,
                                        "root": str(reap_root), "exited": True,
                                        "cleanup_verified": reap_evidence["cleanup_verified"],
                                        "record": reap_workers[0]})
        finally:
            scratch = Path(__file__).resolve().parents[2] / ".orbit" / "tmp"
            scratch.mkdir(parents=True, exist_ok=True)
            (scratch / "detached-worker-ownership.json").write_text(
                json.dumps({"fixture": "qa-held-worker", "cases": ownership_cases}, indent=2) + "\n")


def builtin_init_self_test():
    """Disposable init must skip host preparation; an init failure must halt with a reason."""
    with tempfile.TemporaryDirectory(prefix="orbit-qa-builtin-self-test-") as directory:
        temp = Path(directory)
        repo = temp / "repo"
        repo.mkdir()
        env = isolated_environment(temp)
        log = temp / "argv.log"
        stub = temp / "orbit"
        stub.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\n"
            f"open({str(log)!r}, 'a').write(' '.join(sys.argv[1:]) + '\\n')\n"
            "sys.stderr.write('Linux sandbox preparation does not support this distribution')\n"
            "raise SystemExit(1)\n")
        stub.chmod(0o755)
        results, halt = run_builtins(repo, str(stub), temp, env, "self-test-candidate")
        invocations = log.read_text().splitlines()
        init_lines = [line for line in invocations if " init " in f" {line} "]
        if not init_lines or any("--skip-host-prerequisites" not in line for line in init_lines):
            raise AssertionError(f"disposable init did not skip host preparation: {init_lines}")
        init_results = [row for row in results if row["scenario"] == "isolated-cli-lifecycle"]
        if len(init_results) != 1 or init_results[0]["outcome"] != "FAIL":
            raise AssertionError("failed disposable init was not reported as a single explicit failure")
        if len(results) != 1 or not halt or "global init failed" not in halt:
            raise AssertionError("failed disposable init did not halt with an explanatory reason")
        if any(" workspace " in f" {line} " for line in invocations):
            raise AssertionError("dependent scenarios ran after a failed disposable init")


def npm_pack_shape_self_test(candidate, body):
    """Both `npm pack --json` shapes (npm 11 array, npm 12 name-keyed object) are accepted;
    anything but exactly one correctly named package is refused."""
    row = json.loads(body["pack"]["stdout"])
    row = row[0] if isinstance(row, list) else next(iter(row.values()))
    other = {**row, "name": "@invalid/cli"}
    shapes = {"array": ([row], True), "object": ({row["name"]: row}, True),
              "two-packages": ([row, other], False), "empty": ([], False),
              "object-key-mismatch": ({"@invalid/cli": row}, False),
              "object-two-packages": ({row["name"]: row, other["name"]: other}, False)}
    for shape, (stdout, accepted) in shapes.items():
        variant = json.loads(json.dumps(body))
        variant["pack"]["stdout"] = json.dumps(stdout)
        try:
            validate_npm_evidence(candidate, variant)
        except ValueError:
            if accepted:
                raise AssertionError(f"npm pack {shape} output was refused")
        else:
            if not accepted:
                raise AssertionError(f"npm pack {shape} output earned npm evidence")


def npm_package_self_test():
    """Exercise the inventory command on disposable candidate inputs, never npm publication."""
    repo = Path(__file__).resolve().parents[2]
    scratch = repo / ".orbit/tmp"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="npm-controls-", dir=scratch) as directory:
        temp = Path(directory)
        command = ["./scripts/release/smoke-npm-install.sh", "--local-package-check"]
        cases = ["valid", "malformed-npm", "malformed-server", "malformed-cargo",
                 "npm-drift", "server-drift", "registry-drift", "cargo-drift",
                 "missing-runtime", "excluded-runtime", "identity-drift", "lifecycle-scripts"]
        for case in cases:
            candidate = temp / case
            shutil.copytree(repo / "npm", candidate / "npm")
            for group in ("release", "ci"):
                (candidate / "scripts" / group).mkdir(parents=True)
            for script in ("release/smoke-npm-install.sh", "release/check_npm_package.py",
                           "ci/require-python.sh"):
                shutil.copy2(repo / "scripts" / script, candidate / "scripts" / script)
            for path in ("Cargo.toml", "server.json"):
                shutil.copyfile(repo / path, candidate / path)
            npm_path = candidate / "npm/package.json"
            server_path = candidate / "server.json"
            if case.startswith("malformed-"):
                target = {"npm": npm_path, "server": server_path, "cargo": candidate / "Cargo.toml"}[case.split("-", 1)[1]]
                target.write_text("{broken")
            elif case in ("npm-drift", "identity-drift", "excluded-runtime", "lifecycle-scripts"):
                package = json.loads(npm_path.read_text())
                if case == "npm-drift":
                    package["version"] = "0.0.1"
                elif case == "identity-drift":
                    package["name"] = "@invalid/cli"
                elif case == "excluded-runtime":
                    package["files"].remove("scripts/")
                else:
                    package["scripts"]["prepack"] = "node -e \"require('fs').writeFileSync('lifecycle-ran', 'bad')\""
                npm_path.write_text(json.dumps(package))
            elif case in ("server-drift", "registry-drift"):
                server = json.loads(server_path.read_text())
                target = server if case == "server-drift" else server["packages"][0]
                target["version"] = "0.0.1"
                server_path.write_text(json.dumps(server))
            elif case == "cargo-drift":
                (candidate / "Cargo.toml").write_text('[workspace.package]\nversion = "0.0.1"\n')
            elif case == "missing-runtime":
                (candidate / "npm/bin/orbit.js").rename(candidate / "removed-orbit.js")
            env = isolated_environment(temp / f"env-{case}")
            evidence = run(command, cwd=candidate, env=env)
            failure = None
            assertions = []
            try:
                assertions = validate_npm_result(candidate, command, evidence)
            except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
                failure = str(error)
            result = finalize_result(evidence, assertions, "fixture", failure)
            if case in ("valid", "lifecycle-scripts"):
                if result["outcome"] != "PASS" or len(assertions) != 2:
                    raise AssertionError(f"local candidate package failed: {result}")
                if (candidate / "npm/lifecycle-ran").exists():
                    raise AssertionError("candidate npm packaging executed a lifecycle script")
                # The retained tarball and metadata are independently checked on consumption.
                body = json.loads(evidence["stdout"])
                npm_pack_shape_self_test(candidate, body)
                body["archive"]["sha256"] = "0" * 64
                try:
                    validate_npm_evidence(candidate, body)
                except ValueError:
                    pass
                else:
                    raise AssertionError("altered archive evidence earned npm assertions")
            elif evidence["exit_code"] == 0 or result["outcome"] != "FAIL" or assertions:
                raise AssertionError(f"broken candidate earned npm assertions: {case}: {result}")
        predicate = run(["./scripts/release/smoke-npm-install.sh", "--dry-run-version-assertion"],
                        cwd=temp / "malformed-npm", env=env)
        try:
            validate_npm_result(temp / "malformed-npm",
                                ["./scripts/release/smoke-npm-install.sh", "--dry-run-version-assertion"], predicate)
        except ValueError:
            pass
        else:
            raise AssertionError("constant version self-test certified candidate packaging")
        if predicate["exit_code"] != 0:
            raise AssertionError("narrow version predicate self-test regressed")
        try:
            validate_npm_result(temp / "valid", command, predicate)
        except ValueError:
            pass
        else:
            raise AssertionError("exit-zero predicate output substituted for candidate evidence")


def plugin_install_self_test():
    """The plugin refusal assertion is earned only by exercising a refusal."""
    repo = Path(__file__).resolve().parents[2]
    scratch = repo / ".orbit/tmp"
    scratch.mkdir(parents=True, exist_ok=True)
    command = ["./scripts/plugins/smoke-plugin-install.sh"]
    env = isolated_environment(scratch / "plugin-self-test-env")
    evidence = run(command, cwd=repo, env=env)
    assertions = validate_plugin_result(repo, command, evidence)
    result = finalize_result(evidence, assertions, "fixture")
    if result["outcome"] != "PASS" or assertions != [
            "plugin-installs-from-candidate-assets", "plugin-invalid-install-is-refused"]:
        raise AssertionError(f"valid plugin candidate failed: {result}")
    # Exit-zero output without the refusal exercise earns nothing.
    synthetic = {"exit_code": 0, "stderr": "",
                 "stdout": "Claude Code and Codex scratch installs expose Orbit MCP and skill assets\n"}
    try:
        validate_plugin_result(repo, command, synthetic)
    except ValueError:
        pass
    else:
        raise AssertionError("plugin refusal assertion was earned without a refusal")
    # Refusal-disabled mutation: validators that always succeed must make
    # the copied smoke fail, so it cannot earn the assertion.
    with tempfile.TemporaryDirectory(prefix="plugin-controls-", dir=scratch) as directory:
        candidate = Path(directory) / "candidate"
        (candidate / "scripts/plugins").mkdir(parents=True)
        shutil.copytree(repo / "plugin", candidate / "plugin")
        shutil.copytree(repo / "npm", candidate / "npm")
        (candidate / ".claude-plugin").mkdir()
        (candidate / ".agents/plugins").mkdir(parents=True)
        shutil.copy2(repo / ".claude-plugin/marketplace.json",
                     candidate / ".claude-plugin/marketplace.json")
        shutil.copy2(repo / ".agents/plugins/marketplace.json",
                     candidate / ".agents/plugins/marketplace.json")
        shutil.copy2(repo / "scripts/plugins/smoke-plugin-install.sh",
                     candidate / "scripts/plugins/smoke-plugin-install.sh")
        for name in ("validate-codex-plugin.sh", "validate-agent-plugin.sh",
                     "sync-plugin-skills.sh"):
            stub = candidate / "scripts/plugins" / name
            stub.write_text("#!/usr/bin/env bash\nexit 0\n")
            stub.chmod(0o755)
        mutated = run(command, cwd=candidate, env=env)
        if mutated["exit_code"] == 0:
            raise AssertionError("refusal-disabled plugin smoke still succeeded")
        try:
            validate_plugin_result(candidate, command, mutated)
        except ValueError:
            pass
        else:
            raise AssertionError("refusal-disabled plugin smoke earned assertions")

        # Restore the real validators and skill sync. Suppress only the Agent
        # Plugins validator's cross-manifest parity check in this disposable
        # copy, so a valid semver mismatch reaches the installed Cursor check.
        for name in ("validate-codex-plugin.sh", "validate-agent-plugin.sh",
                     "plugin_validation.py", "sync-plugin-skills.sh"):
            shutil.copy2(repo / "scripts/plugins" / name, candidate / "scripts/plugins" / name)
        skills = candidate / "crates/orbit-core/assets/skills"
        skills.parent.mkdir(parents=True)
        shutil.copytree(repo / "crates/orbit-core/assets/skills", skills)
        validator = candidate / "scripts/plugins/validate-agent-plugin.sh"
        source = validator.read_text()
        parity = "    if len(distinct) > 1:\n"
        if source.count(parity) != 1:
            raise AssertionError("cannot isolate the source validator parity branch")
        validator.write_text(source.replace(parity, "    if False and len(distinct) > 1:\n"))

        matching = run(command, cwd=candidate, env=env)
        validate_plugin_result(candidate, command, matching)
        manifest = candidate / "plugin/plugin.json"
        payload = json.loads(manifest.read_text())
        payload["version"] = "0.0.0" if payload["version"] != "0.0.0" else "0.0.1"
        manifest.write_text(json.dumps(payload))

        def require_cursor_mismatch(evidence):
            if (evidence["exit_code"] == 0
                    or "Cursor: plugin.json version does not match the installed package"
                    not in evidence["stderr"]
                    or "plugin-invalid-install-is-refused: invalid plugin candidate refused"
                    not in evidence["stdout"]):
                raise AssertionError(f"Cursor installed version mismatch not detected: {evidence}")

        require_cursor_mismatch(run(command, cwd=candidate, env=env))

        # Mutation control: without the installed-asset assertion, the same
        # fixture must no longer satisfy the expected mismatch outcome.
        smoke = candidate / "scripts/plugins/smoke-plugin-install.sh"
        source = smoke.read_text()
        assertion = ('if cursor_manifest.get("version") != version:\n'
                     '    raise SystemExit("Cursor: plugin.json version does not match the installed package")\n')
        if source.count(assertion) != 1:
            raise AssertionError("cannot remove the Cursor version assertion for mutation control")
        smoke.write_text(source.replace(assertion, ""))
        without_assertion = run(command, cwd=candidate, env=env)
        if without_assertion["exit_code"] != 0:
            raise AssertionError(f"version assertion mutation failed earlier: {without_assertion}")
        try:
            require_cursor_mismatch(without_assertion)
        except AssertionError:
            pass
        else:
            raise AssertionError("mismatch fixture passed with the Cursor version assertion removed")


def retired_case_self_test():
    """The three reconciled identities stay executable dispositions, and a bad one cannot validate."""
    repo = Path(__file__).resolve().parents[2]
    inventory_path = repo / "scripts/qa/qa-full-sweep-inventory.json"
    if not inventory_path.is_file():
        raise AssertionError("retired-case self-test requires the workspace inventory")
    inventory = json.loads(inventory_path.read_text())
    errors, _surfaces = validate_inventory(repo, inventory)
    if errors:
        raise AssertionError("current inventory failed validation: " + "; ".join(errors))
    expected = {
        "mcp_roundtrip::mcp_task_eligible_is_advertised_read_only_and_answers_over_stdio":
            "verified-equivalent",
        "mcp_roundtrip::upgrade::a_pending_breaking_switch_waits_for_live_processes_to_yield_at_safe_points":
            "verified-equivalent",
        "application::task::tests::final_recovery::shipped_final_recovery_activity_offers_exactly_the_typed_decisions":
            "standards-excluded",
    }
    found = {}
    for scenario in inventory["scenarios"]:
        gaps = scenario.get("coverage_gaps") or {}
        for name in expected:
            if name in gaps:
                raise AssertionError(f"{name} is still an unresolved coverage gap")
        for case in scenario.get("retired_cases") or []:
            found[case["retired"]] = case["disposition"]
            if case["disposition"] == "standards-excluded" and "AGENTS.md" not in case["reason"]:
                raise AssertionError(f"{case['retired']} standards exclusion does not cite AGENTS.md")
            if not case.get("guarantee", "").strip():
                raise AssertionError(f"{case['retired']} has no observable guarantee")
    missing = [name for name, disposition in expected.items() if found.get(name) != disposition]
    if missing:
        raise AssertionError(f"retired identities are not disposed as required: {missing}")

    def mutate(edit):
        broken = json.loads(json.dumps(inventory))
        edit(broken)
        observed, _surfaces = validate_inventory(repo, broken)
        return observed

    def scenario(broken, identifier):
        return next(item for item in broken["scenarios"] if item["id"] == identifier)

    def retired(broken, identifier, name):
        return next(case for case in scenario(broken, identifier)["retired_cases"] if case["retired"] == name)

    def expect(errors, phrase):
        if not any(phrase in error for error in errors):
            raise AssertionError(f"expected {phrase!r} in {errors}")

    eligible = "mcp_roundtrip::mcp_task_eligible_is_advertised_read_only_and_answers_over_stdio"
    switch = "mcp_roundtrip::upgrade::a_pending_breaking_switch_waits_for_live_processes_to_yield_at_safe_points"
    activity = "application::task::tests::final_recovery::shipped_final_recovery_activity_offers_exactly_the_typed_decisions"

    expect(mutate(lambda body: retired(body, "mcp-process-boundary", eligible).update(disposition="wontfix")),
           "invalid disposition")

    def overlap(body):
        case = retired(body, "mcp-process-boundary", eligible)
        scenario(body, "mcp-process-boundary")["coverage_gaps"] = {case["retired"]: "still required"}

    expect(mutate(overlap), "unresolved coverage gap")

    def reselect(body):
        case = retired(body, "mcp-process-boundary", switch)
        case["command"] = [*case["command"], case["retired"]]

    expect(mutate(reselect), "reselects the retired identity")
    expect(mutate(lambda body: retired(body, "final-recovery-decision-applier", activity).update(
        reason="the pin was removed")), "must cite AGENTS.md")

    def strip(body):
        case = retired(body, "final-recovery-decision-applier", activity)
        for key in ("required_tests", "required_rows", "command", "command_tests", "command_rows"):
            case.pop(key, None)

    expect(mutate(strip), "names no surviving executable selection")

    def orphan_command_tests(body):
        case = retired(body, "final-recovery-decision-applier", activity)
        case.pop("command", None)

    expect(mutate(orphan_command_tests), "command_tests or command_rows require an executable command")

    def null_command(body):
        case = retired(body, "final-recovery-decision-applier", activity)
        case["command"] = None

    expect(mutate(null_command), "command_tests or command_rows require an executable command")

    def orphan_command_rows(body):
        case = retired(body, "final-recovery-decision-applier", activity)
        case.pop("command", None)
        case.pop("command_tests", None)

    expect(mutate(orphan_command_rows), "command_tests or command_rows require an executable command")
    expect(mutate(lambda body: retired(body, "mcp-process-boundary", eligible).update(notes="extra")),
           "unknown keys")


def npm_tarball_bytes(name: str) -> bytes:
    body = json.dumps({"name": name, "version": "1.0.0"}).encode()
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        member = tarfile.TarInfo("package/package.json")
        member.size = len(body)
        archive.addfile(member, io.BytesIO(body))
    return buffer.getvalue()


def write_website_install_fixture(repo: Path, name: str, registry: str, tarball: bytes, token: str = ""):
    """Write a candidate website whose lockfile pins one dependency on the given registry."""
    website = repo / "website"
    website.mkdir(parents=True)
    dependencies = {name: "1.0.0"}
    (website / "package.json").write_text(json.dumps({
        "name": "qa-website-install", "version": "1.0.0", "dependencies": dependencies,
        "scripts": {"build": "node build.cjs"}}))
    integrity = "sha512-" + base64.b64encode(hashlib.sha512(tarball).digest()).decode()
    resolved = f"{registry}{name}/-/{name}-1.0.0.tgz" + (f"?token={token}" if token else "")
    (website / "package-lock.json").write_text(json.dumps({
        "name": "qa-website-install", "version": "1.0.0", "lockfileVersion": 3,
        "packages": {"": {"name": "qa-website-install", "version": "1.0.0", "dependencies": dependencies},
                     f"node_modules/{name}": {"version": "1.0.0", "resolved": resolved, "integrity": integrity}}}))
    (website / "build.cjs").write_text(
        "const fs = require('node:fs'); fs.mkdirSync('dist'); fs.writeFileSync('dist/built', 'built');\n")
    (repo / "CHANGELOG.md").write_text("fixture changelog\n")


def website_install_evidence_self_test():
    """Attribute one stalled and one successful `npm ci` on a loopback registry.

    The stalled registry accepts the tarball request and never answers, the
    symptom of the production stall. Both installs use the production function
    with an isolated home and cache; only the registry env is added. Returns the
    report rows so a demonstration can keep them.
    """
    release = threading.Event()
    ok_tarball = npm_tarball_bytes("ok-dep")

    class RegistryHandler(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path.startswith("/stalled-dep/"):
                release.wait(60)
                return
            if not self.path.startswith("/ok-dep/-/ok-dep-1.0.0.tgz"):
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(len(ok_tarball)))
            self.end_headers()
            self.wfile.write(ok_tarball)

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), RegistryHandler)
    serving = threading.Thread(target=server.serve_forever, daemon=True)
    serving.start()
    registry = f"http://127.0.0.1:{server.server_address[1]}/"
    secret = "planted-registry-token"
    command = ["npm", "--prefix", "website", "run", "build"]
    try:
        with tempfile.TemporaryDirectory(prefix="orbit-qa-website-install-") as tmp:
            base = Path(tmp)

            def scenario_env(name):
                temp = base / name
                temp.mkdir()
                # Only the loopback registry and quiet flags are added; no global npm config is read.
                env = {**isolated_environment(temp, {"PATH": os.environ.get("PATH", "")}),
                       "npm_config_registry": registry, "npm_config_audit": "false",
                       "npm_config_fund": "false", "npm_config_update_notifier": "false"}
                return temp, env

            stall_temp, stall_env = scenario_env("stall")
            stall_repo = base / "stall-candidate"
            write_website_install_fixture(stall_repo, "stalled-dep", registry, b"", token=secret)
            stalled = website_build_evidence(stall_repo, stall_temp, stall_env, command, install_timeout=6)
            prep = stalled["preparation"]
            if stalled["outcome"] != "FAIL" or prep["outcome"] != "FAIL" or prep["timed_out"] is not True:
                raise AssertionError(f"stalled install was not attributed as a timeout: {prep!r}")
            if prep["timeout_seconds"] != 6 or prep["duration_seconds"] < 6:
                raise AssertionError(f"stalled install duration does not reflect its hard timeout: {prep!r}")
            if not any("timeout after 6s" in line for line in prep["stderr_tail"]):
                raise AssertionError(f"stalled install omitted its timeout reason: {prep['stderr_tail']!r}")
            progress = prep["last_progress"]
            if not progress.get("available") or not any("stalled-dep" in line for line in progress["lines"]):
                raise AssertionError(f"stalled install shows no last progress: {progress!r}")
            if (stall_temp / "website-validation/website/dist").exists():
                raise AssertionError("stalled install still ran the build")

            ok_temp, ok_env = scenario_env("success")
            ok_repo = base / "success-candidate"
            write_website_install_fixture(ok_repo, "ok-dep", registry, ok_tarball)
            done = website_build_evidence(ok_repo, ok_temp, ok_env, command)
            ok_prep = done["preparation"]
            if done["outcome"] != "PASS" or ok_prep["outcome"] != "PASS" or ok_prep["timed_out"] is not False:
                raise AssertionError(f"successful install did not pass: {ok_prep!r}")
            if ok_prep["exit_code"] != 0 or ok_prep["duration_seconds"] <= 0:
                raise AssertionError(f"successful install lacks its own exit and duration: {ok_prep!r}")
            if not ok_prep["last_progress"].get("available"):
                raise AssertionError(f"successful install shows no last progress: {ok_prep['last_progress']!r}")
            if (ok_temp / "website-validation/website/dist/built").read_text() != "built":
                raise AssertionError("successful install did not reach the build")

            for label, row in (("stalled", stalled), ("successful", done)):
                text = json.dumps(row, sort_keys=True)
                for leaked in (secret, registry, "127.0.0.1", "http://"):
                    if leaked in text:
                        raise AssertionError(f"{label} install leaked {leaked!r} into release evidence")

        samples = {
            "npm http fetch GET 200 https://user:pw-leak@registry.example.invalid/pkg 9ms": ["pw-leak", "registry.example"],
            "connect ETIMEDOUT 10.1.2.3:443": ["10.1.2.3"],
            "tarball from [2001:db8::7]:443": ["2001:db8"],
            "authorization: Bearer header-leak": ["header-leak"],
        }
        for raw, forbidden in samples.items():
            redacted = redacted_install_line(raw)
            for needle in forbidden:
                if needle in redacted:
                    raise AssertionError(f"install redaction kept {needle!r}: {redacted!r}")
        return {"stalled": stalled, "success": done}
    finally:
        release.set()
        server.shutdown()
        server.server_close()
        serving.join(timeout=5)


def self_test_cases():
    """Every fixture case as (name, needs process observation, case)."""
    regression = runpy.run_path(str(Path(__file__).with_name("qa_full_sweep_regression.py")))
    return [
        *regression["self_test_cases"](),
        ("signal_identity_self_test", False, signal_identity_self_test),
        ("process_self_test", True, process_self_test),
        ("builtin_init_self_test", False, builtin_init_self_test),
        ("npm_package_self_test", True, npm_package_self_test),
        ("plugin_install_self_test", True, plugin_install_self_test),
        ("contract_self_test", False, contract_self_test),
        ("browser_boundary_self_test", False, browser_boundary_self_test),
        ("website_build_self_test", True, website_build_self_test),
        ("website_install_evidence_self_test", True, website_install_evidence_self_test),
        ("hosted_evidence_self_test", False, hosted_evidence_self_test),
    ]


def self_test(observation_refused=False):
    """Run the fixture cases; return the names left NOT_RUN.

    Only a refused observation probe leaves a case out, and only a case that
    needs that observation."""
    not_run = []
    for name, needs_observation, case in self_test_cases():
        if observation_refused and needs_observation:
            print(f"qa-full-sweep: NOT_RUN {name}: needs process observation", flush=True)
            not_run.append(name)
        else:
            case()
    return not_run


def contract_self_test():
    """Output, evidence and decision contracts over synthetic records."""
    grouped = "Usage: orbit task <COMMAND>\n\nTasks:\n  add  Create task\nHealth:\n  recheck-blocked\n               Requeue\nOptions:\n  --json\nExamples:\n  orbit task add\n"
    if cli_help_children(grouped) != ["add", "recheck-blocked"]:
        raise AssertionError("grouped CLI help omitted commands or admitted examples")
    optional = "Usage: orbit doctor [OPTIONS] [COMMAND]\nCommands:\n  providers  Diagnose providers\n  fs-access  Inspect filesystem boundary\n"
    if cli_help_children(optional) != ["providers", "fs-access"]:
        raise AssertionError("optional CLI subcommands were omitted from discovery")
    continued = optional.replace("Usage: orbit doctor [OPTIONS] [COMMAND]", "Usage: orbit doctor [OPTIONS]\n       orbit doctor <COMMAND>")
    if cli_help_children(continued) != ["providers", "fs-access"]:
        raise AssertionError("continued CLI usage omitted focused doctor commands")
    if cli_help_children("Usage: orbit task show <ID>\nArguments:\n  id  Task ID\n"):
        raise AssertionError("leaf CLI arguments were mistaken for commands")
    command = ["cargo", "test", "--lib", "renamed_filter"]
    # The three non-empty fixtures each carry a valid target announcement and
    # an outer `running` frame, so each reaches the guard it names: removing
    # the zero-passing, FAILED-summary or malformed-summary guard lets its
    # fixture pass. The empty-output fixture has no outer report at all, so
    # it is rejected by the generic missing-report precondition instead.
    cargo_stderr = "     Running unittests src/lib.rs (target/debug/deps/fixture)\n"
    for output in ("",
                   "running 0 tests\n"
                   "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
                   "running 1 test\ntest first ... ok\n"
                   "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n"
                   "test result: truncated",
                   "running 2 tests\ntest first ... ok\ntest second ... FAILED\n"
                   "test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s"):
        try:
            validate_cargo_test_evidence(command, {"stdout": output, "stderr": cargo_stderr, "exit_code": 0})
        except ValueError:
            continue
        raise AssertionError(f"vacuous or failed cargo evidence passed: {output!r}")
    completed_tests = {"stdout": "running 4 tests\ntest first ... ok\ntest second ... ok\ntest third ... ok\ntest fourth ... ignored\ntest result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s",
                       "stderr": "     Running unittests src/lib.rs (target/debug/deps/fixture)\n", "exit_code": 0}
    validate_cargo_test_evidence(command, completed_tests)
    if completed_tests["test_counts"] != {"passed": 3, "failed": 0, "ignored": 1, "suites": 1}:
        raise AssertionError("completed Rust test counts were not retained")
    unrelated = {"stdout": "running 1 test\ntest unrelated ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
                 "stderr": "     Running unittests src/lib.rs (target/debug/deps/fixture)\n", "exit_code": 0}
    try:
        validate_cargo_test_evidence(command, unrelated, ["required_behavior"])
    except ValueError:
        pass
    else:
        raise AssertionError("an unrelated passing test earned the scenario's assertions")
    named = {"stdout": "running 1 test\ntest required_behavior ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
             "stderr": "     Running unittests src/lib.rs (target/debug/deps/fixture)\n", "exit_code": 0}
    validate_cargo_test_evidence(command, named, ["required_behavior"])
    if named["passing_tests"] != ["required_behavior"]:
        raise AssertionError("named behavioral evidence was not retained")
    node_command = ["node", "--test", "--test-reporter=tap", "fixture.test.mjs"]
    executed_tap = ("TAP version 13\nok 1 - mock case\nok 2 - browser case executes\n"
                    "1..2\n# tests 2\n# pass 2\n# fail 0\n# skipped 0\n")
    node_evidence = {"stdout": executed_tap, "stderr": "", "exit_code": 0}
    validate_node_test_evidence(node_command, node_evidence, ["browser case executes"])
    if node_evidence["executed_cases"] != ["browser case executes", "mock case"]:
        raise AssertionError("executed Node cases were not retained")
    for tap, label in (
            (executed_tap.replace("ok 2 - browser case executes", "ok 2 - browser case executes # SKIP"), "skipped"),
            (executed_tap.replace("browser case executes", "renamed case"), "missing"),
            (executed_tap.replace("ok 2 - browser case executes", "not ok 2 - browser case executes"), "failed")):
        try:
            validate_node_test_evidence(node_command, {"stdout": tap, "stderr": "", "exit_code": 0},
                                        ["browser case executes"])
        except ValueError:
            continue
        raise AssertionError(f"{label} Node case earned measurement evidence")
    packages = {"fixture": [{"name": "boundary", "kind": ["test"]},
                            {"name": "fixture", "kind": ["lib"], "test": True}]}
    for selector in (["--test", "boundary"], ["--lib"]):
        validate_cargo_target(["cargo", "test", "-p", "fixture", *selector], packages)
    for command in (["cargo", "test", "-p", "fixture", "--test", "retired"],
                    ["cargo", "test", "-p", "missing", "--lib"],
                    ["cargo", "test", "-p", "fixture"],
                    ["cargo", "test", "--test", "boundary"]):
        try:
            validate_cargo_target(command, packages)
        except ValueError:
            continue
        raise AssertionError(f"invalid Cargo target selection passed: {command}")
    for listing in ({"exit_code": 0, "stdout": "0 tests, 0 benchmarks", "stderr": ""},
                    {"exit_code": 0, "stdout": "unrelated: test\n", "stderr": ""},
                    {"exit_code": 1, "stdout": "required_behavior: test\n", "stderr": "failed"},
                    {"exit_code": 0, "stdout": "required_behavior: test\n", "stderr": "",
                     "output_truncated": True}):
        try:
            validate_cargo_case_listing(listing, ["required_behavior"])
        except ValueError:
            continue
        raise AssertionError(f"invalid Cargo case discovery passed: {listing}")
    validate_cargo_case_listing({"exit_code": 0, "stdout": "module::required_behavior: test\n",
                                 "stderr": "", "cleanup_verified": True}, ["module::required_behavior"])
    inventory = {"scenarios": [{"id":"required", "required":True,
                                "assertions":["exact-json", "persisted-effect"]}],
                 "required_capability_gaps": {}}
    candidate = "candidate-a"
    valid = [{"scenario":"required", "outcome":"PASS", "candidate_id":candidate,
              "assertions":["exact-json", "persisted-effect"]}]
    if not scenario_decision(inventory, valid, candidate)[0]:
        raise AssertionError("valid evidence did not pass")
    mutations = [
        [{**valid[0], "assertions":[]}],
        [{**valid[0], "assertions":["exact-json"]}],
        [{**valid[0], "candidate_id":"stale-candidate"}],
        [valid[0], {**valid[0], "candidate_id":"stale-candidate"}],
        [{**valid[0], "outcome":"FAIL"}],
        [{**valid[0], "outcome":"NOT_RUN"}],
    ]
    for evidence in mutations:
        if scenario_decision(inventory, evidence, candidate)[0]:
            raise AssertionError(f"invalid evidence passed: {evidence}")
    with_gap = {**inventory, "required_capability_gaps":{"mcp:missing":"not exercised"}}
    if scenario_decision(with_gap, valid, candidate)[0]:
        raise AssertionError("required capability gap passed")
    coverage_gap = {"scenarios": [{**inventory["scenarios"][0], "kind": "coverage-gap",
                                   "coverage_gap": "retired case has no boundary replacement"}]}
    if scenario_decision(coverage_gap, valid, candidate)[0]:
        raise AssertionError("unrelated PASS evidence concealed a required behavioral gap")
    unresolved = {"scenarios": [{**inventory["scenarios"][0],
                                 "coverage_gaps": {"old::case": "still required"}}],
                  "required_capability_gaps": {}}
    if scenario_decision(unresolved, valid, candidate)[0]:
        raise AssertionError("unresolved coverage_gaps passed on unrelated evidence")
    disposed = {"scenarios": [{**inventory["scenarios"][0], "retired_cases": [
        {"retired": "old::case", "disposition": "verified-equivalent"}]}],
                "required_capability_gaps": {}}
    if not scenario_decision(disposed, valid, candidate)[0]:
        raise AssertionError("a verified retired-case disposition blocked passing evidence")
    retired_command = ["cargo", "test", "-p", "fixture", "--test", "boundary", "kept"]
    commanded = {"scenarios": [{**inventory["scenarios"][0], "retired_cases": [
        {"retired": "old::case", "command": retired_command}]}],
                 "required_capability_gaps": {}}
    if scenario_decision(commanded, valid, candidate)[0]:
        raise AssertionError("a retired command with no execution passed")
    executed = [valid[0], {**valid[0], "assertions": [], "command": retired_command}]
    if not scenario_decision(commanded, executed, candidate)[0]:
        raise AssertionError("an executed retired command did not pass")
    deferred = [valid[0], {**valid[0], "assertions": [], "command": retired_command, "outcome": "NOT_RUN"}]
    if scenario_decision(commanded, deferred, candidate)[0]:
        raise AssertionError("a deferred retired command passed")
    retired_case_self_test()
    if scenario_decision(inventory, [], candidate)[0]:
        raise AssertionError("missing required scenario passed")
    for stdout in ("", "{}", '{"wrong":true}'):
        evidence = {"exit_code":0, "stdout":stdout, "stderr":""}
        try:
            body = parse_json(evidence, "fake command")
            if body.get("expected") != "value":
                raise ValueError("wrong JSON")
        except ValueError:
            continue
        raise AssertionError(f"wrong or empty exit-zero output passed: {stdout!r}")


def browser_boundary_self_test():
    """Browser inputs, candidate identity and the shell wrapper's forwarding."""
    with tempfile.TemporaryDirectory(prefix="orbit-qa-browser-self-test-") as tmp:
        temp = Path(tmp)
        browser_cache = temp / "browsers"
        browser_libs = f"{temp / 'sysroot'}:{temp / 'extra-libraries'}"
        fontconfig = temp / "fonts.conf"
        fontconfig.write_text("<fontconfig/>\n")
        browser_cache.mkdir()
        isolated = isolated_environment(temp, {
            "PATH": os.environ.get("PATH", ""), "ORBIT_ROOT": "must-not-leak",
            "PLAYWRIGHT_BROWSERS_PATH": "/host/browser-cache",
            "LD_LIBRARY_PATH": "/host/browser-libraries",
            "FONTCONFIG_FILE": "/host/fonts.conf",
        })
        playwright_module = temp / "playwright/index.mjs"
        browser = browser_environment(isolated, browser_cache, browser_libs, fontconfig,
                                      playwright_module)
        if browser.get("PLAYWRIGHT_MODULE") != str(playwright_module):
            raise AssertionError("declared Playwright module was dropped")
        if browser.get("PLAYWRIGHT_BROWSERS_PATH") != str(browser_cache):
            raise AssertionError("declared Playwright browser cache was dropped")
        if browser.get("LD_LIBRARY_PATH") != str(browser_libs):
            raise AssertionError("declared browser library path was dropped")
        if any(key in isolated for key in ("ORBIT_ROOT", "PLAYWRIGHT_BROWSERS_PATH",
                                          "LD_LIBRARY_PATH", "FONTCONFIG_FILE")):
            raise AssertionError("isolated environment inherited host configuration")
        observed = run(["python3", "-c", "import json, os; print(json.dumps({key: os.getenv(key) for key in ['PLAYWRIGHT_MODULE', 'PLAYWRIGHT_BROWSERS_PATH', 'LD_LIBRARY_PATH', 'FONTCONFIG_FILE', 'ORBIT_ROOT']}))"],
                       cwd=temp, env=browser)
        child = parse_json(observed, "browser environment regression")
        if child != {"PLAYWRIGHT_MODULE": str(playwright_module),
                     "PLAYWRIGHT_BROWSERS_PATH": str(browser_cache),
                     "LD_LIBRARY_PATH": browser_libs, "FONTCONFIG_FILE": str(fontconfig),
                     "ORBIT_ROOT": None}:
            raise AssertionError(f"browser child environment is not bounded: {child!r}")
        native = browser_environment(isolated, browser_cache, None)
        if "LD_LIBRARY_PATH" in native or "FONTCONFIG_FILE" in native:
            raise AssertionError("native browser capability inherited Linux kit inputs")
        evidence = temp / "retained-evidence"
        evidence.mkdir()
        (evidence / "failure.png").write_bytes(b"failure evidence")
        # Exercise candidate_source itself in a scratch repo: the retained
        # evidence is an untracked candidate input until excluded the way
        # main() excludes it, so dropping the exclusion fails this check.
        candidate_repo = temp / "candidate-repo"
        candidate_repo.mkdir()
        retained = candidate_repo / "retained-evidence"
        retained.mkdir()
        (retained / "failure.png").write_bytes(b"failure evidence")
        (candidate_repo / "keep.txt").write_text("candidate input\n")
        for git_args in (["init", "-q"],
                         ["-c", "user.name=qa-full-sweep", "-c", "user.email=qa@example.invalid",
                          "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "fixture"]):
            subprocess.run(["git", "-C", str(candidate_repo), *git_args],
                           check=True, capture_output=True, text=True)
        included_paths = [path for path, *_ in candidate_source(candidate_repo)["untracked"]]
        if "retained-evidence/failure.png" not in included_paths:
            raise AssertionError("candidate fixture did not list retained evidence as an input")
        excluded_source = candidate_source(candidate_repo, [retained.relative_to(candidate_repo)])
        excluded_paths = [path for path, *_ in excluded_source["untracked"]]
        if "retained-evidence/failure.png" in excluded_paths:
            raise AssertionError("retained browser evidence is not excluded from candidate inputs")
        if "keep.txt" not in excluded_paths:
            raise AssertionError("candidate exclusion dropped an unrelated candidate input")
        if any("retained-evidence" in line for line in excluded_source["status"]):
            raise AssertionError("retained browser evidence leaked into candidate status")

        # git status C-quotes names with spaces or non-ASCII bytes and reports
        # a rename as "old -> new". The changed paths must carry the real
        # names, or main() hashes nothing for them and the report omits them.
        with tempfile.TemporaryDirectory() as path_temp:
            path_repo = Path(path_temp)
            git_identity = ["-c", "user.name=qa-full-sweep", "-c", "user.email=qa@example.invalid",
                            "-c", "commit.gpgsign=false"]
            (path_repo / "old.md").write_text("moved\n", encoding="utf-8")
            (path_repo / "tracked-link").symlink_to("old.md")
            for git_args in (["init", "-q"], ["add", "old.md", "tracked-link"],
                             [*git_identity, "commit", "-q", "-m", "fixture"],
                             ["mv", "old.md", "renamed.md"]):
                subprocess.run(["git", "-C", str(path_repo), *git_args],
                               check=True, capture_output=True, text=True)
            (path_repo / "with space.md").write_text("spaced\n", encoding="utf-8")
            (path_repo / "café.md").write_text("accented\n", encoding="utf-8")
            (path_repo / "new").mkdir()
            (path_repo / "new/leaf.md").write_text("leaf\n")
            (path_repo / "link.md").symlink_to("missing-target")
            (path_repo / "tracked-link").unlink()
            (path_repo / "tracked-link").symlink_to("renamed.md")
            source = candidate_source(path_repo)
            changed = set(source["changed_paths"])
            hashes = changed_file_hashes(path_repo, source)
            identities = {path: digest for path, _, digest in source["untracked"]}
            if (hashes.get("link.md") != identities["link.md"] or "new/leaf.md" not in hashes
                    or hashes.get("tracked-link") != hashlib.sha256(b"renamed.md").hexdigest()):
                raise AssertionError(f"candidate changed file identities disagree: {hashes}")
            if changed != {"renamed.md", "with space.md", "café.md", "new/leaf.md", "link.md", "tracked-link"}:
                raise AssertionError(f"candidate changed paths drop quoted or renamed files: {sorted(changed)}")

        # Exercise the shell boundary too: python3 is a capture fixture, so no
        # full sweep or candidate build is launched by this regression check.
        capture = temp / "bin/python3"
        capture.parent.mkdir()
        capture.write_text(f"#!{sys.executable}\nimport json, sys\nprint(json.dumps(sys.argv[1:]))\n")
        capture.chmod(0o755)
        wrapper_args = ["--playwright-module", str(temp / "playwright/index.mjs"),
                        "--playwright-browsers-path", str(browser_cache),
                        "--browser-ld-library-path", browser_libs,
                        "--browser-fontconfig-file", str(fontconfig), "--website-build"]
        wrapper = run(["bash", str(Path(__file__).with_name("qa-full-sweep.sh")),
                       "--orbit-bin", sys.executable, *wrapper_args],
                      cwd=temp, env={**isolated, "PATH": f"{capture.parent}:{isolated['PATH']}"})
        forwarded = parse_json(wrapper, "sweep shell capability forwarding")
        if forwarded[-len(wrapper_args):] != wrapper_args:
            raise AssertionError(f"shell dropped or rewrote declared kit inputs: {forwarded!r}")


def website_build_self_test():
    """The website installs and builds in a scratch copy."""
    with tempfile.TemporaryDirectory(prefix="orbit-qa-website-self-test-") as tmp:
        temp = Path(tmp)
        repo = temp / "candidate"
        website = repo / "website"
        website.mkdir(parents=True)
        package = {"name": "qa-website-fixture", "version": "1.0.0",
                   "scripts": {"build": "node build.cjs"}}
        (website / "package.json").write_text(json.dumps(package))
        (website / "package-lock.json").write_text(json.dumps({
            "name": package["name"], "version": package["version"], "lockfileVersion": 3,
            "packages": {"": {"name": package["name"], "version": package["version"]}}}))
        (repo / "CHANGELOG.md").write_text("fixture changelog\n")
        (website / "build.cjs").write_text(
            "const fs = require('node:fs'); "
            "if (fs.readFileSync('../CHANGELOG.md', 'utf8') !== 'fixture changelog\\n') process.exit(2); "
            "fs.mkdirSync('dist'); fs.writeFileSync('dist/built', 'built'); "
            "console.log(JSON.stringify({cache: process.env.npm_config_cache, orbit: process.env.ORBIT_ROOT ?? null}));\n")
        for generated in ("node_modules", "dist", ".astro"):
            (website / generated).mkdir()
            (website / generated / "sentinel").write_text("candidate output must survive\n")
        env = isolated_environment(temp, {"PATH": os.environ.get("PATH", ""),
                                          "ORBIT_ROOT": "must-not-leak",
                                          "npm_config_cache": "/host/npm-cache"})
        command = ["npm", "--prefix", "website", "run", "build"]
        built = website_build_evidence(repo, temp, env, command)
        root = temp / "website-validation"
        if built["outcome"] != "PASS" or built["preparation"]["outcome"] != "PASS":
            raise AssertionError(f"isolated website install/build failed: {built!r}")
        observed = json.loads(built["stdout"].splitlines()[-1])
        if observed != {"cache": str(root / "npm-cache"), "orbit": None}:
            raise AssertionError(f"website build inherited host state: {observed!r}")
        if (root / "website/dist/built").read_text() != "built":
            raise AssertionError("website command did not produce a scratch build")
        for generated in ("node_modules", "dist", ".astro"):
            if (website / generated / "sentinel").read_text() != "candidate output must survive\n":
                raise AssertionError(f"website validation changed candidate {generated}")
        failed_temp = temp / "failed-preparation"
        failed_temp.mkdir()
        (website / "package.json").write_text("invalid package JSON\n")
        failed = website_build_evidence(repo, failed_temp, env, command)
        if failed["outcome"] != "FAIL" or failed["preparation"]["exit_code"] == 0:
            raise AssertionError(f"failed website install earned a build pass: {failed!r}")
        if (failed_temp / "website-validation/website/dist").exists():
            raise AssertionError("website build ran after dependency preparation failed")


def hosted_evidence_self_test():
    """Hosted macOS certificates are refused unless every content check holds."""
    with tempfile.TemporaryDirectory(prefix="orbit-qa-platform-self-test-") as tmp:
        repo = Path(tmp)
        identity_paths = [
            "scripts/ci/check-ci-macos.sh", "scripts/qa/qa-full-sweep-inventory.json",
            "scripts/qa/test-qa-full-sweep.py", ".github/workflows/ci-macos.yml",
        ]
        for relative in identity_paths:
            path = repo / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(relative + "\n")
        (repo / ".github/workflows/ci-macos.yml").write_text("python3 scripts/qa/test-qa-full-sweep.py --record-native-command cargo test -p native --lib\n")
        scenario = {
            "command": ["./scripts/ci/check-ci-macos.sh"],
            "assertions": ["workflow-current", "matching-revision"],
        }
        hosted = {
            "evidence_type": "orbit-macos-platform", "platform": "macos",
            "source_revision": "a" * 40, "command": scenario["command"], "outcome": "PASS",
            "assertions": scenario["assertions"],
            "producer": {"system": "github-actions", "repository": "owner/orbit",
                         "run_id": "123", "run_attempt": "1",
                         "workflow_ref": "owner/orbit/.github/workflows/ci-macos.yml@refs/heads/main",
                         "workflow_sha": "b" * 40},
            "execution": [{"command": ["cargo", "test", "-p", "native", "--lib"],
                           "executed_command": ["cargo", "test", "-p", "native", "--lib", "--", "--show-output"],
                           "source_revision": "a" * 40, "source_status": [], "source_stable": True, "exit_code": 0,
                           "cleanup_verified": True,
                           "stdout": "running 1 test\ntest native_boundary ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s", "stderr": "     Running unittests src/lib.rs (target/debug/deps/native)\n"}],
            "source_identity": {
                path: hashlib.sha256((repo / path).read_bytes()).hexdigest()
                for path in identity_paths
            },
        }
        candidate = {"head": "a" * 40, "status": []}
        validate_hosted_macos_evidence(hosted, scenario, candidate, repo)
        mutations = [
            {**hosted, "source_revision": "c" * 40},
            {**hosted, "command": ["./wrong-command"]},
            {**hosted, "outcome": "FAIL"},
            {**hosted, "outcome": "NOT_RUN"},
            {**hosted, "assertions": ["workflow-current"]},
            {**hosted, "producer": {**hosted["producer"], "run_id": ""}},
            {**hosted, "source_identity": {}},
            {**hosted, "execution": []},
            {**hosted, "execution": [{**hosted["execution"][0], "stdout": "native_boundary: test\n1 test, 0 benchmarks"}]},
            {**hosted, "execution": [{**hosted["execution"][0], "stderr": "SKIP: sandbox-exec cannot apply a profile: Operation not permitted"}]},
            {**hosted, "execution": [{**hosted["execution"][0], "cleanup_verified": False,
                                      "stderr": hosted["execution"][0]["stderr"] + "detached worker settlement failed: fixture settlement refusal"}]},
        ]
        for mutation in mutations:
            try:
                validate_hosted_macos_evidence(mutation, scenario, candidate, repo)
            except ValueError:
                continue
            raise AssertionError(f"invalid hosted macOS evidence passed: {mutation!r}")
        try:
            validate_hosted_macos_evidence(hosted, scenario,
                                           {**candidate, "status": [" M scripts/file"]}, repo)
        except ValueError:
            pass
        else:
            raise AssertionError("hosted evidence passed for a dirty candidate")


def expand_scenario_command(command, playwright_module, evidence_dir):
    """Expand only the declared runtime paths, identically on execution and import."""
    return [part.replace("{playwright_module}", str(playwright_module))
            .replace("{evidence_dir}", str(evidence_dir)) for part in command]


NATIVE_CERTIFICATE_CLAIM = "native-certificate-claim"
NATIVE_AUTHORITY_GAP = ("owner-authenticated macOS run/artifact authority: the readiness task needs this exact "
                        "certificate (native_certificate_sha256) attached from an operator surface")


def native_certificate_claim(body, scenario, candidate_id, certificate_sha256, imported_from, evidence_sha256):
    """The row an imported native certificate earns here: a validated claim, never a PASS.

    The sweep cannot authenticate where a certificate came from, so the row
    keeps the certificate and its exact digest, and stays NOT_RUN without
    assertions. Only the readiness adapter credits it, and only when the owner
    records a trusted writer for an artifact with that digest."""
    if not re.fullmatch(r"[0-9a-f]{64}", str(certificate_sha256)):
        raise ValueError("native certificate has no exact sha256 digest")
    return {
        "scenario": scenario["id"], "command": body["command"], "exit_code": None,
        "stdout": json.dumps({"producer": body["producer"],
                              "source_revision": body["source_revision"]}, sort_keys=True),
        "stderr": NATIVE_AUTHORITY_GAP, "outcome": "NOT_RUN", "assertions": [],
        "evidence_type": NATIVE_CERTIFICATE_CLAIM, "certificate_assertions": body["assertions"],
        "missing_capabilities": [NATIVE_AUTHORITY_GAP],
        "cleanup_verified": True, "candidate_id": candidate_id,
        "imported_from": imported_from, "evidence_sha256": evidence_sha256,
        "native_certificate_sha256": certificate_sha256, "native_evidence": body,
    }


def import_platform_evidence(paths, inventory, candidate, repo):
    imported = []
    for path in paths:
        try:
            imported.extend(_import_platform_evidence([path], inventory, candidate, repo))
        except (AttributeError, TypeError, KeyError, ValueError, OSError) as error:
            raise ValueError(f"{path}: invalid platform evidence: {error}") from error
    return imported


def _import_platform_evidence(paths, inventory, candidate, repo):
    imported = []
    candidate_id = candidate["candidate_id"]
    scenarios = {item["id"]: item for item in inventory["scenarios"]}
    for path in paths:
        body = json.loads(path.read_text())
        if body.get("schema_version") == 1:
            scenario = scenarios.get("macos-platform")
            if scenario is None:
                raise ValueError(f"{path}: macos-platform is absent from the inventory")
            validate_hosted_macos_evidence(body, scenario, candidate, repo)
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            imported.append(native_certificate_claim(body, scenario, candidate_id, digest, str(path), digest))
            continue
        if body.get("schema_version") != 2 or body.get("candidate", {}).get("id") != candidate_id:
            raise ValueError(f"{path}: evidence is for a different or unsupported candidate")
        for key in ("browser", "environment"):
            if key in body and not isinstance(body[key], dict):
                raise ValueError(f"{path}: {key} must be an object")
        results = body.get("results", [])
        if not isinstance(results, list) or any(not isinstance(result, dict) for result in results):
            raise ValueError(f"{path}: results must be an array of objects")
        for result in results:
            if "retained_evidence" in result and result["retained_evidence"] is not None and not isinstance(result["retained_evidence"], dict):
                raise ValueError(f"{path}: retained_evidence must be an object")
            # These are harness diagnostics, never behavioral scenario evidence.
            if result.get("scenario") in {"inventory-guard", "platform-evidence-import"}:
                continue
            scenario = scenarios.get(result.get("scenario"))
            if not scenario:
                raise ValueError(f"{path}: imported scenario is not declared")
            if scenario.get("capability") == "macos" and "native_evidence" in result:
                # A re-imported certificate stays a claim bound to its
                # original digest; a report row cannot promote it to PASS.
                if result.get("command") != scenario.get("command"):
                    raise ValueError(f"{path}: imported command does not match the required check")
                if result.get("candidate_id") != candidate_id:
                    raise ValueError(f"{path}: result candidate does not match report candidate")
                validate_hosted_macos_evidence(result["native_evidence"], scenario, candidate, repo)
                imported.append(native_certificate_claim(
                    result["native_evidence"], scenario, candidate_id,
                    result.get("native_certificate_sha256"), str(path),
                    hashlib.sha256(path.read_bytes()).hexdigest()))
                continue
            if scenario.get("capability") == "local" or result.get("outcome") != "PASS":
                continue
            expected_command = scenario.get("command")
            if scenario.get("capability") == "browser":
                module = body.get("browser", {}).get("playwright_module")
                retained = result.get("retained_evidence") or {}
                directory = retained.get("directory")
                if not isinstance(module, str) or not module or not isinstance(directory, str) or not directory:
                    raise ValueError(f"{path}: browser evidence lacks its recorded runtime paths")
                expected_command = expand_scenario_command(expected_command, module, directory)
            if result.get("command") != expected_command:
                raise ValueError(f"{path}: imported command does not match the required check")
            if result.get("candidate_id") != candidate_id:
                raise ValueError(f"{path}: result candidate does not match report candidate")
            if set(result.get("assertions", [])) != set(scenario["assertions"]):
                raise ValueError(f"{path}: imported assertions do not match the required guarantees")
            if scenario.get("capability") == "macos":
                raise ValueError(f"{path}: a macOS PASS row without its native certificate earns nothing")
            if scenario.get("capability") == "linux" and body.get("environment", {}).get("os") != "Linux":
                raise ValueError(f"{path}: Linux cases require Linux execution evidence")
            validate_cargo_test_evidence(result["command"], result, scenario.get("required_tests", []),
                                         scenario.get("required_rows", []))
            validate_node_test_evidence(result["command"], result, scenario.get("required_cases", []))
            result = finalize_result(dict(result), result["assertions"], candidate_id)
            imported.append({**result, "imported_from":str(path),
                             "evidence_sha256":hashlib.sha256(path.read_bytes()).hexdigest()})
    return imported


def managed_asset_manifest_record(repo: Path):
    """Digest the owner-managed manifests under the checkout, or mark the search unavailable.

    A managed worktree or candidate clone lacks the gitignored owner-managed
    manifests, so an empty map would read as a successful search with nothing to
    record. The record names the root it searched either way. The walk skips
    `.orbit/state` (other runs' worktrees and inspections) and `.orbit/tmp` (this
    sweep's scratch): their copies do not bind to this candidate.
    """
    root = repo / ".orbit"
    manifests = {}
    for directory, subdirs, files in os.walk(root):
        if directory == str(root):
            subdirs[:] = [name for name in subdirs if name not in ("state", "tmp")]
        if ".orbit-managed-assets.json" in files:
            path = Path(directory, ".orbit-managed-assets.json")
            manifests[str(path.relative_to(repo))] = hashlib.sha256(path.read_bytes()).hexdigest()
    record = {"searched_root": str(root.resolve()), "manifests": manifests}
    if manifests:
        return {"status": "resolved", **record}
    return {"status": "unavailable",
            "unavailable_reason": ("no .orbit-managed-assets.json under the searched root; managed worktrees "
                                   "and candidate clones do not carry owner-managed manifests"),
            **record}


def main():
    _LOCAL_COMMAND_CLEANUP.clear()
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--orbit-bin", default=shutil.which("orbit"))
    parser.add_argument("--output", type=Path)
    parser.add_argument("--run-commands", action="store_true")
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--static", action="store_true",
                        help="with --check, validate inventory using offline metadata only; no fixture self-tests")
    parser.add_argument("--check-cargo-selections", action="store_true",
                        help="with --check, compile and list each exact Cargo selection without executing it")
    parser.add_argument("--playwright-module", type=Path)
    parser.add_argument("--playwright-browsers-path", type=Path)
    parser.add_argument("--browser-ld-library-path",
                        help="explicit loader search path, including colon-separated directories")
    parser.add_argument("--browser-fontconfig-file", type=Path)
    parser.add_argument("--browser-evidence-dir", type=Path)
    parser.add_argument("--website-build", action="store_true")
    parser.add_argument("--build-candidate", action="store_true")
    parser.add_argument("--platform-evidence", action="append", type=Path, default=[])
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--probe-process-observation", action="store_true",
                        help="read the process table once; exit 77 when the read is refused")
    parser.add_argument("--list-cli-paths", action="store_true",
                        help="discover executable help paths without claiming behavioral coverage")
    parser.add_argument("--native-execution-dir", type=Path)
    parser.add_argument("--record-native-command", nargs=argparse.REMAINDER)
    argv = sys.argv[1:]
    if "--record-native-command" in argv:
        index = argv.index("--record-native-command")
        args = parser.parse_args(argv[:index])
        args.record_native_command = argv[index + 1:]
        if not args.record_native_command:
            parser.error("--record-native-command requires a command")
    else:
        args = parser.parse_args(argv)
    if args.probe_process_observation:
        raise SystemExit(probe_process_observation())
    if args.static and (not args.check or args.check_cargo_selections or args.run_commands
                        or args.self_test or args.list_cli_paths or args.record_native_command):
        parser.error("--static requires --check without execution or case listing")
    repo = args.repo_root.resolve()
    if args.record_native_command:
        raise SystemExit(record_native_execution(args.record_native_command, repo, args.native_execution_dir))
    inventory_path = repo / "scripts/qa/qa-full-sweep-inventory.json"
    inventory = json.loads(inventory_path.read_text())
    errors, surfaces = validate_inventory(repo, inventory)
    if args.list_cli_paths:
        if not args.orbit_bin:
            parser.error("--list-cli-paths requires --orbit-bin")
        binary = str(Path(args.orbit_bin).resolve())
        try:
            with discovery_scratch(prefix="orbit-qa-cli-grammar-") as tmp:
                temp = Path(tmp)
                paths = cli_command_paths(binary, surfaces["cli"], temp, isolated_environment(temp))
        except ValueError as error:
            print(str(error), file=sys.stderr)
            raise SystemExit(1) from error
        print(json.dumps({"evidence_type": "help-grammar-discovery",
                          "behavioral_coverage": False, "command_paths": paths}, indent=2))
        return
    if args.self_test:
        self_test()
        print("qa-full-sweep self-tests: ok")
        return
    if args.check_cargo_selections and not args.check:
        parser.error("--check-cargo-selections requires --check")
    observation = inspect_process_observation_capability()
    observation_gap = observation if observation and observation["outcome"] != "PASS" else None
    # Only the --check guard may pass with a refused probe; a sweep records it.
    observation_refused = bool(args.check and observation_gap and observation_gap["outcome"] == "NOT_RUN")
    if args.check and observation_gap:
        print(f"qa-full-sweep: {observation_gap['outcome']} process observation probe\n"
              f"  command: {shlex.join(observation_gap['command'])}\n"
              f"  exit: {observation_gap['exit_code']}\n"
              f"  error: {observation_gap['stderr'].strip()}", flush=True)
    errors.extend(cargo_inventory_errors(repo, inventory,
                                         list_cases=args.check_cargo_selections or args.run_commands,
                                         offline=args.static,
                                         observation_refused=observation_refused))
    if args.check:
        if errors:
            print("\n".join(errors))
            raise SystemExit(1)
        not_run = [] if args.static else self_test(observation_refused)
        gap = f" ({len(not_run)} process-observation cases NOT_RUN)" if not_run else ""
        print(f"qa-full-sweep inventory: ok{gap}")
        return
    output = (args.output or repo / ".orbit/tmp/qa-full-sweep/qa-full-sweep-report.json").resolve()
    browser_evidence_dir = (args.browser_evidence_dir or
                            output.parent / f"{output.stem}.browser-evidence").resolve()
    excluded_paths = []
    try:
        excluded_paths.append(output.relative_to(repo))
    except ValueError:
        pass
    try:
        excluded_paths.append(browser_evidence_dir.relative_to(repo))
    except ValueError:
        pass
    candidate = candidate_source(repo, excluded_paths)
    candidate_id = candidate["candidate_id"]
    results = [{"scenario":"inventory-guard", "command":[str(Path(__file__).relative_to(repo))],
                "exit_code":0 if not errors else 1, "stdout":json.dumps(surfaces, sort_keys=True),
                "stderr":"\n".join(errors), "outcome":"PASS" if not errors else "FAIL",
                "assertions":["all-source-surfaces-explicitly-covered-or-gapped"],
                "candidate_id":candidate_id}]

    builtin_halt = "candidate binary has no passing source-build attestation"
    binary = None if args.build_candidate else (Path(args.orbit_bin).resolve() if args.orbit_bin else None)
    browser_inputs_valid = bool(args.playwright_module and args.playwright_module.is_file()
                                and args.playwright_browsers_path and args.playwright_browsers_path.is_dir()
                                and (not args.browser_fontconfig_file or args.browser_fontconfig_file.is_file()))
    capabilities = {"local": bool(binary) or args.build_candidate,
                    "browser": browser_inputs_valid,
                    "website-build": args.website_build,
                    "macos": platform.system() == "Darwin",
                    "linux": platform.system() == "Linux"}
    binary_record = {"path":str(binary) if binary else None, "version":None, "sha256":None}
    browser_record = {
        "playwright_module": str(args.playwright_module) if args.playwright_module else None,
        "playwright_module_sha256": (hashlib.sha256(args.playwright_module.read_bytes()).hexdigest()
                                      if args.playwright_module and args.playwright_module.is_file() else None),
        "playwright_browsers_path": str(args.playwright_browsers_path) if args.playwright_browsers_path else None,
        "browser_ld_library_path": str(args.browser_ld_library_path) if args.browser_ld_library_path else None,
        "browser_fontconfig_file": str(args.browser_fontconfig_file) if args.browser_fontconfig_file else None,
        "version": None,
        "capability_probe": None,
    }
    scratch = repo / ".orbit/tmp"
    scratch.mkdir(parents=True, exist_ok=True)
    # Retain roots on unknown cleanup, including an exception before settlement.
    # Register removal only after every command and the final cwd scan establish
    # cleanup. Ordinary removal errors must still never take the report with them.
    detached_worker_settlement = {"workers": []}
    with ExitStack() as scratch_cleanup:
        tmp = tempfile.mkdtemp(prefix="orbit-qa-full-", dir=scratch)
        temp = Path(tmp)
        env = isolated_environment(temp)
        browser_env = browser_environment(env, args.playwright_browsers_path,
                                          args.browser_ld_library_path, args.browser_fontconfig_file,
                                          args.playwright_module)
        if browser_inputs_valid:
            probe, browser_record["version"] = inspect_browser_capability(
                args.playwright_module, browser_env, repo)
            browser_record["capability_probe"] = {
                "command": probe["command"], "exit_code": probe["exit_code"],
                "stdout": probe["stdout"], "stderr": probe["stderr"],
                "cleanup_verified": probe.get("cleanup_verified"),
            }
            capabilities["browser"] = probe["exit_code"] == 0
        provenance = None
        if args.build_candidate and not errors:
            build = observe_local_command(run(
                ["cargo", "build", "--locked", "-p", "orbit-cli", "--bin", "orbit",
                 "--target-dir", str(temp / "candidate-target")], cwd=repo, env=env, timeout=1800))
            binary = temp / "candidate-target/debug/orbit"
            binary_record["path"] = "<disposable-candidate-build>"
            unchanged = candidate_source(repo, excluded_paths)["candidate_id"] == candidate_id
            failure = None
            if not (build["exit_code"] == 0 and binary.is_file()
                    and os.access(binary, os.X_OK) and unchanged):
                failure = "candidate build failed, executable unavailable, or source changed during build"
            if failure is None:
                try:
                    binary_record["sha256"] = hashlib.sha256(binary.read_bytes()).hexdigest()
                except OSError as error:
                    failure = f"candidate executable could not be hashed: {error}"
            provenance = finalize_result(build,
                ["binary-built-from-current-source", "source-stable-through-build", "binary-hash-recorded"],
                candidate_id, failure)
            provenance["scenario"] = "source-binary-provenance"
            results.append(provenance)
        elif binary:
            evidence = observe_local_command(run([str(binary), "--version"], cwd=repo, env=env))
            binary_record["version"] = evidence["stdout"].strip() if evidence["exit_code"] == 0 else None
            failure = "external binary has no build attestation; use --build-candidate"
            try:
                if binary.is_file():
                    binary_record["sha256"] = hashlib.sha256(binary.read_bytes()).hexdigest()
            except OSError as error:
                failure += f"; executable could not be hashed: {error}"
            results.append({"scenario":"source-binary-provenance",
                **finalize_result(evidence, [], candidate_id, failure)})
        if provenance and provenance["outcome"] == "PASS" and not errors:
            binary_record["version"] = observe_local_command(
                run([str(binary), "--version"], cwd=repo, env=env))["stdout"].strip()
            builtin_results, builtin_halt = run_builtins(repo, str(binary), temp, env, candidate_id)
            results.extend(builtin_results)
        browser_run_dir = None
        sandbox_probes = {}
        if args.run_commands and capabilities["browser"]:
            browser_evidence_dir.mkdir(parents=True, exist_ok=True)
            browser_run_dir = Path(tempfile.mkdtemp(prefix=f"{candidate_id[:12]}-", dir=browser_evidence_dir))
        for scenario in inventory["scenarios"]:
            if scenario["kind"] == "builtin" or scenario["id"] == "source-binary-provenance":
                continue
            if scenario["kind"] == "coverage-gap":
                results.append({"scenario": scenario["id"], "command": [], "exit_code": None,
                                "stdout": "", "stderr": scenario["coverage_gap"],
                                "outcome": "BLOCKED", "assertions": [], "candidate_id": candidate_id})
                continue
            if args.run_commands and capabilities.get(scenario["capability"], False):
                scenario_evidence_dir = browser_run_dir / scenario["id"] if browser_run_dir else browser_evidence_dir
                command = expand_scenario_command(scenario["command"], args.playwright_module,
                                                  scenario_evidence_dir)
                scenario_env = browser_env if scenario["capability"] == "browser" else env
                probe = scenario_sandbox_probe(scenario["id"], temp, scenario_env, repo, sandbox_probes)
                gated = sandbox_capability_gate(scenario["id"], command, candidate_id, probe)
                if gated is not None:
                    results.append(gated)
                    continue
                if scenario["id"] == "website-build":
                    evidence = website_build_evidence(repo, temp, env, command)
                else:
                    evidence = observe_local_command(run(command, cwd=repo, env=scenario_env, timeout=1800))
                if scenario["capability"] == "browser":
                    scenario_evidence_dir.mkdir(parents=True, exist_ok=True)
                    (scenario_evidence_dir / "harness-result.json").write_text(
                        json.dumps({"command": command, "exit_code": evidence["exit_code"],
                                    "stdout": evidence["stdout"], "stderr": evidence["stderr"],
                                    "browser_version": browser_record["version"],
                                    "candidate_id": candidate_id, "scenario": scenario["id"]}, indent=2) + "\n")
                unchanged = candidate_source(repo, excluded_paths)["candidate_id"] == candidate_id
                failure = None if unchanged else "source candidate changed while the scenario ran"
                assertions = scenario["assertions"]
                try:
                    validate_cargo_test_evidence(command, evidence, scenario.get("required_tests", []),
                                                 scenario.get("required_rows", []))
                    validate_node_test_evidence(command, evidence, scenario.get("required_cases", []))
                    if scenario["id"] == "npm-package":
                        assertions = []
                        assertions = validate_npm_result(repo, command, evidence)
                    if scenario["id"] == "plugin-install":
                        assertions = []
                        assertions = validate_plugin_result(repo, command, evidence)
                except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
                    # An exit-zero Node run whose only defect is a skipped case
                    # is an unavailable capability, not a failure: surface it
                    # as a SKIP notice so finalize_result keeps NOT_RUN.
                    if failure is None and isinstance(error, NodeTestSkipped):
                        evidence["stderr"] = (evidence.get("stderr") or "") + f"\nSKIP: {error}"
                    else:
                        failure = str(error) if failure is None else failure + "; " + str(error)
                if scenario["id"] in ("npm-package", "plugin-install") and failure:
                    assertions = []
                result = {"scenario":scenario["id"],
                          **finalize_result(evidence, assertions, candidate_id, failure)}
                if probe is not None:
                    result["capability_probe"] = probe
                if scenario["capability"] == "macos" and result["outcome"] == "PASS":
                    result.update(outcome="NOT_RUN", assertions=[], evidence_type="inventory-listing",
                                  inventory_assertions=["macos-required-workflow-is-current"],
                                  missing_capabilities=["actual matching-candidate macOS execution evidence"])
                if scenario.get("coverage_gaps"):
                    result.update(outcome="BLOCKED", assertions=[], coverage_gaps=scenario["coverage_gaps"])
                if scenario["capability"] == "browser":
                    artifacts = []
                    if scenario_evidence_dir.is_dir():
                        for path in sorted(scenario_evidence_dir.rglob("*")):
                            if path.is_file():
                                artifacts.append({"path": str(path.relative_to(scenario_evidence_dir)),
                                                  "sha256": hashlib.sha256(path.read_bytes()).hexdigest()})
                    result["retained_evidence"] = {"directory": str(scenario_evidence_dir),
                                                   "files": artifacts}
                results.append(result)
                if not scenario.get("coverage_gaps"):
                    results.extend(execute_retired_case_commands(
                        scenario, repo=repo, env=scenario_env, candidate_id=candidate_id,
                        excluded_paths=excluded_paths))
            else:
                results.append({"scenario":scenario["id"], "command":scenario.get("command", []),
                                "exit_code":None, "stdout":"", "stderr":f"capability or execution not enabled: {scenario['capability']}",
                                "outcome":"NOT_RUN", "assertions":[], "candidate_id":candidate_id})

        try:
            imported = import_platform_evidence(args.platform_evidence, inventory, candidate, repo)
            imported_scenarios = {result["scenario"] for result in imported}
            results = [result for result in results
                       if not (result["scenario"] in imported_scenarios and result["outcome"] == "NOT_RUN")]
            results.extend(imported)
        except (OSError, ValueError, json.JSONDecodeError) as error:
            results.append({"scenario":"platform-evidence-import", "command":[], "exit_code":1,
                            "stdout":"", "stderr":str(error), "outcome":"FAIL",
                            "assertions":[], "candidate_id":candidate_id})

        try:
            detached_worker_settlement = settle_detached_workers_under(temp)
        except OSError as error:
            detached_worker_settlement = {"workers": [], "error": str(error)}
        # The aggregate covers commands whose rows are never displayed. Rows and
        # settlement remain part of the decision; an empty cwd scan never clears
        # an unproven command.
        unverified_commands = unverified_local_commands()
        scratch_retained = (
            bool(unverified_commands)
            or any(result.get("cleanup_verified") is False for result in results)
            or settlement_unverified_reason(detached_worker_settlement) is not None)
        if not scratch_retained:
            scratch_cleanup.callback(shutil.rmtree, tmp, ignore_errors=True)

    # Scratch removal above ignores cleanup errors, so a late
    # fixture write can leave paths behind. They are evidence of the race,
    # not of a scenario outcome, so record them as a warning on the report.
    scratch_leftovers = []
    scratch_leftover_error = None
    if Path(tmp).exists():
        try:
            scratch_leftovers = sorted(
                str(path.relative_to(tmp)) for path in Path(tmp).rglob("*"))
        except OSError as error:
            scratch_leftover_error = str(error)
    scratch_cleanup_warning = None
    if scratch_retained:
        scratch_cleanup_warning = "harness scratch retained because command or descendant cleanup is unverified"
    elif scratch_leftover_error:
        scratch_cleanup_warning = ("harness scratch cleanup did not finish; leftover walk failed: "
                                   f"{scratch_leftover_error}")
    elif scratch_leftovers:
        scratch_cleanup_warning = (f"harness scratch cleanup did not finish; {len(scratch_leftovers)} "
                                   "leftover path(s) remain under the scratch temp dir")
    detached_workers = detached_worker_settlement.get("workers") or []
    settlement_reason = settlement_unverified_reason(detached_worker_settlement)
    settlement_warning = (f"harness scratch cleanup did not finish; {settlement_reason}"
                          if settlement_reason else None)
    if settlement_warning:
        scratch_cleanup_warning = (f"{scratch_cleanup_warning}; {settlement_warning}"
                                   if scratch_cleanup_warning else settlement_warning)

    covered = {result["scenario"] for result in results}
    for scenario in inventory["scenarios"]:
        if scenario["id"] not in covered:
            results.append({"scenario":scenario["id"], "command":scenario.get("command", []),
                            "exit_code":None, "stdout":"", "stderr":builtin_halt or "builtin did not reach scenario",
                            "outcome":"NOT_RUN", "assertions":[], "candidate_id":candidate_id})
    full_pass, decision_failures = scenario_decision(inventory, results, candidate_id)
    full_pass = full_pass and not errors
    capability_gaps = [{"scenario": row["scenario"],
                        "missing_capabilities": row["missing_capabilities"],
                        **({"capability_probe": row["capability_probe"]}
                           if row.get("capability_probe") else {})}
                       for row in results if row.get("missing_capabilities")]
    if observation_gap:
        reason = (f"process-observation: preflight {observation_gap['outcome']}: "
                  f"{observation_gap['stderr'].strip()}")
        full_pass = False
        decision_failures.append(reason)
        # Only a permission refusal (NOT_RUN, exit 77) is a capability gap.
        # A failed probe (FAIL: failed, empty or truncated listing, timeout)
        # is not: it stays INCOMPLETE via findings and retains its evidence
        # in process_observation_probe below, naming no missing capability.
        if observation_gap["outcome"] == "NOT_RUN":
            capability_gaps.append({"scenario": "process-observation", "missing_capabilities": [reason],
                                    "capability_probe": observation_gap})
    changed_hashes = changed_file_hashes(repo, candidate)
    report = {
        "schema_version": 2, "generated_at": datetime.now(timezone.utc).isoformat(),
        "candidate": {"id":candidate_id, "source_revision":candidate["head"]},
        "source_state": {"status": candidate["status"], "diff_sha256": candidate["diff_sha256"],
                         "changed_file_sha256": changed_hashes},
        "binary": binary_record, "browser": browser_record,
        "managed_assets": managed_asset_manifest_record(repo),
        "environment": {"os":platform.system(), "release":platform.release(), "architecture":platform.machine(),
                        "capabilities":capabilities},
        "inventory_sha256": hashlib.sha256(inventory_path.read_bytes()).hexdigest(),
        "scratch_cleanup": {"root": str(temp), "retained": scratch_retained,
                            "leftover_paths": scratch_leftovers,
                            "warning": scratch_cleanup_warning,
                            "detached_workers": detached_workers,
                            "observation_complete": detached_worker_settlement.get("observation_complete") is True,
                            "observation_errors": detached_worker_settlement.get("observation_errors") or [],
                            "unverified_commands": unverified_commands},
        "results": results, "findings": decision_failures,
        "capability_gaps": capability_gaps,
        "process_observation_probe": observation_gap,
        "post_publish_handoff": {"npm_freshness":"PENDING", "website_freshness":"PENDING",
                                  "part_of_pre_release_decision":False},
        "decision":"PASS" if full_pass else "INCOMPLETE"
    }
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    print(f"qa-full-sweep: {report['decision']} ({output})")
    if errors:
        raise SystemExit(1)


if __name__ == "__main__":
    main()

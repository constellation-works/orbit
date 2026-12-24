"""Process observation sources shared by the supervisor program and the outer harness."""

from __future__ import annotations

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
# (reason, errno or None) for each read that failed other than by finding the
# process gone. A caller clears it before a read and treats any entry as an
# unknown observation.
DARWIN_DENIED = []

def _darwin_refused(what, pid):
    code = ctypes.get_errno()
    if code != errno.ESRCH:
        cause = os.strerror(code) if code else "short read"
        DARWIN_DENIED.append((f"{what} for process {pid} failed: {cause}", code))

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
        words = [word.decode(errors="replace") for word in rest.split(b"\0")[:max(argc, 0)]]
        # A long interpreter path keeps only its end, so it cannot push the
        # arguments that identify a worker past the length cut.
        if words and len(words[0]) > 160:
            words[0] = "..." + words[0][-157:]
        return " ".join(words).strip()[:240]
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
        DARWIN_DENIED.append(("process listing failed", None))
        return None
    pids = (ctypes.c_int * (count // 4 + 64))()
    got = lib.proc_listpids(1, 0, pids, ctypes.sizeof(pids))
    if got <= 0:
        DARWIN_DENIED.append(("process listing failed", None))
        return None
    if got >= ctypes.sizeof(pids):
        # A full buffer may have dropped entries.
        DARWIN_DENIED.append(("process listing truncated", None))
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

def darwin_group_states(pgrp):
    # {pid: state} of every process listed in group pgrp, read through the
    # short info that stays readable for other users' processes. A listed
    # zombie (or one already gone) answers ESRCH and reads "Z". None when the
    # listing or any member read failed: an incomplete group is unknown.
    lib = _libproc_handle()
    if lib is None:
        return None
    pids = (ctypes.c_int * 4096)()
    got = lib.proc_listpids(2, pgrp, pids, ctypes.sizeof(pids))
    if got <= 0 or got >= ctypes.sizeof(pids):
        return None
    states = {}
    for pid in pids[:got // 4]:
        if pid > 0:
            info = _darwin_short_info(pid)
            if info is False:
                return None
            states[pid] = "Z" if info is None else info["state"]
    return states
"""

# How this harness observes and signals a process. The supervisor program and
# process.py each run this source in their own namespace, which must provide:
#   _DARWIN_PROC      the loaded _DARWIN_PROC_TABLE names, empty off macOS;
#   _unreadable_read  called with the error whenever _proc_state answers "unknown".
_PROCESS_OBSERVATION = r'''import errno, os, signal, subprocess, sys

class ProcessObservationUnavailable(OSError):
    """A process-table read failed for a reason other than the process being gone.

    What that read would have shown is unknown: never an empty table, a
    missing worker or an exited one (STD-02 R29, STD-03 R29).

    ``refused`` says the system denied the read (EPERM or EACCES), as opposed
    to a read that failed, was truncated or returned a malformed record.
    ``cause_errno`` supplies the errno when the message does not carry one."""

    def __init__(self, *args, cause_errno=None):
        super().__init__(*args)
        code = self.errno if cause_errno is None else cause_errno
        self.refused = code in (errno.EPERM, errno.EACCES)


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
                reason, code = denied[0]
                raise ProcessObservationUnavailable(
                    f"process {pid} is unreadable: {reason}", cause_errno=code)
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
            reason, code = denied[0] if denied else ("libproc listing failed", None)
            raise ProcessObservationUnavailable(
                f"process table is unreadable: {reason}", cause_errno=code)
        return table
    try:
        output = subprocess.check_output(["ps", "-axo", "pid=,ppid=,pgid=,sess="], text=True)
    except (OSError, subprocess.CalledProcessError) as error:
        raise ProcessObservationUnavailable(
            f"process table is unreadable: {error}",
            cause_errno=getattr(error, "errno", None)) from error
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
    except ProcessObservationUnavailable as error:
        _unreadable_read(error)
        return "unknown"
    if info is None or info.get("state") == "Z" or info.get("starttime") != starttime:
        return "gone"
    return "alive"


def _proc_alive(pid, starttime):
    """True only while the same process identity is observed running."""
    return _proc_state(pid, starttime) == "alive"


def _cwd_under(cwd, root):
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


def _worker_record(info):
    """The evidence row of an observed worker, not exited until proven."""
    return {"pid": info["pid"], "pgid": info["pgrp"], "sid": info["sid"],
            "ppid": info["ppid"], "cwd": info["cwd"], "cmdline": info["cmdline"],
            "starttime": info["starttime"], "exited": False}
'''

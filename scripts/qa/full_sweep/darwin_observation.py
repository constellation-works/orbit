"""Process-table reader source for hosts with no /proc (macOS)."""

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

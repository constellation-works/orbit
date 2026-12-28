"""Self-tests of the final group sweep when the host refuses to signal the group."""

from __future__ import annotations

import json
import os
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from unittest import mock

from . import process
from .capabilities import isolated_environment

# Stands in for the supervisor: runs the command, publishes `record` (nothing
# when it is null) with the command's exit code, then exits on its own.
_EXITING_SUPERVISOR = """import json, os, subprocess, sys
completed = subprocess.run({command})
record = json.loads({record!r})
if record is not None:
    record["exit_code"] = completed.returncode
    os.write(int(sys.argv[1]), json.dumps(record).encode() + b"\\n")
"""
# Leaves one live process in its group behind, and names it on stdout.
_LEAVES_A_MEMBER = """import subprocess, sys
member = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"],
                          stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
print(member.pid, flush=True)
os._exit(0)
"""
# Publishes nothing until run() gives up on it and closes the owner pipe.
_OUTLIVES_THE_TIMEOUT = """import os, signal, sys
signal.signal(signal.SIGTERM, signal.SIG_IGN)
os.read(int(sys.argv[2]), 1)
os.write(int(sys.argv[1]), b'{"exit_code": 0, "detached_workers": [], "open_descendants": 0, '
         b'"subreaper": false, "observation_complete": true}\\n')
"""


def _clean_record(**changes):
    return {"detached_workers": [], "open_descendants": 0, "subreaper": False,
            "observation_complete": True, "observation_errors": [], **changes}


def _await_exit(pid):
    """Block until the child has exited, leaving it unreaped."""
    if hasattr(os, "waitid"):
        os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT)
        return
    deadline = time.monotonic() + 5
    while (info := process._proc_identity(pid)) is not None and info["state"] != "Z":
        if time.monotonic() >= deadline:
            raise AssertionError(f"process {pid} did not exit")
        time.sleep(.01)


def group_cleanup_self_test():
    """A refused sweep is verified only for a group shown to have no live member."""
    real_killpg = os.killpg
    refused = PermissionError("fixture cleanup refusal")

    with tempfile.TemporaryDirectory(prefix="orbit-qa-group-cleanup-") as directory:
        temp = Path(directory)
        env = isolated_environment(temp)

        def swept(code=0, *, supervisor=None, leader_exits=True, refusal=refused, **options):
            """run() whose supervisor has exited, unreaped, at the final sweep."""
            def killpg(pgid, sig):
                if sig == signal.SIGKILL and leader_exits:
                    os.kill(pgid, signal.SIGKILL)
                    _await_exit(pgid)
                if refusal is not None:
                    raise refusal
                return real_killpg(pgid, sig)

            patches = {} if supervisor is None else {"_PROCESS_SUPERVISOR": supervisor}
            with mock.patch.dict(vars(process), patches), mock.patch("os.killpg", killpg):
                return process.run(
                    [sys.executable, "-c", f"print('retained stdout'); raise SystemExit({code})"],
                    cwd=temp, env=env, **options)

        def require(name, evidence, *, verified, exit_code, diagnostic=""):
            print(f"group cleanup regression: {name}", flush=True)
            passed = verified and exit_code == 0
            if (evidence["cleanup_verified"] is not verified or evidence["exit_code"] != exit_code
                    or evidence["outcome"] != ("PASS" if passed else "FAIL")
                    or diagnostic not in evidence["stderr"]):
                raise AssertionError(f"{name}: {evidence}")

        # The host's own answer: EPERM on macOS, success on Linux.
        for code in (0, 7):
            require(f"exited-group-host-signal-{code}", swept(code, refusal=None),
                    verified=True, exit_code=code)
            require(f"exited-group-refused-{code}", swept(code), verified=True, exit_code=code)

        require("live-leader-refused", swept(leader_exits=False),
                verified=False, exit_code=None, diagnostic="fixture cleanup refusal")

        leaver = f"[sys.executable, '-c', {_LEAVES_A_MEMBER!r}]"
        survivor = swept(supervisor=_EXITING_SUPERVISOR.format(
            command=leaver, record=json.dumps(_clean_record())))
        try:
            require("live-member-refused", survivor, verified=False, exit_code=None,
                    diagnostic="fixture cleanup refusal")
        finally:
            os.kill(int(survivor["stdout"]), signal.SIGKILL)

        def unreadable(_pgrp):
            raise process.ProcessObservationUnavailable("fixture unreadable process table")

        # An unreadable table, a host that cannot list the group, and a listing
        # that omits the unreaped leader are all unknown.
        for name, observed in (("unreadable-table", unreadable), ("unlisted-group", lambda _pgrp: None),
                               ("leader-not-listed", lambda _pgrp: {})):
            with mock.patch.object(process, "_group_states", observed):
                require(name, swept(), verified=False, exit_code=None, diagnostic="fixture cleanup refusal")

        # The host's reader itself refusing one member leaves the group unknown.
        def refuse_read(_pid):
            raise process.ProcessObservationUnavailable("fixture unreadable member")

        reader = (mock.patch.object(process, "_proc_stat", refuse_read) if os.path.isdir("/proc")
                  else mock.patch.dict(process._DARWIN_PROC, {"_darwin_short_info": lambda _pid: False}))
        member = subprocess.Popen([sys.executable, "-c", "pass"], start_new_session=True)
        try:
            _await_exit(member.pid)
            print("group cleanup regression: unreadable-member", flush=True)
            if not process._group_has_no_live_member(member.pid):
                raise AssertionError("an exited, unreaped leader was not shown to be the whole group")
            with reader:
                if process._group_has_no_live_member(member.pid):
                    raise AssertionError("an unreadable member was taken for an exited one")
        finally:
            member.wait(timeout=5)

        worker = {"pid": os.getpid(), "starttime": 0, "exited": False}
        partial = _clean_record()
        del partial["open_descendants"]
        for name, record, exit_code, diagnostic in (
                ("live-detached-worker", _clean_record(detached_workers=[worker], open_descendants=1), 0,
                 "detached worker still alive"),
                ("incomplete-record-observation", _clean_record(observation_complete=False), 0,
                 "observation incomplete"),
                ("missing-record", None, None, "cleanup record unavailable"),
                ("partial-record", partial, 0, "cleanup record incomplete")):
            program = _EXITING_SUPERVISOR.format(command="sys.argv[4:]", record=json.dumps(record))
            require(name, swept(supervisor=program), verified=False, exit_code=exit_code,
                    diagnostic=diagnostic)

        original_wait = subprocess.Popen.wait
        waits = []

        def expired_first_reap(child, timeout=None):
            waits.append(timeout)
            if len(waits) == 1:
                raise subprocess.TimeoutExpired(child.args, timeout)
            return original_wait(child, timeout=timeout)

        with mock.patch.object(subprocess.Popen, "wait", expired_first_reap):
            require("reap-deadline", swept(), verified=False, exit_code=None,
                    diagnostic="supervisor reap deadline expired")

        require("timed-out", swept(supervisor=_OUTLIVES_THE_TIMEOUT, timeout=.2),
                verified=False, exit_code=None, diagnostic="timeout after")

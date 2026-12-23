"""Process observation, detached-worker settlement and the supervised run()."""

from __future__ import annotations

import errno
import json
import os
import select
import signal
import subprocess
import sys
import threading
import time
from datetime import datetime, timezone
from pathlib import Path

from .supervisor import _DARWIN_PROC, _OUTPUT_LIMIT, _PROCESS_SUPERVISOR, _SUPERVISOR_RESULT_SECONDS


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


def native_execution_refused(evidence):
    """A native certificate needs verified cleanup.

    Exit 0 stays on the record and is not acceptance by itself. A missing
    cleanup flag is the same refusal as an explicit false.
    """
    return not isinstance(evidence, dict) or evidence.get("cleanup_verified") is not True

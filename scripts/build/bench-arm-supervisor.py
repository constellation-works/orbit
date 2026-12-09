#!/usr/bin/env python3
"""Own one benchmark arm until it settles or its parent closes the control pipe."""

import os
import select
import signal
import subprocess
import sys
import time


def stop_owned(child):
    """Signal before reaping so the leader continues to reserve its group ID."""
    for sig in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(child.pid, sig)
        except ProcessLookupError:
            break
        if sig == signal.SIGTERM:
            time.sleep(0.1)
    child.wait()


def main():
    fifo, peak_file, ready_file, *command = sys.argv[1:]
    with open(fifo, "rb", buffering=0) as control:
        with open(ready_file, "w", encoding="utf-8"):
            pass
        if not control.read(1):
            return 143
        child = subprocess.Popen(command, start_new_session=True)
        peak = 0
        cancelled = False
        try:
            while True:
                # WNOWAIT reserves the process-group leader's identity until
                # every signal has been sent, even after the leader exits.
                if os.waitid(os.P_PID, child.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT):
                    break
                ready, _, _ = select.select([control], [], [], 0.05)
                if ready and not control.read(1):
                    cancelled = True
                    stop_owned(child)
                    break
                result = subprocess.run(["ps", "-eo", "pgid=,rss="], capture_output=True, text=True)
                total = sum(int(fields[1]) for line in result.stdout.splitlines()
                            if len(fields := line.split()) == 2 and fields[0] == str(child.pid))
                peak = max(peak, total)
            status = child.wait() if not cancelled else 143
        except BaseException:
            stop_owned(child)
            raise
    with open(peak_file, "w", encoding="utf-8") as output:
        output.write(str(peak))
    return 143 if cancelled else status if status >= 0 else 128 - status


if __name__ == "__main__":
    sys.exit(main())

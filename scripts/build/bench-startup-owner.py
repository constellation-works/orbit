#!/usr/bin/env python3
"""Keep the startup supervisor's identity reserved until it is settled."""

import os
import select
import signal
import subprocess
import sys


def settle(child, control_fd):
    """Wait without reaping until a startup cancellation has been handled."""
    while True:
        if os.waitid(os.P_PID, child.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT):
            return child.wait()
        ready, _, _ = select.select([control_fd], [], [], 0.05)
        if not ready:
            continue
        control = os.read(control_fd, 1)
        if not control:
            return child.wait()
        if control == b"x":
            # The unreaped child still reserves its PID, including if it
            # exited between waitid and kill. No arm has been started.
            try:
                os.kill(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            return child.wait()


def main():
    done, *command = sys.argv[1:]
    try:
        child = subprocess.Popen(command, close_fds=True)
        status = settle(child, 8)
        return status if status >= 0 else 128 - status
    finally:
        with open(done, "w", encoding="utf-8"):
            pass


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Scratch root for guards and self-tests, always outside the checkout.

`docs/standards/check.sh` walks the whole checkout and fails when a directory it is
about to list is gone. `ci-guardrails.sh` runs that check beside the other guards and
the self-tests, so a scratch tree under `.orbit/tmp` that is removed during the walk
fails an unrelated change. Build scratch under `SCRATCH_ROOT` instead:

    tempfile.TemporaryDirectory(prefix="my-suite-", dir=SCRATCH_ROOT)

Run as a script, it prints the root; `ci-guardrails.sh` exports that as TMPDIR to both
guard lanes. `check-self-test-scratch.py` refuses a self-test that uses the checkout.
"""

from pathlib import Path
import tempfile

CHECKOUT = Path(__file__).resolve().parents[2]


def scratch_root():
    """Return the first temp directory outside the checkout.

    TMPDIR may point inside the checkout (`TMPDIR=$PWD/.orbit/tmp`), so fall back to
    /tmp then. Resolved, so paths compare with the resolved checkout where the temp
    directory is a symlink (macOS)."""
    for candidate in (tempfile.gettempdir(), "/tmp"):
        resolved = Path(candidate).resolve()
        if not resolved.is_relative_to(CHECKOUT):
            return resolved
    raise RuntimeError(f"no temporary directory outside the checkout {CHECKOUT}")


SCRATCH_ROOT = scratch_root()


if __name__ == "__main__":
    print(SCRATCH_ROOT)

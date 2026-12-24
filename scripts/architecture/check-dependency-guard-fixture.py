#!/usr/bin/env python3
"""Verify the shared dependency-guard fixture satisfies check-dependency-direction.sh."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile

import dependency_guard_fixture


SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parents[1]


def fixture_parent():
    """Return the first temp directory outside the checkout.

    Fixture trees are built in the system temp directory, never in the checkout.
    docs/standards/check.sh walks the whole repository while this suite runs beside it;
    a tree built under .orbit/tmp was removed mid-walk and failed that check. TMPDIR may
    point inside the checkout (`TMPDIR=$PWD/.orbit/tmp`), so fall back to /tmp then.
    Resolved, so paths compare with the resolved checkout where the temp directory is a
    symlink (macOS)."""
    for candidate in (tempfile.gettempdir(), "/tmp"):
        resolved = Path(candidate).resolve()
        if not resolved.is_relative_to(ROOT):
            return resolved
    raise RuntimeError(f"no temporary directory outside the checkout {ROOT}")


FIXTURE_PARENT = fixture_parent()


def main() -> int:
    """Build the clean fixture tree once and run check-dependency-direction.sh against it."""
    with tempfile.TemporaryDirectory(prefix="dependency-guard-fixture-", dir=FIXTURE_PARENT) as tmp:
        guard, env_updates = dependency_guard_fixture.prepare_guard_workspace(
            Path(tmp),
            guard_source=SCRIPTS / "check-dependency-direction.sh",
        )
        result = subprocess.run(
            ["/bin/bash", str(guard)],
            env=dict(os.environ, **env_updates),
            text=True,
            capture_output=True,
        )
    if result.returncode != 0:
        if result.stdout:
            sys.stdout.write(result.stdout)
        if result.stderr:
            sys.stderr.write(result.stderr)
        print(
            "dependency guard fixture failed: update scripts/architecture/dependency_guard_fixture.py "
            "to match mandatory scan roots in scripts/architecture/check-dependency-direction.sh",
            file=sys.stderr,
        )
        return result.returncode
    print("dependency guard fixture passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

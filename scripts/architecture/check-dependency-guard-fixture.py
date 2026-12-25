#!/usr/bin/env python3
"""Verify the shared dependency-guard fixture satisfies check-dependency-direction.sh."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile

import dependency_guard_fixture

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from guard_scratch import SCRATCH_ROOT


SCRIPTS = Path(__file__).resolve().parent


def main() -> int:
    """Build the clean fixture tree once and run check-dependency-direction.sh against it."""
    with tempfile.TemporaryDirectory(prefix="dependency-guard-fixture-", dir=SCRATCH_ROOT) as tmp:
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

#!/usr/bin/env python3
"""Check authored dashboard JavaScript modules for unresolved identifiers."""

import argparse
from pathlib import Path
import subprocess
import sys


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    args = parser.parse_args()
    root = args.root.resolve()
    dashboard = root / "crates/orbit-web/assets/dashboard"
    if not dashboard.is_dir():
        parser.error(f"dashboard directory missing: {dashboard}")
    # The vendored UMD bundles are third-party scripts, not dashboard modules.
    files = sorted(str(path.relative_to(root)) for path in dashboard.rglob("*.js")
                   if "vendor" not in path.relative_to(dashboard).parts)
    if not files:
        parser.error(f"no dashboard modules found in {dashboard}")
    helper = Path(__file__).with_name("dashboard-free-names.cjs")
    try:
        return subprocess.run(
            ["node", "--expose-internals", str(helper), *files], cwd=root, check=False
        ).returncode
    except OSError as error:
        print(f"dashboard free names: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())

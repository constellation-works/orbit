#!/usr/bin/env python3
"""Verify every scripts/test-* suite outside the non-guard list is invoked by ci-guardrails.sh."""

from pathlib import Path
import re
import sys

import self_test_inventory


SCRIPTS = Path(__file__).resolve().parent
INVOKED_TEST_RE = re.compile(
    r'^[ \t]*(?:run_guard|run_exclusive_guard|start_waiting_guard|run_phase\s+\S+)\s+'
    r'(?:(?:python3|bash|/bin/bash)\s+)?["\']?\$repo_root/scripts/(test-[\w.-]+)["\']?'
    r'(?=\s|$)',
    re.MULTILINE,
)


def invoked_self_tests(guardrails_text: str) -> set[str]:
    """Return `scripts/test-*` filenames used as commands on non-comment runner lines."""
    non_comment = "\n".join(
        line for line in guardrails_text.splitlines()
        if not line.lstrip().startswith("#")
    )
    return set(INVOKED_TEST_RE.findall(non_comment))


def main() -> int:
    """Fail when any `scripts/test-*.{py,sh}` is neither invoked nor in NON_GUARD_TEST_FILES."""
    guardrails = SCRIPTS / "ci-guardrails.sh"
    invoked = invoked_self_tests(guardrails.read_text())
    non_guard = self_test_inventory.NON_GUARD_TEST_FILES
    candidates = {
        path.name
        for path in SCRIPTS.glob("test-*")
        if path.is_file() and path.suffix in (".py", ".sh") and path.name not in non_guard
    }
    unregistered = sorted(candidates - invoked)
    if unregistered:
        for name in unregistered:
            print(
                f"unregistered self-test scripts/{name}: invoke it from scripts/ci-guardrails.sh "
                "or list it in NON_GUARD_TEST_FILES in scripts/self_test_inventory.py",
                file=sys.stderr,
            )
        return 1
    print(
        f"self-test registration guard passed ({len(candidates)} guarded, "
        f"{len(non_guard)} non-guard)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

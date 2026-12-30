#!/usr/bin/env python3
"""Verify every scripts/**/test-* suite outside the non-guard list is invoked by
ci-guardrails.sh and declares the repository paths it reads."""

from fnmatch import fnmatchcase
from pathlib import Path
import re
import sys

import self_test_inventory


SCRIPTS = Path(__file__).resolve().parent
INVOKED_TEST_RE = re.compile(
    r'^[ \t]*(?:run_guard|run_exclusive_guard|start_waiting_guard|run_phase\s+\S+)\s+'
    r'(?:(?:python3|bash|/bin/bash)\s+)?["\']?\$repo_root/scripts/((?:[\w-]+/)*test-[\w.-]+)["\']?'
    r'(?=\s|$)',
    re.MULTILINE,
)
INVENTORY = "scripts/ci/self_test_inventory.py"


def invoked_self_tests(guardrails_text: str) -> set[str]:
    """Return `scripts/`-relative `test-*` paths used as commands on non-comment runner lines."""
    non_comment = "\n".join(
        line for line in guardrails_text.splitlines()
        if not line.lstrip().startswith("#")
    )
    return set(INVOKED_TEST_RE.findall(non_comment))


def declaration_errors(candidates: set[str], inputs: dict) -> list[str]:
    """Return one message per guarded self-test without a usable input declaration."""
    errors = []
    for relative in sorted(candidates - set(inputs)):
        errors.append(
            f"undeclared self-test inputs scripts/{relative}: list the repository paths it "
            f"reads in SELF_TEST_INPUTS in {INVENTORY}")
    for relative in sorted(set(inputs) - candidates):
        errors.append(
            f"stale self-test input declaration {relative}: no guarded scripts/{relative} "
            f"exists; remove it from SELF_TEST_INPUTS in {INVENTORY}")
    for relative in sorted(candidates & set(inputs)):
        patterns = inputs[relative]
        if isinstance(patterns, str) or not patterns or not all(
                isinstance(pattern, str) and pattern for pattern in patterns):
            errors.append(
                f"invalid self-test input declaration scripts/{relative}: give a non-empty "
                f"tuple of path globs in SELF_TEST_INPUTS in {INVENTORY}")
        elif not any(fnmatchcase(f"scripts/{relative}", pattern) for pattern in patterns):
            errors.append(
                f"self-test input declaration scripts/{relative} omits the suite itself: "
                f"include a glob matching scripts/{relative} in {INVENTORY}")
    return errors


def main() -> int:
    """Fail when a guarded `scripts/**/test-*.{py,sh}` is not invoked or declares no inputs."""
    guardrails = SCRIPTS / "ci-guardrails.sh"
    invoked = invoked_self_tests(guardrails.read_text())
    non_guard = self_test_inventory.NON_GUARD_TEST_FILES
    candidates = self_test_inventory.guarded_self_tests(SCRIPTS.parent)
    unregistered = sorted(candidates - invoked)
    for relative in unregistered:
        print(
            f"unregistered self-test scripts/{relative}: invoke it from "
            "scripts/ci/ci-guardrails.sh or list it in NON_GUARD_TEST_FILES in "
            f"{INVENTORY}",
            file=sys.stderr,
        )
    errors = declaration_errors(candidates, self_test_inventory.SELF_TEST_INPUTS)
    for error in errors:
        print(error, file=sys.stderr)
    if unregistered or errors:
        return 1
    print(
        f"self-test registration guard passed ({len(candidates)} guarded and declared, "
        f"{len(non_guard)} non-guard)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

"""Shared inventory of `scripts/test-*` files outside `ci-guardrails.sh`.

Both `check-self-test-registration.py` (run in `make ci-guards`) and
`test-ci-fast-guards.py` read `NON_GUARD_TEST_FILES` from here so there is a
single definition of non-guard `test-*` files (bench/manual fixtures and
JSON allowlists).
"""

NON_GUARD_TEST_FILES = frozenset({
    "test-bench-compiler-cache.py",
    "test-codeql-path-barriers.py",
    "test-desktop-advisories.py",
    "test-shell-waits-allowlist.json",
    "test-child-runner-allowlist.json",
    "test-state-backup.py",
    "test-visual-fixture-server.py",
})

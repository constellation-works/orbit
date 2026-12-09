"""Shared inventory of `scripts/**/test-*` files outside `ci-guardrails.sh`.

Both `check-self-test-registration.py` (run in `make ci-guards`) and
`test-ci-fast-guards.py` read `NON_GUARD_TEST_FILES` from here so there is a
single definition of non-guard `test-*` files (bench/manual fixtures and
JSON allowlists). Entries are paths relative to `scripts/`, so a same-named file
in another group is not exempt.
"""

NON_GUARD_TEST_FILES = frozenset({
    "build/test-bench-compiler-cache.py",
    "codeql/test-codeql-path-barriers.py",
    "release/test-desktop-advisories.py",
    "test-guards/test-shell-waits-allowlist.json",
    "test-guards/test-child-runner-allowlist.json",
    "qa/test-state-backup.py",
    "dashboard/test-visual-fixture-server.py",
})

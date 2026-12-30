"""Shared inventory of `scripts/**/test-*` files and the repository paths each reads.

`check-self-test-registration.py` (run in `make ci-guards`) and
`test-ci-fast-guards.py` read `NON_GUARD_TEST_FILES` from here so there is a
single definition of non-guard `test-*` files (bench/manual fixtures and
JSON allowlists). Entries are paths relative to `scripts/`, so a same-named file
in another group is not exempt.

`SELF_TEST_INPUTS` declares, per guardrails self-test, the repository paths it
reads. The hosted CI guardrails job (`ci-guardrails.sh --guards-core` with
`CI_SELF_TESTS=changed`) runs `--select` over the changed paths that
`ci-self-test-inputs.sh` classifies as self-test inputs, and skips every
self-test whose declaration matches none of them. Patterns are Bash `case`
globs: `*` also matches `/`. Most self-tests claim `scripts/*`, because the suites share helpers there. Over-claiming costs a run; under-claiming skips a
self-test whose input changed, so a declaration lists every path the self-test,
its helpers or the scripts it executes read from the checkout.
"""

from fnmatch import fnmatchcase
from pathlib import Path
import sys

NON_GUARD_TEST_FILES = frozenset({
    "build/test-bench-compiler-cache.py",
    "codeql/test-codeql-path-barriers.py",
    "release/test-desktop-advisories.py",
    "test-guards/test-shell-waits-allowlist.json",
    "test-guards/test-child-runner-allowlist.json",
    "qa/test-state-backup.py",
    "dashboard/test-visual-fixture-server.py",
})

SCRIPTS = ("scripts/*",)
# Cargo and the toolchain configuration a real or stubbed Cargo run reads.
TOOLCHAIN = (
    "Cargo.toml", "Cargo.lock", ".cargo/*", "rust-toolchain.toml", "rustfmt.toml",
    "desktop/rustfmt.toml", "clippy.toml", ".config/nextest.toml",
)
STANDARDS = ("docs/standards/*", "AGENTS.md", "CLAUDE.md")
PLUGIN_PACKAGE = ("plugin/*", "npm/*", ".agents/*", ".claude-plugin/*", "server.json")
TASK_PILOT = ("crates/orbit-core/assets/activities/task_pilot.yaml",
              "docs/design/task-pilot/specs/instruction-core.md")
RELEASE_READINESS = "docs/development/examples/release-readiness/scripts/release-readiness.yaml"
RELEASE_PREP = "docs/development/examples/release-readiness/auto_tasks/release-prep.yaml"
RB_15 = "docs/runbooks/RB-15-release.md"

SELF_TEST_INPUTS = {
    "architecture/test-check-architecture-map.py": (*SCRIPTS, *TOOLCHAIN),
    # Fixture trees and generated cargo stub; the VCS directory layout is scanned.
    "architecture/test-check-dependency-direction.py": (
        "scripts/architecture/test-check-dependency-direction.py",
        "scripts/architecture/check-dependency-direction.sh",
        "scripts/architecture/dependency_guard_fixture.py",
        "scripts/architecture/dependency_guard_batches.py",
        "scripts/architecture/app_order.py",
        "scripts/architecture/rust_source.py",
        "scripts/architecture/check-architecture-ratchet.py",
        "scripts/ci/guard_scratch.py",
        "crates/orbit-engine/src/executor/automation/vcs/*",
    ),
    "architecture/test-check-too-many-arguments.py": (*SCRIPTS, *TOOLCHAIN),
    # Also runs the checker over the real workspace manifests.
    "architecture/test-check-sandbox-test-support.py": (*SCRIPTS, *TOOLCHAIN),
    "architecture/test-check-unused-dependencies.py": (*SCRIPTS, *TOOLCHAIN),
    "architecture/test-report-runtime-layers.py": SCRIPTS,
    "assets/test-auto-task-body-history.py": (*SCRIPTS, *TOOLCHAIN, "Makefile"),
    "assets/test-check-instruction-size.py": SCRIPTS,
    "build/test-bench-build-budget.py": (*SCRIPTS, *TOOLCHAIN, "Makefile"),
    # Drives the real Makefile.
    "build/test-build-budget.sh": (*SCRIPTS, *TOOLCHAIN, "Makefile", RB_15),
    "build/test-compiler-cache-namespaces.sh": (*SCRIPTS, *TOOLCHAIN),
    "build/test-compiler-cache.sh": (*SCRIPTS, *TOOLCHAIN, "Makefile"),
    "build/test-cpu-utilisation.py": (*SCRIPTS, *TOOLCHAIN, "Makefile"),
    "build/test-gitignore-bytecode.py": (*SCRIPTS, ".gitignore"),
    "ci/test-check-nextest-partitions.py": (*SCRIPTS, *TOOLCHAIN),
    "ci/test-check-self-test-scratch.py": SCRIPTS,
    "ci/test-ci-await-jobs.py": (*SCRIPTS, *TOOLCHAIN),
    "ci/test-ci-download-artifact.py": SCRIPTS,
    "ci/test-ci-download-verified.py": (*SCRIPTS, *TOOLCHAIN, ".github/workflows/ci.yml"),
    # The guardrails, input-classifier and vendored-standards fixtures copy
    # the Makefile, docs, plugin package files and ci.yml from the checkout.
    "ci/test-ci-fast-guards.py": (
        *SCRIPTS, *TOOLCHAIN, *STANDARDS, *PLUGIN_PACKAGE, "Makefile", ".github/workflows/*",
        "docs/*", "RELEASING.md", "install.sh",
        "crates/orbit-engine/tests/engine/pr_landing/infrastructure/fixtures/legacy-codeql.yml",
        *TASK_PILOT,
    ),
    "ci/test-ci-lint-affected.py": (*SCRIPTS, *TOOLCHAIN, "Makefile"),
    "ci/test-ci-p90.py": SCRIPTS,
    "ci/test-ci-repack-nextest.py": (*SCRIPTS, *TOOLCHAIN),
    "ci/test-ci-test-affected.py": (
        *SCRIPTS, *TOOLCHAIN, "Makefile", ".github/workflows/*", "plugin/*", "server.json",
        RB_15, RELEASE_READINESS,
    ),
    "ci/test-ci-workspace-cache.py": (*SCRIPTS, *TOOLCHAIN),
    "ci/test-pr-state-workflows.py": (
        *SCRIPTS, *TOOLCHAIN, "Makefile", ".github/workflows/*",
        "crates/orbit-engine/tests/engine/pr_landing/infrastructure/fixtures/legacy-codeql.yml",
    ),
    "ci/test-security-review-trial.py": (
        *SCRIPTS, ".github/workflows/security-review-record.yml"),
    "ci/test-website-workflow.py": (*SCRIPTS, ".github/workflows/website-check.yml"),
    "codeql/test-codeql-extension-schema.py": (*SCRIPTS, ".github/codeql/*"),
    # Runs ci-guardrails.sh --fast over copies of the docs, standards and
    # task-pilot activity.
    "codeql/test-codeql-production-paths.py": (
        *SCRIPTS, *TOOLCHAIN, *STANDARDS, ".github/codeql/*", "docs/*", "RELEASING.md",
        "Makefile", *TASK_PILOT,
    ),
    "codeql/test-codeql-rust-local.py": (
        *SCRIPTS, *TOOLCHAIN, "Makefile", ".github/codeql/*", "plugin/skills/orbit-setup/*",
    ),
    "dashboard/test-check-dashboard-css-literals.py": SCRIPTS,
    "dashboard/test-check-dashboard-last-item-stretch.py": SCRIPTS,
    "dashboard/test-dashboard-free-names.py": SCRIPTS,
    "dashboard/test-refresh-dashboard-vendor.py": (*SCRIPTS, "npm/*"),
    "dashboard/test-web-memory-soak.py": SCRIPTS,
    "dev/test-cleanup-branches.sh": (*SCRIPTS, "Makefile"),
    "dev/test-cross-revision-check.sh": (*SCRIPTS, *TOOLCHAIN),
    "docs/test-check-design-doc-paths.py": SCRIPTS,
    "docs/test-generate-doc-indexes.py": (*SCRIPTS, "Makefile"),
    "history/test-agent-corpus.py": SCRIPTS,
    "mcp/test-smoke-claude-mcp.py": SCRIPTS,
    "pilot-fixtures/test-pilot-fixtures.py": (*SCRIPTS, *TASK_PILOT),
    "plugins/test-parent-declaration-check.py": (
        *SCRIPTS, "crates/orbit-core/assets/skills/orbit/references/task-authoring-new-files-rust.md",
        "plugin/skills/orbit/references/task-authoring-new-files-rust.md",
    ),
    "plugins/test-validate-agent-plugin.sh": (*SCRIPTS, "plugin/*", "npm/*", ".claude-plugin/*"),
    "plugins/test-validate-codex-plugin.sh": (*SCRIPTS, "plugin/*", ".agents/*"),
    "portability/test-linux-gated-test-items.py": (*SCRIPTS, *TOOLCHAIN),
    "portability/test-openpty-portability.py": (*SCRIPTS, *TOOLCHAIN),
    "portability/test-windows-portability.py": (*SCRIPTS, *TOOLCHAIN),
    # Its fixture self-test keeps the lane-wide rule in ci-guardrails.sh:
    # any self-test input runs it. The declaration records what it reads.
    "qa/test-qa-full-sweep.py": (
        *SCRIPTS, *TOOLCHAIN, *STANDARDS, *PLUGIN_PACKAGE, "Makefile", ".github/workflows/*",
        "install.sh", RELEASE_READINESS, *TASK_PILOT,
    ),
    "qa/test-wsl2-smoke.py": (*SCRIPTS, "npm/*"),
    "release/test-check-npm-package.py": (*SCRIPTS, *TOOLCHAIN, "npm/*", "server.json"),
    "release/test-installer-security.sh": (*SCRIPTS, "install.sh", "npm/*"),
    "release/test-make-install.py": (*SCRIPTS, *TOOLCHAIN, "Makefile"),
    "release/test-mcp-registry-publish-workflow.sh": (
        *SCRIPTS, ".github/workflows/publish-mcp-registry.yml", "npm/*", "server.json",
    ),
    "release/test-release-breaking-changes.py": (*SCRIPTS, *TOOLCHAIN),
    "release/test-release-promotion.py": (*SCRIPTS, *TOOLCHAIN, "RELEASING.md", RB_15),
    # Copies the manifest's inputs, compares selectors with RELEASING.md and the
    # release-prep example, and runs the QA sweep's native-evidence helpers
    # against the checkout, so it reads what that sweep reads.
    "release/test-release-readiness-adapter.py": (
        *SCRIPTS, *TOOLCHAIN, *STANDARDS, *PLUGIN_PACKAGE, "Makefile", ".github/workflows/*",
        "install.sh", "RELEASING.md", RELEASE_READINESS, RELEASE_PREP, *TASK_PILOT,
    ),
    "release/test-release-candidate.py": (
        *SCRIPTS, *TOOLCHAIN, ".github/workflows/release.yml",
    ),
    "release/test-release-workflow.py": (
        *SCRIPTS, *TOOLCHAIN, "Makefile", ".github/workflows/release.yml",
        ".github/workflows/smoke-npm-install.yml", "install.sh", "npm/*", "server.json",
    ),
    "rust-style/test-audit-panics.py": (*SCRIPTS, *TOOLCHAIN),
    "rust-style/test-check-parent-module-imports.py": SCRIPTS,
    "rust-style/test-check-source-style-diff.py": (*SCRIPTS, *TOOLCHAIN, "Makefile"),
    "rust-style/test-fix-impl-order.py": (*SCRIPTS, *TOOLCHAIN, "Makefile"),
    "rust-style/test-fix-super-super.py": (*SCRIPTS, *TOOLCHAIN, "Makefile"),
    "rust-style/test-rust-source-order.py": (*SCRIPTS, *TOOLCHAIN),
    "test-guards/test-unit-test-inventory.py": (*SCRIPTS, *TOOLCHAIN, RB_15),
}


def guarded_self_tests(scripts_root: Path) -> set[str]:
    """Return `scripts/`-relative `test-*.{py,sh}` files outside NON_GUARD_TEST_FILES."""
    return {
        path.relative_to(scripts_root).as_posix()
        for path in (*scripts_root.glob("test-*"), *scripts_root.glob("*/test-*"))
        if path.is_file() and path.suffix in (".py", ".sh")
    } - NON_GUARD_TEST_FILES


def select_self_tests(paths, inputs=None, self_tests=None):
    """Return the self-tests whose declared inputs match a changed path.

    `paths` are repository-relative self-test inputs. Returns None, meaning run
    every self-test, when a path matches no declaration or a self-test in
    `self_tests` has none (a new suite not yet declared).
    """
    inputs = SELF_TEST_INPUTS if inputs is None else inputs
    if self_tests is not None and set(self_tests) - set(inputs):
        return None
    selected = set()
    for path in paths:
        claimants = {
            name for name, patterns in inputs.items()
            if any(fnmatchcase(path, pattern) for pattern in patterns)
        }
        if not claimants:
            return None
        selected |= claimants
    return selected


def main(argv) -> int:
    """`--select FILE`: print the selected self-tests for NUL-separated paths, or `all`."""
    if len(argv) != 2 or argv[0] != "--select":
        print("usage: self_test_inventory.py --select PATHS_FILE", file=sys.stderr)
        return 2
    paths = [path for path in Path(argv[1]).read_text().split("\0") if path]
    selected = select_self_tests(
        paths, self_tests=guarded_self_tests(Path(__file__).resolve().parents[1]))
    print("all" if selected is None else "\n".join(sorted(selected)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))

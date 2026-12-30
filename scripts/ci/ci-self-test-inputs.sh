# Classify one changed path for ci-guardrails.sh. The caller handles the
# core and QA carve-outs (the removed-labels allowlist and the unit-test
# baseline) and owns Git discovery and fallback.

# .gitignore feeds the bytecode/dotenv ignore fixture, server.json feeds the QA
# npm fixture, RB-15 feeds the release-promotion fixture, and the
# release-readiness manifest and release-prep example feed the adapter
# self-test. A change to any of them runs the corresponding self-test.
is_self_test_input() {
  case "$1" in
    scripts/* | .github/* | Makefile | .gitignore | .cargo/* | Cargo.toml | Cargo.lock | \
      rust-toolchain.toml | rustfmt.toml | desktop/rustfmt.toml | clippy.toml | \
      .config/nextest.toml | \
      crates/orbit-engine/tests/engine/pr_landing/infrastructure/fixtures/legacy-codeql.yml | \
      crates/orbit-engine/src/executor/automation/vcs/* | \
      install.sh | RELEASING.md | docs/runbooks/RB-15-release.md | \
      docs/standards/* | AGENTS.md | CLAUDE.md | \
      plugin/* | npm/* | .agents/* | .claude-plugin/* | scripts/pilot-fixtures/* | \
      crates/orbit-core/assets/skills/orbit/references/task-authoring-new-files-rust.md | \
      crates/orbit-core/assets/activities/task_pilot.yaml | \
      docs/design/task-pilot/specs/instruction-core.md | \
      server.json | \
      docs/development/examples/release-readiness/scripts/release-readiness.yaml | \
      docs/development/examples/release-readiness/auto_tasks/release-prep.yaml)
      return 0
      ;;
    *) return 1 ;;
  esac
}

---
type: context
summary: "Guide to developing Orbit: branching, pre-handoff checks, hosted PR scopes, and a link to the development reference."
last_validated: 2026-12-10
created_date: 2026-03-15
---

# Developing Orbit

This guide gives Orbit contributors the branching rule, pre-handoff checks and hosted pull-request scopes, and links to the [development reference](development/README.md).

## Branching and pre-handoff checks

Task pull requests target `agent-main` (Orbit's integration branch). `main` takes releases and hotfixes only.

Before handing off a diff, run:

- `make ci-guards` (static repository guards, with no build or network).
- `cargo fmt --all -- --check`, plus `rustfmt --check --edition <crate edition>` on each changed test `.rs` file.
- `make ci-lint-affected`, when a workspace crate changed.
- The tests of the behaviour you changed, plus any conditional target the change needs (`make goldens`, `make docs-index`, or `make check-ci-macos`).

A `no-diff-expected` task (a task whose brief expects no repository diff) runs no workspace gates or validation commands. It runs only the commands its brief requires.

There is no local full-suite run. [Validation and CI](development/validation-and-ci.md#validation-and-ci) gives the full rules.

## Hosted pull-request scope

Hosted CI selects a scope from the paths a pull request changes.

| Scope | Matching paths | What runs |
|---|---|---|
| `docs` | Ordinary Markdown only: outside `crates/` and `plugin/`, not read by Cargo tests via `FILE_READERS`, and not a CI self-test input such as `RELEASING.md` | `Docs guards` only; test jobs skip, which GitHub counts as passing |
| `affected` | Paths that select workspace crates, either under `crates/` or through a declared test input such as `docs/design/auto-tasks/1_overview.md` (which selects the same crates as `orbit-core`) | Tests of those crates, their reverse dependents and the always-run crates |
| `full` | Shared build or test inputs such as `Cargo.toml` or `scripts/`, or any other combination | The whole test suite |

The required pull-request checks (`Check / Clippy / Test` and `Test shard 1/3`, `2/3` and `3/3`) gate formatting, lint, rustdoc, goldens and tests for the scope that applies. Repair any red check in the PR. [Hosted CI](development/hosted-ci.md#narrow-a-run-with-change-scope) gives the scope rules.

## Reference pages

See [Development reference](development/README.md) for the full list of development reference pages by subject, including the validation guides, and for how job runs record build provenance.

## Moved sections

- <a id="safe-mutable-cli-fixtures"></a>Safe Mutable CLI Fixtures is now in [QA](development/qa.md#safe-mutable-cli-fixtures). The anchor stays because the vendored STD-03 exemplars cite it.
- <a id="tests-that-submit-pipeline-runs"></a>Tests that submit pipeline runs is now in [Testing](development/testing.md#tests-that-submit-pipeline-runs). The anchor stays because the vendored STD-03 exemplars cite it.
- <a id="tests-that-depend-on-host-process-visibility"></a>Tests that depend on host process visibility is now in [Testing](development/testing.md#tests-that-depend-on-host-process-visibility). The anchor stays because the vendored STD-04 exemplars cite it.

---
type: context
summary: Guide to developing Orbit, with one row per development reference page.
last_validated: 2026-12-10
---

# Developing Orbit

Task pull requests target `agent-main`; `main` takes releases and hotfixes only.
Before handing off a diff, run `make ci-guards`, `cargo fmt --all -- --check` and `rustfmt --check --edition <crate edition>` on each changed test `.rs` file, plus `make ci-lint-affected` when a workspace crate changed. Then run the tests of the behaviour you changed, and the conditional targets the change needs (`make goldens`, `make docs-index`, `make check-ci-macos`). A `no-diff-expected` task runs no workspace gates or validation commands; it runs only the commands its brief requires. There is no local full-suite run. Hosted PR scope follows the changed paths: a `docs` PR (ordinary Markdown only — outside `crates/` and `plugin/`, not read by Cargo tests via `FILE_READERS`, and not a CI self-test input such as `RELEASING.md`) runs only `Docs guards` and skips the test jobs, which GitHub counts as passing; an `affected` PR — a change that selects workspace crates, either by touching `crates/` paths or by touching a declared test input that selects crates without touching `crates/` (for example `docs/design/auto-tasks/1_overview.md` selects the same crates as an `orbit-core` change) — runs the tests of those crates, their reverse dependents and the always-run crates; a `full` PR, which touches shared build or test inputs such as `Cargo.toml` or `scripts/`, runs the whole suite. The required PR checks (Check / Clippy / Test and Test shard 1/3, 2/3 and 3/3) gate formatting, lint, rustdoc, goldens and tests for the scope that applies, and a red check is repaired in the PR. [Validation and CI](development/validation-and-ci.md#validation-and-ci) gives the full rules, and [Hosted CI](development/hosted-ci.md#narrow-a-run-with-change-scope) gives the scope rules.

| Topic | Covers |
|---|---|
| [Overview](development/README.md) | Entry point, and the build record each job run stores |
| [Operating model](development/operating-model.md) | Tasks and delivery, standards, designs, agent rules and companion tools, each linked to its owner |
| [Validation and CI](development/validation-and-ci.md) | Pre-handoff checks, pilot origin fixtures, affected-test selection, required validation commands, failure diagnostics and base reruns |
| [Hosted CI](development/hosted-ci.md) | How PR checks split across jobs, getting a result for an `agent-main` SHA, PR test selection, the CI budget handoff |
| [CI build caches](development/ci-build-caches.md) | How hosted CI caches Rust dependencies and workspace outputs, which changes rebuild them, the cache seeders and their measurements |
| [Processes](development/processes.md) | Filesystem writes, child processes, and owner and provider cancellation |
| [QA](development/qa.md) | Isolated fixtures that change Orbit state, manual QA from a managed lane, scripted dashboard QA |
| [Testing](development/testing.md) | Which tests may be added, loaded hosts, scoped clocks, process fixture cleanup, process visibility, macOS temp paths, test process environment, authorization coverage, dashboard HTTP fixtures, coverage |
| [Deferred sandbox validation](development/deferred-sandbox-validation.md) | Handing off an affected-test gate that deferred sandbox tests, and how Orbit checks and replays it |
| [Dashboard refresh reads](development/dashboard-refresh-reads.md) | What the dashboard's waiting-count and chrome refreshes read, and how to measure a change |
| [Browser checks](development/browser-checks.md) | Browser checks on a prepared host, website changelog validation, the MCP Apps prototype, the desktop app |
| [Toolchain](development/toolchain.md) | Workspace-local toolchains, MSRV, Windows, cargo-deny, vendored dashboard JavaScript, leaf step diagnostics |

## Moved sections

- <a id="safe-mutable-cli-fixtures"></a>Safe Mutable CLI Fixtures is now in [QA](development/qa.md#safe-mutable-cli-fixtures). The anchor stays because the vendored STD-03 exemplars cite it.
- <a id="tests-that-submit-pipeline-runs"></a>Tests that submit pipeline runs is now in [Testing](development/testing.md#tests-that-submit-pipeline-runs). The anchor stays because the vendored STD-03 exemplars cite it.
- <a id="tests-that-depend-on-host-process-visibility"></a>Tests that depend on host process visibility is now in [Testing](development/testing.md#tests-that-depend-on-host-process-visibility). The anchor stays because the vendored STD-04 exemplars cite it.

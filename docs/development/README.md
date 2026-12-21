---
type: context
summary: "Development reference pages listed by subject, and how job runs record the build that ran them."
created_date: 2026-11-27
---

# Development reference

This page lists every Orbit development reference page by subject for contributors, and explains how job runs record build provenance. For branching, pre-handoff checks and hosted PR scopes, see [Developing Orbit](../DEVELOPMENT.md).

## Reference pages by subject

Pick a subject and open its page. Every page in this folder is listed once.

| Subject | Page | What you find there |
|---|---|---|
| Repository workflow | [Operating model](operating-model.md) | Tasks and delivery, standards, designs, agent rules and companion tools, each linked to its owner |
| Validation and CI | [Validation and CI](validation-and-ci.md) | Pre-handoff checks, affected-test selection, pre-existing failures, Python setup, required validation commands and checks that skip pull requests |
| Validation and CI | [Repository guards](repository-guards.md) | What each guard in `make ci-guards` and `make ci-fast` checks, how the guard runner schedules them, and how to fix a finding |
| Validation and CI | [Validation evidence](validation-evidence.md) | What Orbit records when a required command fails, the validation summary, and when a base rerun proves a red base |
| Validation and CI | [Pilot origin fixtures](pilot-origin-fixtures.md) | Running the task-pilot origin suite and comparing two pilot instructions |
| Validation and CI | [Hosted CI](hosted-ci.md) | How PR checks split across jobs, getting a result for an `agent-main` SHA, PR test selection and the CI budget handoff |
| Validation and CI | [Rust build caches in hosted CI](ci-build-caches.md) | How hosted CI caches Rust dependencies and workspace outputs, which changes rebuild them, cache seeders and measurements |
| Validation and CI | [Deferred sandbox validation](deferred-sandbox-validation.md) | Handing off an affected-test gate that deferred sandbox tests, and how Orbit checks and replays it |
| Dashboard | [Dashboard refresh reads](dashboard-refresh-reads.md) | What the dashboard's waiting-count and chrome refreshes read, and how to measure a change |
| Testing and QA | [Testing](testing.md) | Test process environment, loaded hosts, process visibility, fixture cleanup, authorization coverage, coverage and dashboard HTTP fixtures |
| Testing and QA | [QA](qa.md) | Isolated fixtures that change Orbit state, manual QA from a managed lane and scripted dashboard QA |
| Testing and QA | [Browser checks and the desktop app](browser-checks.md) | Browser checks on a prepared host, website changelog validation, the MCP Apps prototype and the desktop app |
| Code and toolchain | [Filesystem writes and child processes](processes.md) | Rules for filesystem writes, bounded child processes, and recorded owner and provider cancellation |
| Code and toolchain | [Rust toolchain, supply chain and step diagnostics](toolchain.md) | Workspace-local toolchains, MSRV, Windows, cargo-deny, vendored dashboard JavaScript and leaf step diagnostics |
| Release readiness | [Release-readiness examples](examples/release-readiness/README.md) | Disabled auto-task and routine definitions for proving release readiness, plus their evidence contract |
| Security review | [Scoped security review examples](examples/security-review/README.md) | Disabled example and rollout checklist for scoped security review on the frozen delivery review path |

## Run build provenance

New job runs store `build` with the compiled Orbit `version`, full `source_commit`, and `dirty` flag. `orbit run show --json` and `orbit run history --json` expose that record at `.run.build` and `.runs[].build`, respectively. Admission records the submitting build; the winning first start replaces it with the worker's build, and subsequent updates preserve it. Historical rows remain `null`, including after migration or inspection.

`orbit-cli/build.rs` embeds Git identity while compiling the `orbit` binary, watching worktree `HEAD`, branch refs and source changes so an incremental rebuild refreshes it. `main` registers that identity before any store opens. The embed sits on the leaf binary so a provenance refresh recompiles `orbit` alone. Processes that never register (other crates' tests and examples) record unknown provenance: no source commit and `dirty: true`. Builds from source archives without Git record a null source commit. Dirty builds identify their base commit but cannot prove a fix was included. Deployment analysis must use clean run builds and commit ancestry, never the current checkout, semantic version order, or today's installed binary.

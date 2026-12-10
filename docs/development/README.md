---
type: context
summary: "Entry point to the development reference, and how job runs record the build that ran them."
created_date: 2026-11-27
---

# Development reference

Find guidance in [Operating model](operating-model.md), [Validation and CI](validation-and-ci.md), [Hosted CI](hosted-ci.md), [CI build caches](ci-build-caches.md), [Processes](processes.md), [QA](qa.md), [Testing](testing.md), [Deferred sandbox validation](deferred-sandbox-validation.md), [Dashboard refresh reads](dashboard-refresh-reads.md), [Browser checks](browser-checks.md), and [Toolchain](toolchain.md).

See the [release-readiness examples](examples/release-readiness/README.md) for disabled auto-task and routine definitions and their evidence contract.

## Run build provenance

New job runs store `build` with the compiled Orbit `version`, full `source_commit`,
and `dirty` flag. `orbit run show --json` and `orbit run history --json` expose
that record at `.run.build` and `.runs[].build`, respectively. Admission records the submitting build; the winning first
start replaces it with the worker's build, and subsequent updates preserve it.
Historical rows remain `null`, including after migration or inspection.

`orbit-cli/build.rs` embeds Git identity while compiling the `orbit` binary,
watching worktree HEAD, branch refs and source changes so an incremental
rebuild refreshes it. `main` registers that identity before any store opens.
The embed sits on the leaf binary so a provenance refresh recompiles `orbit`
alone. Processes that never register (other crates' tests and examples)
record unknown provenance: no source commit and `dirty: true`. Builds from
source archives without Git record a null source commit. Dirty builds
identify their base commit but cannot prove a fix was included. Deployment
analysis must use clean run builds and commit ancestry, never the current
checkout, semantic version order, or today's installed binary.

---
type: context
summary: "Architecture map for orbit-engine: what it owns, main modules, dependencies and entry points."
last_validated: 2026-12-20
tags: [architecture, orbit-engine]
created_date: 2026-11-08
---

# orbit-engine

## What it owns

Executes activities/jobs: template rendering, retries, subprocess + tool-aware automation, CLI agent runner; candidate identity, reviewer repair commits, `pr_open`/`pr_complete` rechecks, CI evidence (`ci_log_signature`).

## Main modules and types

`activity_job` (`dispatcher`, `job_executor`, `cli_runner`, `crew`, `audit_writer`), `executor`, `context` (`RuntimeHost`), `template`, `condition`. See ``crates/orbit-engine/src/lib.rs``.

## Dependencies

- Depends on (internal, production): `orbit-agent`, `orbit-common`, `orbit-exec`, `orbit-store`, `orbit-tools`, `orbit-types`.
- Depended on by: `orbit-core`, `orbit-runtime`.

Enforced by `scripts/architecture/check-dependency-direction.sh`; table in `ARCHITECTURE.md`.

## Entry points

Start reading at `crates/orbit-engine/src/lib.rs`.

Design intent: [docs/design/activity-job/](../../docs/design/activity-job/) — this page describes the code as it is; the design folder holds intent.

## Module layout

How the modules under `crates/orbit-engine/src/` split. The dependency guard, the compatibility shims and the crate-root `tests/engine/` binary are in the [crate guide](../../crates/orbit-engine/AGENTS.md).

Activity-job helpers declare the host capabilities they use. Script steps use `Dispatch` and plugin broker startup uses `RunLifecycle`. Whole-job execution and activity dispatch compose the capabilities through `RuntimeHost`.

- `orbit_agent` is used in `activity_job::cli_runner`, `activity_job::audit_writer`, and `activity_job::sqlite_sink`; the crate root also re-exports `provider_supports_continuity`.
- `activity_job::cli_runner::supervisor/` runs provider children on `orbit_common::process::supervisor`, which owns the wait loop, pipe workers and stdin writer. It keeps only the engine's side: the provider request and hooks (`spawn.rs`), the rolling head/tail capture with redaction and protocol tail (`capture.rs`), and the per-line trace events of its output sink (`output.rs`). Its sibling `tests/` files mirror those concerns.
- `activity_job::cli_runner::orchestrator/` splits provider dispatch under `activity_job/cli_runner/orchestrator/dispatch/` into tool/context preparation, provider envelope/environment/argv and sandbox admission, subprocess supervision, and post-run persistence and completion, with the public entry wrapper in `entry.rs`, child environment helpers in `environment.rs`, and audit/output helpers in `evidence.rs`.
- `activity_job::job_executor::recovery/` groups step recovery retries, decisions, invocation, bounded input, repair commits, evidence and observation. The job-level final recovery hook is under `activity_job/job_executor/final_recovery/`, split into types, input construction, orchestration, decision admission, and settlement/evidence helpers.
- `executor/automation/vcs/freshness/` separates PR rebasing, interrupted-rebase recovery, divergence and certified checkpoint lookup; `mod.rs` re-exports the existing VCS surface.
- `executor/automation/vcs/operations/` keeps private operation identifiers and merge audit attribution in pure value modules. The host adapter still reaches typed dispatch, quota accounting, process execution, push retries and the PR operation family under `executor/automation/vcs/operations/pr/` (queries, create, merge, branch/close mutations, body edits, labels, and ready transitions). `executor/automation/vcs/candidate_resume/` separates candidate lookup from applying and recording a resume; required candidate validation remains in `candidate_validate.rs`.
- `executor/automation/vcs/landing/` splits the owner's handoff landing by phase; failed hosted-check classification lives in `executor/automation/vcs/checks/`, shared by landing, PR auto-fix and completion, base refresh and claim; `executor/automation/vcs/pr/complete/` splits PR completion the same way. `executor/automation/vcs/pr/auto_fix/` separates admission and stop verdicts, check classification, repair evidence, published-head adoption, and local publication; `executor/automation/vcs/pr/open/` separates create-or-reuse, templates, superseded PR closure, evidence, and lookup/output projection. `executor/automation/vcs/base/` groups the modules that keep a delivery current with its base, and `executor/automation/vcs/required/` runs a required validation command, keeps its bounded output and evidence, and judges a result once for the owner's delivery path and a claimed leaf (`judgment.rs`: base comparison, known red, failing-test replay, typed failure).
- `executor/automation/vcs/pr/delivery/` separates delivery identity from check state; `executor/automation/vcs/git/` separates command execution, fetch and timeout budgets.
- Functions in `executor/automation/` declare the host capabilities used by their call paths. Only the action dispatchers `execute_action` and `execute_engine_action`, which reach every capability, keep `RuntimeHost`. Local Git commands use delivery inputs from `RuntimeHostRunSettings`.
- For branch publication, `EngineHost` supplies a `git::Reader` and admits a separate `git::Writer` against the executing run. The engine keeps the lease decision, re-reads the branch after integration and confirms ambiguous pushes before deciding whether to retry. The [core adapter](../../crates/orbit-core/src/adapter/engine_host/automation/version_control/git/mod.rs) resolves revisions, reads exact status bytes for commit conflict checks and runs each push attempt after a fresh authority check.
- The `GitCommit` action passes a `git::IndexWriter` to the commit scope. It selects exact paths, authorship and the message. The `GitRebase` action passes a `git::Rewriter` through preparation, base advances and recovery. The engine decides when a reset or abort is justified. Both ports receive a single operation and its budget. Scratch captures use their own isolated index.
- [Supervised Git commands](../../crates/orbit-exec/src/git.rs) share one argument and environment policy across core and engine. The engine selects timeouts from the active budget and any tighter deadline. Custom hosts retain the local reader and private operation transport. Worktree, candidate, validation and recovery code still uses the engine's compatibility helpers.

PR completion borrows a single `pr::Reader` from the executing run's `EngineHost` when building the poll driver. The query, opaque answer and reader contract live in `context::pr_observation`, below the executor. The status view receives only that reader. It returns typed facts to the existing pin and recovery checks. Hosts that supply only the private VCS operation use the same status decoder through `pr::HostReader`. Identity-only waits and landing keep their existing call paths.

## RuntimeHost capability triples

Each `RuntimeHost` capability trait has one definition file, one production `EngineHost` implementation file, and one test-support default macro file. Adding or changing a required method (no default body) touches all three files with the same `<trait>` name; a trait method with a default body, or a body-only adapter edit that keeps the trait surface unchanged, touches only the file it edits.

| Capability trait | Definition | `EngineHost` impl | Test-support defaults |
|---|---|---|---|
| `Dispatch` | `crates/orbit-engine/src/context/hosts/runtime_host/dispatch.rs` | `crates/orbit-core/src/adapter/engine_host/runtime_host/host/dispatch.rs` | `crates/orbit-engine/src/test_support/host/dispatch.rs` (`__orbit_test_host_dispatch`) |
| `HostEnvironment` (+ `RuntimeHostRunSettings`) | `crates/orbit-engine/src/context/hosts/runtime_host/environment.rs` (`HostEnvironment`); `crates/orbit-engine/src/context/hosts/runtime_host/mod.rs` (`RuntimeHostRunSettings`) | `crates/orbit-core/src/adapter/engine_host/runtime_host/host/environment.rs` | `crates/orbit-engine/src/test_support/host/environment.rs` (`__orbit_test_host_environment`, `__orbit_test_host_run_settings`) |
| `RunLifecycle` | `crates/orbit-engine/src/context/hosts/runtime_host/lifecycle.rs` | `crates/orbit-core/src/adapter/engine_host/runtime_host/host/lifecycle.rs` | `crates/orbit-engine/src/test_support/host/lifecycle.rs` (`__orbit_test_host_lifecycle`) |
| `Recovery` | `crates/orbit-engine/src/context/hosts/runtime_host/recovery.rs` | `crates/orbit-core/src/adapter/engine_host/runtime_host/host/recovery.rs` | `crates/orbit-engine/src/test_support/host/recovery.rs` (`__orbit_test_host_recovery`) |
| `ReviewGate` | `crates/orbit-engine/src/context/hosts/runtime_host/review.rs` | `crates/orbit-core/src/adapter/engine_host/runtime_host/host/review.rs` | `crates/orbit-engine/src/test_support/host/review.rs` (`__orbit_test_host_review`) |

Declare all three files upfront when the trait surface changes; recent `Dispatch` additions (`run_script_line`, `load_script_act`, `record_script_act`, `record_resident_conversation_ref`) each widened mid-run onto all three.

The environment row has one exception. `RuntimeHostRunSettings` is defined in the facade `crates/orbit-engine/src/context/hosts/runtime_host/mod.rs`, so a change to its required method declares that file as the definition, with the row's `EngineHost` impl and `__orbit_test_host_run_settings` default files.

## Hosted check dependency order

Modules in `executor/automation/vcs/checks/` import only from lower rows within the directory.

| Responsibility | Modules, lowest row first |
|---|---|
| Shared evidence, Git queries and history | `base_update`, `changed_path`, `failure`, `history`, `log_cache`, `read_wait`, `rerun_request` |
| Workflow job observations | `jobs` |
| Job logs, untouched failures and failure history | `log`, `suspect`, `failure_ledger` |
| Evidence for one check or comparison | `annotations`, `base_tip`, `classify`, `dependency_excerpt`, `rerun_diagnostic` |
| Decisions on a set of checks | `head`, `inherited`, `rerun`, `review_watch` |
| Landing recovery | `recovery` |

Within `rerun`, `conclusion` and `step` sit below `send`, then `unreadable_log`, then `classification` and `plan`. Within `recovery`, `dependency` and `state` sit below `classify`, then `act`. Each `mod.rs` exposes its directory's entry points. The dependency guard checks these module boundaries.

`base_tip` retains matched jobs and the fork point in its typed result. `inherited` uses those observations to verify source attribution. PR completion serializes the result at the history and refresh boundaries.

## Ownership by module

- `activity_job`: v2 activity/job dispatcher, CLI provider runner, job executor, retry/recovery, and audit sinks; imports `condition`, `context`, `executor`, `sandbox_spawn`, `template`, and lower workspace crates.
- `condition`: Expression-based step condition evaluator over `TemplateContext`; imports `template` and `orbit-common` only.
- `context`: `RuntimeHost` capability boundary, dispatch contracts and execution-context primitives; imports lower workspace crates only (never `executor` or `activity_job`).
- `executor`: Built-in deterministic automation and VCS/PR actions invoked by job steps; imports `context`, `sandbox_spawn` (never `activity_job`), and lower workspace crates.
- `sandbox_spawn`: Sandboxed child-process spawn and permanent/transient spawn failure classification; imports `context` only inside the crate plus `orbit-common`, `orbit-exec`, and `orbit-types`.
- `test_support`: Capability fixtures, scoped clocks and targeted automation entry points for tests.
- `template`: Template context and `{{...}}` interpolation renderer for job steps; imports `orbit-common` and `serde_json` only.

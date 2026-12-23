---
type: context
summary: "Architecture map for orbit-engine: what it owns, main modules, dependencies and entry points."
last_validated: 2026-12-22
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
- [Candidate](../../crates/orbit-engine/src/executor/automation/vcs/candidate/mod.rs) binds owner and claim validation to a checkout. Its [summary](../../crates/orbit-engine/src/executor/automation/vcs/candidate/identity.rs) exposes the tested revision and base, owning tasks, run and command judgment. `executor/automation/vcs/candidate/resume/` separates candidate lookup from applying and recording a resume. Required candidate validation remains in `executor/automation/vcs/candidate/validate.rs`. `executor/automation/vcs/candidate/source_identity.rs` records publication observations and refusals using the comparison in `executor/automation/vcs/pr/identity.rs`. The checkout view needs only a Git reader. Publication requires a separate writer and the existing run and lease checks. `executor/automation/vcs/candidate/freshness/` separates PR rebasing, interrupted-rebase recovery, divergence and certified checkpoint lookup; `mod.rs` re-exports the existing VCS surface.
- `executor/automation/vcs/operations/` keeps private operation identifiers and merge audit attribution in pure value modules. It also owns private dispatch, quota policy, push retries, the completion deadline and the host adapter for the Git writer port. The [PR wire protocol](../../crates/orbit-engine/src/executor/automation/vcs/operations/pr/mod.rs) builds provider commands for both the Core adapter and older hosts.
- [`executor/automation/vcs/pr/`](../../crates/orbit-engine/src/executor/automation/vcs/pr/mod.rs) owns the PR read model, lookup, source-repair identity, delivery pins and merge decisions. `executor/automation/vcs/pr/answer/` interprets decoded provider values. `executor/automation/vcs/pr/merge.rs` selects a permitted strategy and checks batch merge evidence.
- [`executor/automation/vcs/delivery/`](../../crates/orbit-engine/src/executor/automation/vcs/delivery/mod.rs) coordinates PR creation or reuse in `executor/automation/vcs/delivery/open/`, check and base policy in `executor/automation/vcs/delivery/gate/`, repair in `executor/automation/vcs/delivery/auto_fix/`, and polling and settlement in `executor/automation/vcs/delivery/complete/`. `executor/automation/vcs/delivery/merge.rs` routes batch delivery to a local fast-forward or a PR merge.
- `executor/automation/vcs/delivery/landing/` splits the owner's handoff landing by phase. Landing, delivery, base refresh and claim share hosted-check classification in `executor/automation/vcs/checks/`. `executor/automation/vcs/delivery/base/` keeps a delivery current with its base.
- [Review](../../crates/orbit-engine/src/executor/automation/vcs/review/mod.rs) compares the candidate revision with settled pins and retained command evidence. [Requirements](../../crates/orbit-engine/src/executor/automation/vcs/review/hosted.rs) judges owed hosted checks for completion and owner landing. The caller supplies observations and acts on the result. [Review gate](../../crates/orbit-engine/src/executor/automation/vcs/review_gate.rs) retains the public Git and validation entry points. [Candidate recovery](../../crates/orbit-engine/src/executor/automation/vcs/candidate/resume/interrupted.rs) locates a preserved repair and [candidate replay](../../crates/orbit-engine/src/executor/automation/vcs/candidate/replay.rs) rechecks deferred commands.
- [Validation](../../crates/orbit-engine/src/executor/automation/vcs/validation/mod.rs) binds a path and revision to a command runner and an independent evidence port. [Command](../../crates/orbit-engine/src/executor/automation/vcs/validation/command/mod.rs) captures diagnostics before temporary storage expires. [Baseline](../../crates/orbit-engine/src/executor/automation/vcs/validation/baseline/mod.rs) reuses the runner on a detached revision. [Judgment](../../crates/orbit-engine/src/executor/automation/vcs/validation/judgment.rs) evaluates coverage, known failures and isolated replays for both owner and claimed work.
- [Retention](../../crates/orbit-engine/src/executor/automation/vcs/validation/evidence/retention.rs) writes verified chunks before their manifest, through either the bound claim or the owning tasks. Retention verifies the bound task and run before processing any claimed log, including a handoff without captured diagnostics. Candidate validation archives prior canonical bytes when they change. A claimed failure has separate diagnostic logs. An uncertain evidence write leaves the report incomplete and never changes the command verdict.
- `executor/automation/vcs/git/` separates command execution, fetch, remote probes and timeout budgets. It imports no other VCS subject.
- [Worktree setup](../../crates/orbit-engine/src/executor/automation/vcs/worktree/setup.rs) pins the base. [Admission](../../crates/orbit-engine/src/executor/automation/vcs/admission/mod.rs) checks dependency delivery against that commit before setup opens a checkout or admission updates any task. [Checkout](../../crates/orbit-engine/src/executor/automation/vcs/worktree/checkout.rs) scopes a Git reader to one path for revision reads.
- [Local batch delivery](../../crates/orbit-engine/src/executor/automation/vcs/delivery/local.rs) owns eligibility and attribution. [Worktree integration](../../crates/orbit-engine/src/executor/automation/vcs/worktree/merge.rs) performs the checkout and fast-forward through a bound [Git integration](../../crates/orbit-engine/src/executor/automation/vcs/git/integration.rs). [Local handoff landing](../../crates/orbit-engine/src/executor/automation/vcs/delivery/landing/local.rs) records intent before moving the branch.
- [Cleanup](../../crates/orbit-engine/src/executor/automation/vcs/cleanup.rs) supplies host validation output and lease information to the [worktree collector](../../crates/orbit-engine/src/executor/automation/vcs/worktree/gc/collector.rs). Inspection identifies possible output. Collection checks ownership and eligibility before removal.
- Functions in `executor/automation/` declare the host capabilities used by their call paths. Only the action dispatchers `execute_action` and `execute_engine_action`, which reach every capability, keep `RuntimeHost`. Local Git commands use delivery inputs from `RuntimeHostRunSettings`.
- For branch publication, `EngineHost` supplies a `git::Reader` and admits a separate `git::Writer` against the executing run. The engine keeps the lease decision, re-reads the branch after integration and confirms ambiguous pushes before deciding whether to retry. The [core adapter](../../crates/orbit-core/src/adapter/engine_host/automation/version_control/git/mod.rs) resolves revisions, reads exact status bytes for commit conflict checks and runs each push attempt after a fresh authority check.
- The `GitCommit` action passes a `git::IndexWriter` to the commit scope. It selects exact paths, authorship and the message. The `GitRebase` action passes a `git::Rewriter` through preparation, base advances and recovery. The engine decides when a reset or abort is justified. Both ports receive a single operation and its budget. Scratch captures use their own isolated index.
- [Supervised Git commands](../../crates/orbit-exec/src/git/mod.rs) share one argument and environment policy across core and engine. The engine selects timeouts from the active budget and any tighter deadline. Custom hosts retain the local reader and private operation transport. Local integration requires an explicit `git::Integrator` from every host, including fixtures. A missing grant stops the action before it records landing intent or writes to Git.

## Pull request capabilities

The [contracts](../../crates/orbit-engine/src/context/pr_observation.rs) live below the executor. The executing run's `EngineHost` supplies three separate capabilities through the [Core forge adapter](../../crates/orbit-core/src/adapter/engine_host/automation/version_control/forge/mod.rs). Its [transport](../../crates/orbit-core/src/adapter/engine_host/automation/version_control/forge/transport.rs) selects a quota class once per operation, sends the GitHub requests and decodes JSON. The engine interprets the returned values and decides how delivery proceeds.

| Capability | Use |
|---|---|
| `pr::Reader` | `pr::ReadView` borrows only the reader. It can observe status, wait for identity, look up PRs and read required checks, commit check runs, current gates and merge settings. |
| `pr::Publisher` | Create a PR, add labels, edit its body, mark it ready or close it. Core checks the bound run before dispatch. |
| `pr::Merger` | Only the owner can request a merge. Core rechecks the role and bound run and sends the request through the [merge audit](../../crates/orbit-core/src/app/task/external_merge/merge_audit.rs), which records the request and its outcome. |

Completion borrows the run's Git reader and PR reader once, in [`executor/automation/vcs/delivery/complete/observation.rs`](../../crates/orbit-engine/src/executor/automation/vcs/delivery/complete/observation.rs). Every poll reads the changed paths, the remote refs and the pull request through them. Refreshes, repairs and merges bind their own capability when they are chosen.

A batch checks the PR head against the reviewed commit before judging required checks. It confirms the base and policy again before requesting the merge. If the provider reports a merge already in progress, one fresh observation must prove the pinned head landed. Otherwise the tasks stay in review.

For older hosts, `pr::HostReader` adapts the private read transport and `Binding::Private` selects the private mutation route. When `host.pr_reader()` supplies a status-only reader whose default `read` returns `OrbitError::PrReaderStatusOnly`, `read_view` falls back to `HostReader` for read queries only; a reader's own `read` failure stays visible, and `Binding::Unavailable` refuses a mutation without dispatching it.

## VCS dependencies

Each subject under `executor/automation/vcs/` may import only the subjects in its row. A lower row alone grants no access.

| Subject | May import |
| --- | --- |
| `git` | none |
| `operations` | `git` |
| `worktree` | `git` |
| `commit` | `git` |
| `validation` | `git` |
| `pr` | `operations` |
| `checks` | `git`, `operations`, `pr`, `validation` |
| `candidate` | `git`, `operations`, `pr`, `worktree`, `validation`, `commit`, `checks` |
| `review` | `candidate`, `validation`, `pr` |
| `delivery` | `candidate`, `review`, `pr`, `worktree`, `commit`, `checks`, `operations` |

The entry points beside them are `admission`, `cleanup`, `deferral_probe`, `deferred_sandbox`, `owed_criteria`, `review_gate` and `review_skip`. They may import any subject, and no subject may import them.

The [dependency guard](../../scripts/architecture/check-dependency-direction.sh) has one row per subject. A new file or directory in `executor/automation/vcs/` is refused to every subject until a row allows it. The VCS root, `executor::automation` and the crate root re-export some items; importing one of those counts as importing the subject that owns it.

Further rules apply inside some subjects:

- **Validation.** Baseline may use command, and command may use evidence. Each imports the lower layer directly, never the outer validation modules or the validation re-exports.
- **Review.** It takes facts and returns a decision. The guard rejects host ports, callbacks, common effect APIs and the separate automation review action.
- **Checks.** Its modules follow the [hosted check order](#hosted-check-dependency-order).

`candidate::claim::delivery` is a local module that interprets the claim delivery mode. It is not the `delivery` subject.

### Public VCS paths

Other crates reach VCS only through the names the [crate root](../../crates/orbit-engine/src/lib.rs) re-exports. Removing one needs a separate compatibility decision.

| Path in `orbit_engine` | Used by | For |
| --- | --- | --- |
| `git` | `orbit-core` | Git ports, helpers and the branch writer |
| `pr` | `orbit-core` | The PR read model and merge decisions |
| `validation` | `orbit-core` | Command running and evidence |
| `review_gate` | `orbit-core` | Git and validation entry points for the review gate |
| `CheckState`, `classify_rollup_context`, `classify_owed_rollup_context` | `orbit-runtime` | Classifying hosted checks |
| Every other re-exported VCS name | `orbit-core` | Claims, worktree collection, admission, baseline holds, completion holds and private operations |

`WorktreeGcRecovery`, `WorktreeReclaimReport`, `judge_light_delivery_with_key` and `run_review_skip_guard` are exported too, but no other crate names them today.

### Recovery callbacks

The engine calls `orbit-core` back through the `Recovery` trait while a run is still live. The callbacks are in `crates/orbit-core/src/adapter/engine_host/runtime_host/host/recovery.rs` and seven modules in `crates/orbit-core/src/adapter/engine_host/runtime_host/`: `activity_tools`, `auto_task`, `checkpoints`, `crew`, `invocation`, `recovery` and `recovery_evidence`. The guard refuses an import there that submits, resumes, replays or launches a run. If a recovery decides to resume a run, [the host](../../crates/orbit-core/src/app/run/final_recovery.rs) refuses that while the failed run is live and escalates instead.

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

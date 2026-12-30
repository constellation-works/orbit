---
title: "Run execution boundaries"
type: design
owner: codex
created_date: 2026-12-20
updated_date: 2026-12-22
status: Accepted
feature: run-execution
doc_role: design
summary: "State who may change a run, how run state is written, and which host capabilities each consumer receives."
tags: [run-execution]
---

# Run execution boundaries

A caller asks to repair an existing pull request. Core decides whether the caller still owns the task. The engine runs the steps. The host adapter carries each request to the authorized workspace. This page records the rules that keep those three apart, what was built to enforce them and what was dropped.

- [Approved scope](#approved-scope)
- [Boundaries](#boundaries)
- [Where the code is](#where-the-code-is)
- [Binding the target run](#binding-the-target-run)
- [From a checkpoint to a PR observation](#from-a-checkpoint-to-a-pr-observation)
- [Host adapter layout and interfaces](#host-adapter-layout-and-interfaces)
- [What each consumer receives](#what-each-consumer-receives)
- [Selecting a resume route](#selecting-a-resume-route)
- [State and recovery](#state-and-recovery)
- [Evidence before landing](#evidence-before-landing)
- [What was dropped](#what-was-dropped)
- [Concerns and honest limitations](#concerns-and-honest-limitations)

## Approved scope

The owner approved this design with a reduced scope on 2026-12-21 ([ORB-39838]). The first draft moved the job engine, the run application and the host adapter into new module trees. A review after the first 14 tasks found that most of what those moves protected was already in place, so they were dropped. [What was dropped](#what-was-dropped) lists each one and what it costs. The approved scope is built:

| Work | Task | What it changed | Status |
| --- | --- | --- | --- |
| Write run state in one transaction | [ORB-39868] | Seeding, finishing and the cleanup report | Done |
| Settle a recovery inside one guarded write | [ORB-39865] | Final recovery, and the two pruning rules | Done |
| Probe what an unauthorized run can still do | [ORB-39858] | Nothing; it was read-only and found one gap | Done |
| Verify what was built | [ORB-39875] | Nothing; it was read-only | Done |

The version control half of the migration is in the [VCS design](../vcs-domain/2_design.md).

## Boundaries

| Boundary | Caller's question | What stays behind it |
| --- | --- | --- |
| [Run app](../../../crates/orbit-core/src/app/run/mod.rs) | May this workspace start, resume or settle this attempt? | Authority, ownership, resume planning, task coordination and user-facing results |
| [Engine](../../../crates/orbit-engine/src/lib.rs) | Given an admitted attempt, how does the job progress? | Execution order, repair and retry |
| [Host adapter](../../../crates/orbit-core/src/adapter/engine_host/mod.rs) | How does this operation reach the authorized workspace? | Host binding, protocol translation and typed results |

Static dependencies point from Core to the engine. Inside Core, the run app owns the invocation trait and composition implements it. The app imports neither composition nor the adapter. Keep the existing [app order](../../architecture/orbit-core.md#app-order) and [crate boundaries](../../../ARCHITECTURE.md).

## Where the code is

The first draft's `job`, `activity` and `automation` trees in the engine, and its regrouped run application, were not built. [What was dropped](#what-was-dropped) gives the reasons. The work is in these places:

| Concern | Path |
| --- | --- |
| Start and execute a run | [`app/run/pipeline/exec/`](../../../crates/orbit-core/src/app/run/pipeline/exec/mod.rs) and [`app/run/pipeline/execution/`](../../../crates/orbit-core/src/app/run/pipeline/execution/mod.rs) |
| Resume planning | [`app/run/resume/`](../../../crates/orbit-core/src/app/run/resume/mod.rs) |
| Final recovery | [`app/run/resume/final_recovery.rs`](../../../crates/orbit-core/src/app/run/resume/final_recovery.rs) |
| Run state writes | [`stored/job_runs/state.rs`](../../../crates/orbit-runtime/src/stored/job_runs/state.rs) in `orbit-runtime` |
| Composition | [`composition/execution.rs`](../../../crates/orbit-core/src/composition/execution.rs) |
| Host adapter | [`adapter/engine_host/`](../../../crates/orbit-core/src/adapter/engine_host/mod.rs) |
| Job executor and activity dispatch | [`activity_job/`](../../../crates/orbit-engine/src/activity_job/mod.rs) in the engine |
| Deterministic actions and VCS | [`executor/automation/`](../../../crates/orbit-engine/src/executor/automation/mod.rs) in the engine |

## Binding the target run

Foreground runs and detached workers enter the engine through one function, [`execute_started_job`](../../../crates/orbit-core/src/app/run/pipeline/exec/entry.rs). It reads the run's current state, refuses a missing, finished or unstarted run, and loads that run's own checkpoint. It then passes an [admitted invocation](../../../crates/orbit-core/src/app/run/pipeline/execution/port.rs) to [Core composition](../../../crates/orbit-core/src/composition/execution.rs) ([ORB-39845], [ORB-39846]):

```rust
let request = invocation.into_request();
let host = EngineHost::new(self).with_run_id(request.target);
```

One host is bound to the target for each invocation. The invocation refuses a job definition, audit writer or checkpoint that names another run. For a repair of run A, the app seeds run B first, and A never supplies the executing host's identity.

A replacement worker takes the same path. It reloads B's own progress, so finished steps are not repeated and the source plan is never applied again.

The engine entry takes `&dyn RuntimeHost`. Preflight and repair callers use the [host access port](../../../crates/orbit-core/src/app/task/port/engine_host_port.rs).

## From a checkpoint to a PR observation

The [completion driver](../../../crates/orbit-engine/src/executor/automation/vcs/delivery/complete/drive.rs) borrows a `pr::ReadView` from the run-bound host and keeps it across polls ([ORB-39841]), beside a Git reader for the checkout ([ORB-39855]). Neither can write. Core sends the request through the [forge transport](../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/forge/transport.rs), which selects the quota class and decodes JSON ([ORB-39849]). The [status view](../../../crates/orbit-engine/src/executor/automation/vcs/pr/status.rs) interprets the answer, review evaluates it, and delivery decides how to proceed. The driver still holds the host for repairs, refreshes and merges. The [VCS design](../vcs-domain/2_design.md#assembling-a-resumed-completion) lists the reads that stay on it.

The [test that republishes twice](../../../crates/orbit-core/tests/runtime/orphan_adoption/out_of_run_auto_fix.rs) checks the state a resumed run starts from. It asserts that B reuses steps 0 to 7 for PR 85, that step 8 is the next one, and that the published head is `ddd3`. Its substitute worker only waits until the fixture ends, so step 8 never runs there (clarified in [ORB-39881]). It is not an end-to-end check of this path.

## Host adapter layout and interfaces

Only Core can name the concrete host. The adapter implements traits that the engine owns:

| Trait | Adapter |
| --- | --- |
| `git::{Reader, IndexWriter, Rewriter, Writer, Integrator}` | [`version_control/git/`](../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/git/mod.rs) |
| `pr::{Reader, Publisher, Merger}` | [`version_control/forge/`](../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/forge/mod.rs) |
| `validation::CommandPort` | [`version_control/command.rs`](../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/command.rs) |

Local integration is the model for a write. [`git::Integration::bind`](../../../crates/orbit-engine/src/executor/automation/vcs/git/integration.rs) asks the host for the executing run's integration port before any landing intent is recorded. Core requires an owner, checks any supplied run ID against the live bound run, and rechecks both before every write. The binding carries the calling action, so a refusal names the right operation. A resumed batch can still name its original run for attribution. Test fixtures and custom hosts must grant integration explicitly.

[`Command::bind`](../../../crates/orbit-engine/src/executor/automation/vcs/validation/command/run.rs) takes a command port from the host and resolves the child environment for each attempt. The [evidence adapter](../../../crates/orbit-engine/src/executor/automation/vcs/validation/adapter.rs) narrows the existing claim and task artifact methods to `EvidencePort`, so the [owner checks](../../../crates/orbit-core/src/adapter/engine_host/runtime_host/validation.rs) stay in Core.

The adapter returns a typed refusal or uncertain effect without retrying it. It checks the bound run before a write and refuses writes to finished runs.

## What each consumer receives

| Consumer | Receives | Does not receive |
| --- | --- | --- |
| Completion observation | A Git reader for the checkout and a PR read view | Git writes, publication and merge |
| Validation | A path and revision, a command port and an evidence port | Git writes, publication and merge |
| Candidate publication | A pinned identity, a scoped checkout, validation and a Git writer | Merge and settlement |
| VCS review | Immutable identity, evidence, status and requirements | Every port, including reads and clocks |
| Local landing | Checkout facts and a bound Git integration | Forge publication and merge |
| PR landing | A reviewed identity, the decision and the PR merge operation | The raw forge client |
| Job executor and action dispatcher | The whole host | Nothing is withheld |

Types enforce this for completion observation, validation and VCS review. Candidate publication and the two landing routes bind the listed port for their effect, but their functions still take the host.

A reader cannot return a writer. Only an admitted owner gets a landing operation. The [Core forge adapter](../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/forge/mod.rs) rechecks the owner role at the merge, and both publication and merge require a [live bound run](../../../crates/orbit-core/src/adapter/engine_host/runtime_host/host/private_vcs.rs). Every merge keeps its [requested and outcome audit records](../../../crates/orbit-core/src/app/task/external_merge/merge_audit.rs). A lost response permits observation and reconciliation only.

The last row is a known gap. Narrowing those two consumers was dropped. [ORB-39858] checked instead whether an unbound, cancelled or finished run can still act through agent, shell, script or tool calls. It found one gap: a cancelled run's shell child that ignores SIGTERM keeps running ([ORB-40292], open). The shell and tool cases were run on macOS. The agent and script cases, and Linux as a whole, were only read in the code.

A host callback for recovery may record or settle a recovery. It must not start a run, resume one or re-enter a command. The one decision that starts a run is `resume_run`. When a live run applies it, Core [refuses it](../../../crates/orbit-core/src/app/run/resume/final_recovery.rs) and the task escalates with the reason ([ORB-40548]). The blocked-task backstop and the owner of a settled claim apply decisions outside a live run and may still use it. The [dependency guard](../../../scripts/architecture/check-dependency-direction.sh) refuses an import in the callback files that would start a run ([ORB-39856]). That guard cannot see a run started through the shared applier, so the refusal has its own test.

## Selecting a resume route

Resume planning stays in Core, in [`plan/planning.rs`](../../../crates/orbit-core/src/app/run/resume/plan/planning.rs), [`submit.rs`](../../../crates/orbit-core/src/app/run/resume/submit.rs) and [`completion_repair.rs`](../../../crates/orbit-core/src/app/run/resume/completion_repair.rs). The first matching row applies. A failed prerequisite ends the request and never falls through to the next row.

| Request and source | Route | Required behavior |
| --- | --- | --- |
| Authorized completion repair | Completion repair | Require reusable state and a finished prefix before the selected completion. Restore compacted outputs, rewind the suffix and reset completion deadlines on the copy |
| Explicit quota recovery, or ordinary resume of a merge-quota hold | Merge-quota recovery | Require the unsent-merge hold and the recorded PR. Automatic recovery must match the original batch and PR. Keep publication and review pins. Remove only that PR's deadline |
| Ordinary resume with frozen auto-task state or a successful step | Continue | Keep the reusable state, including auto-task admission, definitions, deadline, bindings and completed branches, even with no successful step |
| Any other eligible ordinary resume | Restart | Start at the first step from the recorded input. Keep retry lineage and the resume audit |

Every route checks the workspace claim, source eligibility, retry lineage and task bindings. A missing reused worktree is refused before a run is inserted or a task is readmitted. A repair grant never gives authority to merge.

## State and recovery

### How run state is written

Run state is one stored document with many writers. While a run is going, the engine records steps in it, and other processes record operator stops, worker limits, window extensions, steering, child dispatches and resident notes.

**Change it in one transaction.** [`update_run_state`](../../../crates/orbit-runtime/src/stored/job_runs/state.rs) reads the current document and writes the change back in the same transaction. The callback also sees the run's current state, so a step can be refused on a finished run. Code that reads the document and later writes the whole of it can erase a change made in between.

**Ordinary step progress carries no expected version.** If a step had to match the version it last saw, an operator's stop or a steering note would make the next normal step fail as stale. A version check is allowed only when seeding a new run or settling a recovery, and it compares only the fields that decision used.

The three writes in [`finalize.rs`](../../../crates/orbit-core/src/app/run/pipeline/exec/finalize.rs) that once read first and wrote later are single transactions ([ORB-39868]):

| Write | What it preserves |
| --- | --- |
| Seeding a new run | A stop, limit, window change or cancellation recorded before the worker seeds |
| Recording the final result | Changes made while the run finishes, and the state recorded by a writer that finished it first |
| Recording the worktree cleanup report | Changes made after the run finishes |

### Which run changes

| Operation | Guard | Write |
| --- | --- | --- |
| Seed a new run | The target exists, and controls already recorded on it are kept | The new run only. The source is never changed |
| Record a step | The run has not finished | The bound run only |
| Settle a final recovery | The run has not finished, and the task, admitted key and any recorded decision match, all checked inside the write | The decision and its rewind together, on the same run |

A seed copies the source state and changes the run ID. It keeps the original batch owner and any admitted recovery key. It clears markers that belong to one run: parking, steering, forge-hold expiry, root cause and interrupted review. A failure after the run is inserted follows the existing startup failure path without starting a worker.

### Applying an in-run recovery

The engine asks for admission before the recovery activity starts, so a restart cannot spend the same recovery twice. [Core records it](../../../crates/orbit-core/src/app/run/resume/final_recovery.rs). The decision and the rewind are saved in one transaction. The checks for the task, the admitted key and a different recorded decision run inside it ([ORB-39865]), so two different decisions cannot both pass.

Two operations discard finished steps, and they discard different things on purpose:

| Operation | What it keeps |
| --- | --- |
| Final recovery | The earlier steps and any the engine asks to keep, in `step_states`, `step_outputs` and `skipped_steps`. Only the earlier steps in `compound_outputs` and `script_output_sets` |
| [Completion repair](../../../crates/orbit-core/src/app/run/resume/completion_repair.rs) | Only the earlier steps in all five. It also removes the replayed steps from `step_output_pointers`, `pipeline_patches` and `pipeline`, then resets the next step and the completion deadlines |

[`PipelineState`](../../../crates/orbit-types/src/workflow/run/state/pipeline/step.rs) has one method for each: `rewind_for_final_recovery` and `rewind_for_completion_repair`. The stored format did not change, and the fields stay public because many readers use them.

For a decision that changes a task, record the intent first, then apply the effect, then record the outcome. Use the admitting run's key, even after a restart. A claimed worker leaves the task to its owner. Repeating a recorded outcome on a finished run is a read.

## Evidence before landing

[ORB-39854], [ORB-39865] and [ORB-39868] each landed after an independent review of the exact commit and a full Linux test run. The [VCS design](../vcs-domain/2_design.md#acceptance-and-compatibility) records the cases for the first.

| Task | Shown |
| --- | --- |
| [ORB-39868] | A control written while a run is seeded or finished survives. A late worker acts only when it made the final transition. Resume planning, step progress and the stored format did not change |
| [ORB-39865] | Of two different decisions, one is kept and the other is refused with no rewind. The existing crash tests before and after the task effect pass. A contract test covers what both pruning methods keep |
| [ORB-39858] | What each kind of call did for an unbound, cancelled and finished run, recorded on the task |
| [ORB-39875] | No push, pull request or merge is repeated, and the source run is unchanged. The full suite was not run on the exact commit checked |

Preserve command, audit, error and stored formats throughout.

## What was dropped

| Task | Planned change | Why it was dropped | What is lost |
| --- | --- | --- | --- |
| [ORB-39858] | Isolate sandbox and activity invocation behind their own ports | A read-only probe looks for the defect first | Activity calls are not split into narrow ports |
| [ORB-39857] | Give each action handler only its own ports | The [dispatcher](../../../crates/orbit-engine/src/executor/automation/mod.rs) is already one typed match in a short file | A handler can reach more of the host than it needs |
| [ORB-39859] | Join the action and activity dispatchers | It only connected two other dropped changes | Nothing by itself |
| [ORB-39863] | Move resume planning into the engine | It moved working rules. Most resume fixes are in source repair, which it did not touch | Core keeps reading checkpoint contents |
| [ORB-39864], [ORB-39866] | Rebuild the job executor from narrow ports | No defect was named | The executor receives the whole host |
| [ORB-39867], [ORB-39870] | Regroup catalog, admission, submission and resume | It rearranged working code | Admission checks stay spread over several files |
| [ORB-39869] | Unify launch and replacement worker entry | [ORB-39846] already did it | Nothing found |
| [ORB-39871] | Put recovery behind its own module | The one case found where a recovery callback starts a run was fixed on its own in [ORB-40548] | A separate recovery module |
| [ORB-39872] | Make run observation read-only | Showing a run also settles dead workers, on purpose | A tidier folder |
| [ORB-39873] | Move `executor/automation` and `activity_job` to new paths, and retire broad host access and old paths | Mostly renames across hundreds of files that change every day | Folder names do not show the boundaries, and older hosts can still use the private operation route |

[ORB-39862] was folded into [ORB-39865], and [ORB-39874] into [ORB-39856]. The separate seed, progress and recovery types of [ORB-39862] were not built, because the reduced scope needed only the two pruning methods and the guarded recovery write. The full earlier proposal is in this file's git history at `ff30cf1259`.

## Concerns and honest limitations

- The strongest argument for the dropped work is that narrowing access found real defects in the version control half. The [ORB-39858] probe looked for the same kind of defect without the rebuild and found one, in process cancellation ([ORB-40292]). If more appear, reopen the question.
- The gaps in [how run state is written](#how-run-state-is-written) and in recovery were found by reading the code. No incident has been traced to them.
- The recovery guard checks imports and not calls. A method call that starts a run, or a callback that reaches a forbidden action through an allowed type, passes it, so review still has to.
- No test has two workers racing to start the same run.
- Core's `external_merge` landing route was [out of scope](../vcs-domain/2_design.md#landing-routes).

## Task References

- [ORB-39838] — tracked the migration of run execution and VCS, and records the approved scope; done.
- [ORB-39841] — isolated PR status observation behind `pr::ReadView`; done.
- [ORB-39845] — defined the admitted run execution port; done.
- [ORB-39846] — bound one host to each invocation and gave both start paths one entry; done.
- [ORB-39849] — separated forge transport, publication and audited merge; done.
- [ORB-39854] — moved landing under delivery for its owner-only routes; done.
- [ORB-39855] — gave completion its two readers; done.
- [ORB-39856] — guarded the dependency rules; done.
- [ORB-39857] — proposed typed action handlers; dropped.
- [ORB-39858] — probed what an unauthorized run can still do, in place of isolating activity invocation; done.
- [ORB-39859] — proposed wiring activity dispatch into job steps; dropped.
- [ORB-39862] — proposed separate seed, progress and recovery types; folded into [ORB-39865].
- [ORB-39863] — proposed an engine resume planner; dropped.
- [ORB-39864] — proposed separate job lifecycle and pipeline ports; dropped.
- [ORB-39865] — settled a recovery inside one guarded write; done.
- [ORB-39866] — proposed a job executor built from ports; dropped.
- [ORB-39867] — proposed separate catalog and admission modules; dropped.
- [ORB-39868] — wrote seeding, finishing and cleanup in single transactions; done.
- [ORB-39869] — proposed one launch entry; dropped, because [ORB-39846] had done it.
- [ORB-39870] — proposed separate submission and resume workflows; dropped.
- [ORB-39871] — proposed a recovery module; dropped.
- [ORB-39872] — proposed read-only run observation; dropped.
- [ORB-39873] — proposed moving the engine's modules; dropped.
- [ORB-39874] — proposed boundary guards; folded into [ORB-39856].
- [ORB-39875] — verified what was built; done.
- [ORB-39881] — clarified what the PR 85 resume fixture exercises; done.
- [ORB-40292] — stops a cancelled run's shell child that ignores SIGTERM; open.
- [ORB-40548] — refuses `resume_run` when a live run applies its own recovery; done.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

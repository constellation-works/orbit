---
title: "Run execution boundaries"
type: design
owner: codex
created_date: 2026-12-20
updated_date: 2026-12-20
status: Draft
feature: run-execution
doc_role: design
summary: "Define the proposed engine, application and adapter interfaces and trace replay and recovery across them."
tags: [run-execution]
---

# Run execution boundaries

A caller asks to repair an existing pull request. Core can decide whether the caller still owns the task. The engine can determine which steps remain valid. The host adapter carries a scoped request between them. A developer changing how skipped steps are stored should be able to leave both the admission rule and the adapter alone.

- [Reading the proposal](#reading-the-proposal)
- [Engine layout and interfaces](#engine-layout-and-interfaces)
- [Run application layout and interfaces](#run-application-layout-and-interfaces)
- [Host adapter layout and interfaces](#host-adapter-layout-and-interfaces)
- [Composition and dependency direction](#composition-and-dependency-direction)
- [Completion repair and final recovery](#completion-repair-and-final-recovery)
- [Placement of existing responsibilities](#placement-of-existing-responsibilities)
- [Review and compatibility](#review-and-compatibility)

## Reading the proposal

The starting point is Orbit at `84dcdc69bd`. Links to Rust files show the current paths. Trees and signatures show a proposed destination. Braces group private files. Each directory has a module entry. The interface sketches omit lifetimes where obvious and use `Type.method` for a receiver and `Type::new` for a constructor. They describe the intended callers and return values. A later migration needs a complete export inventory and compile checks.

| Boundary | Caller's question | What stays behind it |
| --- | --- | --- |
| [Run app](../../../crates/orbit-core/src/app/run/mod.rs) | May this workspace start, resume or settle this attempt? | Authority, ownership, task coordination and user-facing results |
| [Engine](../../../crates/orbit-engine/src/lib.rs) | Given an admitted attempt, how does the job progress? | Execution order, checkpoint interpretation, repair and retry semantics |
| [Host adapter](../../../crates/orbit-core/src/adapter/engine_host/mod.rs) | How does this operation reach the authorized workspace? | Host binding, protocol translation and delivery of typed results |

Use a public path for the intended consumer. Keep a child private until its parent exposes an interface. A sibling may use that interface when the dependency order permits it. A parent can expose a child namespace or its own types from private files. Keep free operations private except for focused transforms and the required application entry. See [module hierarchy](../../design-patterns/module_hierarchy.md).

## Engine layout and interfaces

The current [crate root](../../../crates/orbit-engine/src/lib.rs) exposes operations from several levels. The proposed root exports `job`, `activity` and `automation`. Expressions remain internal. Start a job change in `job` and an external invocation change in `activity`.

```text
orbit-engine/src/
├── lib.rs
├── job/                                   workflow
│   ├── {executor,request,outcome,error}.rs
│   ├── catalog/                           domain
│   │   └── {definition,resolution,validation}.rs
│   ├── pipeline/                          private workflow
│   │   └── {step,parallel,fan_out,iteration,transition}.rs
│   ├── checkpoint/                        domain
│   │   └── {snapshot,output,transition,port}.rs
│   ├── resume/                            workflow
│   │   └── {inspection,plan,replay,completion_repair}.rs
│   ├── recovery/                          workflow
│   │   └── {retry,failure,final_recovery,settlement,port}.rs
│   └── lifecycle/                         domain
│       └── {state,transition,port}.rs
├── activity/                              workflow
│   ├── {dispatcher,request,outcome}.rs
│   ├── agent/
│   ├── shell/
│   ├── script/
│   ├── tool/
│   └── sandbox/
├── automation/                            namespace
│   ├── dispatcher/                        workflow
│   ├── ci/
│   ├── dependabot/
│   ├── task/
│   ├── review/
│   └── vcs/                               namespace
│       ├── operations/                    contract
│       ├── git/
│       ├── pr/
│       ├── worktree/
│       ├── validation/
│       ├── candidate/                     workflow
│       │   └── identity/                  domain
│       ├── review/                        policy
│       └── delivery/                      workflow
└── expression/                            private namespace
    └── {condition,template}.rs             transforms
```

### Job entry and replay

The executor borrows its collaborators for one execution. Each port is defined beside the operation that needs it. A request carries inputs, admitted run identity and resolved settings. A plan is bound to the source revision, definition, mode and authorized target attempt. Callers cannot construct one from a step index.

```text
job
  Executor::new(lifecycle, checkpoints, recovery, activities) → Executor
  Executor.execute(Request) → Result<Outcome, Error>
  Executor.resume(Request, resume::Plan) → Result<Outcome, Error>

job::catalog
  Catalog.resolve(Reference) → Result<Definition, Error>
  Definition.validate() → Result<(), Error>
  Definition.steps() → &[Step]

job::resume
  Planner::new(&catalog::Definition, &checkpoint::Snapshot) → Planner
  Planner.inspect(Intent) → Result<Inspection, Error>
  Planner.plan(&Inspection, AdmittedRequest) → Result<Plan, Error>
  Intent = Continue | CompletionRepair
  Inspection.reusable() → bool
  Inspection.task_bindings() → &[TaskBinding]
  Inspection.batch_id() → Option<&BatchId>
  Inspection.publication() → Option<&Publication>
  Inspection.promotions() → &[Promotion]
  Inspection.auto_task() → Option<&AutoTaskSummary>
  Inspection.revision() → Revision
```

Inspection is read-only. Core may request it before granting repair. An admitted request carries the checked authority for that intent. A changed source, definition or binding invalidates the plan. The same request cannot turn a repair grant into permission to merge.

### State and recovery

```text
job::checkpoint
  Snapshot.run_id() → &RunId
  Snapshot.revision() → Revision
  Snapshot.summary() → Summary
  Port.load(RunId) → Result<Snapshot, Error>
  Port.commit(RunId, expected: Revision, Transition) → Result<Revision, Error>

job::lifecycle
  Port.observe(RunId) → Result<Observation, Error>
  Port.record(RunId, Event) → Result<(), Error>

job::recovery
  Recovery::new(&dyn Port) → Recovery
  Recovery.recover(&Failure) → Result<Decision, Error>
  Decision = Retry(Retry) | Resume(Resume) | Escalate(Escalation) | Stop(Reason)
  Port.admit(AdmissionRequest) → Result<Admission, Error>
  Port.settle(SettlementRequest) → Result<Settlement, Error>
```

`Transition` is an engine-owned value. A recovery settlement that records a decision and changes a checkpoint carries that transition in the settlement request. Persist both in the same guarded update. Do not issue a second independent checkpoint commit. The checkpoint port represents a run-bound host effect. The workspace still uses its concrete repository.

### Activities and automation

```text
activity
  Dispatcher::new(agent, shell, script, tools, automation) → Dispatcher
  Dispatcher.dispatch(Request) → Result<Outcome, Error>
  agent::Port.invoke(Invocation) → Result<Response, Error>
  shell::Port.run(Command) → Result<Exit, Error>
  script::Port.run(ScriptRequest) → Result<ScriptResult, Error>
  tool::Port.invoke(ToolRequest) → Result<ToolResult, Error>

automation::dispatcher
  Dispatcher.execute(ActionRequest) → Result<ActionOutcome, Error>

automation::vcs
  git::Port.execute(GitRequest) → Result<GitResult, Error>
  pr::Port.execute(ForgeRequest) → Result<ForgeResult, Error>
  validation::CommandPort.run(ValidationRequest) → Result<Execution, Error>
  validation::EvidencePort.retain(Evidence) → Result<Receipt, Error>
```

Each request and error belongs to its named subject. The adapter resolves sandbox and tool access through the authorized host. The [VCS design](../vcs-domain/2_design.md#allowed-dependencies) owns the complete VCS graph. Its two lowest consumers use the shared operation vocabulary and own separate ports. Core supplies the concrete adapters. Candidate coordinates validation and publication. Review evaluates immutable facts. Existing deterministic action names stay stable.

## Run application layout and interfaces

```text
orbit-core/src/app/run/
├── mod.rs                                 command entry and selected namespaces
├── {app,command,outcome,error}.rs
├── submission/
│   └── {job,pipeline,pilot,ship,replay}.rs
├── admission/
│   └── {authority,binding,eligibility,port}.rs
├── execution/
│   └── {launch,foreground,detached,cancellation,port}.rs
├── resume/
│   └── {admission,lineage,ownership,submission}.rs
├── recovery/
│   ├── {admission,settlement,orphan}.rs
│   └── delivery/
│       └── {adoption,authorization,repair}.rs
├── lifecycle/
│   └── {registration,finalization,interruption,reconciliation}.rs
├── catalog/
│   └── {discovery,registration,query}.rs
└── observation/
    └── {detail,history,logs,metrics,reliability,dashboard,diagnostics}.rs
```

### Surface contract

Keep the [typed command and result](../../../crates/orbit-core/src/app/run/mod.rs#L438-L525). Only the application constructs the operation paired with its authorized work. Surface callers can name the request and result types in `submission`, `execution`, `resume`, `catalog` and `observation`. They use one entry point, which forwards to the existing [command chokepoint](../../../crates/orbit-core/src/app/exec/mod.rs).

```text
app::run
  exec<'a, T: 'a>(&Core, Command<'a, T>) → Result<Outcome<T>, Error>
  Outcome<T>.value → T
  Command::submit(submission::Request) → Command<submission::Receipt>
  Command::replay(submission::ReplayRequest) → Command<submission::Receipt>
  Command::resume(resume::Request) → Command<resume::Receipt>
  Command::cancel(execution::CancelRequest) → Command<execution::Cancellation>
  Command::job(JobId) → Command<catalog::Entry>
  Command::show(RunId) → Command<observation::Detail>
  Command::history(observation::HistoryQuery) → Command<observation::History>
  Command::logs(observation::LogQuery) → Command<observation::Logs>
```

Command constructors abbreviate the borrow lifetime. Preserve existing typed exits, refusal reasons and audit behavior. Replay submits a new attempt from earlier input. Resume requests reuse of eligible state. Neither exposes an engine executor, a raw checkpoint or a mutable runtime to the surface.

### Internal application contract

```text
admission::Admission.authorize(&Request) → Result<Grant, Error>
resume::Resume.submit(Request) → Result<Receipt, Error>
execution::Execution.launch(AdmittedRun) → Result<Started, Error>
recovery::Recovery.admit(AdmissionRequest) → Result<Admission, Error>
recovery::Recovery.settle(SettlementRequest) → Result<Settlement, Error>
```

Admission, resume submission and launch are private to the run workflow. The run parent exposes the recovery service to the adapter through a deliberate crate-internal path, `app::run::Recovery`. Keep its implementation module private. Its methods check the bound identity and use existing task and store operations. They never re-enter the public run command.

## Host adapter layout and interfaces

```text
orbit-core/src/adapter/engine_host/
├── mod.rs                                 EngineHost
├── binding.rs                             workspace and run binding
├── job/
│   └── {lifecycle,checkpoint,recovery,audit}.rs
├── activity/
│   └── {agent,shell,script,tool,sandbox}.rs
└── automation/
    ├── {task,ci,review}.rs
    └── vcs/
        ├── git/                           invocation and response decoding
        ├── forge/                         protocol, quota and diagnostics
        ├── worktree.rs
        ├── command.rs
        └── evidence.rs
```

Only core can name the concrete host. Each row in the following sketch represents an implementation of a caller-owned trait. A job step receives just its required capabilities.

```text
pub(crate) EngineHost::new(&Run, &RunId) → EngineHost

EngineHost implements
  job::lifecycle::Port                 → job/lifecycle.rs
  job::checkpoint::Port                → job/checkpoint.rs
  job::recovery::Port                  → job/recovery.rs
  activity::agent::Port                → activity/agent.rs
  activity::shell::Port                → activity/shell.rs
  activity::script::Port               → activity/script.rs
  activity::tool::Port                 → activity/tool.rs
  automation::vcs::git::Port           → automation/vcs/git/
  automation::vcs::pr::Port            → automation/vcs/forge/
  automation::vcs::validation::CommandPort  → automation/vcs/command.rs
  automation::vcs::validation::EvidencePort → automation/vcs/evidence.rs
```

The adapter translates a typed refusal, stale revision or uncertain effect without silently retrying it. Check the bound run before a mutation. Pre-run lookups use narrower read capabilities without a fabricated run ID. Preserve current audit attribution, worker routing and the refusal of writes to terminal runs.

## Composition and dependency direction

Static dependencies run from core to engine. The engine imports no core implementation. Inside core, app code uses the [existing host access port](../../../crates/orbit-core/src/app/task/engine_host_port.rs) or its narrower successor. The [adapter provides it](../../../crates/orbit-core/src/adapter/engine_host/runtime_host/host/mod.rs#L124-L134). The following arrows show **runtime calls**.

```text
surface → run::exec → command chokepoint → run application
                                            │
                                            ├─ inspect → job::resume::Planner
                                            └─ execute → job::Executor
                                                            │
                                          engine-owned port │
                                                            ▼
                                                       EngineHost
                                                            │
                          scoped store, runtime or named application operation
```

Core composition binds the host for this run, supplies its narrow ports to the automation dispatcher, then builds the activity dispatcher and the job executor. Perform this within the invocation lifetime so borrowed collaborators outlive the call. A detached worker reconstructs the binding from its admitted run. It never persists borrowed handles. Use the existing [composition root](../../design-patterns/composition_root.md) and [dependency injection pattern](../../design-patterns/dependency_injection.md).

Within the engine, job execution may dispatch activities, activities may dispatch automation, and both may consume pure expression results. Automation cannot call back into the job executor. The host callback may reach the named recovery operation, never the enclosing dispatch loop. Keep the existing [app order](../../architecture/orbit-core.md#app-order) and [crate boundaries](../../../ARCHITECTURE.md). The command runtime, execution scope and job executor have separate responsibilities.

## Completion repair and final recovery

### Inspecting a completed run

The [resume planner](../../../crates/orbit-core/src/app/run/resume/plan.rs#L332-L397) currently reads the pipeline and [rewinds it](../../../crates/orbit-core/src/app/run/resume/completion_repair.rs#L50-L130) before the [executor restores outputs](../../../crates/orbit-engine/src/activity_job/job_executor/execute.rs#L548-L574). Pass the resolved job and source snapshot to the planner. Retain the pinned definition when one exists. The engine returns the following read-only facts.

| Current read | Inspection result | Application use |
| --- | --- | --- |
| Auto-task state or any successful step | Reusability and frozen auto-task summary | Preserve the original deadline, definitions and completed branches even before the first successful step. |
| `pipeline["pr_open"]["pr_number"]` | Published PR identity or absence | Refuse a merge-quota resume without its publication. |
| [Review checkpoints](../../../crates/orbit-core/src/app/run/resume/binding.rs#L65-L114) | Verified per-task promotions from the reusable prefix of this job and run | Restore review only for a resume that reaches completion. |
| [Batch and task ownership](../../../crates/orbit-core/src/app/run/resume/binding.rs#L116-L156) | Batch ID, input tasks and additional checkpoint tasks only when a batch exists | Check machine and retry lineage. Refuse foreign claims before copying state or dispatching. |

Core authorizes a scoped repair. The engine expresses the [existing input changes](../../../crates/orbit-core/src/app/run/resume/completion_repair.rs#L133-L144) through `auto_fix`, `footprint_deferred` and `out_of_run_auto_fix`. It selects the first completion after the latest recorded push, ignoring skipped pushes with null output. Preserve the existing fallback to the first completion and refusal when earlier steps are incomplete. Recheck authority and snapshot identity at commit. An operator block or a changed binding must survive a stale request.

### Applying an in-run recovery

The engine [requests admission](../../../crates/orbit-engine/src/activity_job/job_executor/final_recovery/attempt/admit.rs#L245-L261). [Core records admission](../../../crates/orbit-core/src/app/run/final_recovery.rs#L98-L138) before the activity starts so a restart cannot spend that recovery again. The [engine already supplies](../../../crates/orbit-engine/src/activity_job/job_executor/final_recovery/attempt/conclude.rs#L588-L600) `resume_step_index` and `preserved_steps`. It requests preserved publication history only for a resume without a repair commit. The [adapter forwards settlement](../../../crates/orbit-core/src/adapter/engine_host/runtime_host/recovery.rs#L159-L165).

| Current path | Collection behavior to characterize before migration |
| --- | --- |
| [Final recovery](../../../crates/orbit-core/src/app/run/final_recovery.rs#L400-L410) | Keep prefix and selected steps in `step_states`, `step_outputs` and `skipped_steps`. Keep only the prefix in `compound_outputs` and `script_output_sets`. |
| [Completion repair](../../../crates/orbit-core/src/app/run/resume/completion_repair.rs#L117-L129) | Remove the replayed suffix from all five. Also prune `step_output_pointers`, `pipeline_patches` and corresponding entries in `pipeline`. Reset cursor and completion deadlines. |

The difference alone does not establish a defect. Keep distinct transitions. The engine selects what survives. [PipelineState](../../../crates/orbit-types/src/workflow/run/state/pipeline.rs#L29-L41) would own checked methods applying those changes to its representation. Move callers to those methods before making the step collections private. Preserve the wire format and [restoration of compacted outputs](../../../crates/orbit-types/src/workflow/run/state/pipeline.rs#L755-L789). The lower contract must never import the engine. A public method on a shared value still needs review of its callers.

Apply the authorized transition to the current snapshot inside the guarded write, or refuse a stale snapshot. Preserve durable intent before an idempotent task effect and record the outcome last. A claimed worker leaves task settlement to its owner.

## Placement of existing responsibilities

| Current location | Proposed home |
| --- | --- |
| `app/run/exec/entry.rs` | Application launch and audit setup in execution, job steps in the engine |
| `app/run/resume/plan.rs` and `completion_repair.rs` | Application authority and lineage, engine inspection and replay planning |
| `app/run/resume/source_repair` and `pr_repair` | Application delivery recovery for admission and adoption, engine VCS for execution |
| `app/run/final_recovery.rs` | Application admission and settlement, engine transitions, state methods for field updates |
| `app/run/pipeline/worker` | Application launch policy, runtime supervision and resource sampling |
| `app/run/record` | Application lifecycle coordination and existing repositories |
| `app/run/script_step` | Engine activity execution and host script adapter |
| `app/run/delivery_attention`, `reliability` and `dashboard.rs` | Run observation |
| Engine `context` and host groups | Resolved data beside the subject, ports beside callers, concrete bindings in core |

## Review and compatibility

Review three choices separately. Should replay inspection and transitions move together? Does the adapter expose only the required capability for each call? Can the existing VCS graph separate shared values from concrete transport without widening authority?

Before an implementation, inventory supported public paths and consumers, including unbound activity calls and test support. Preserve command, audit, error and persistence contracts. Keep any needed compatibility exports at the supported outer boundary. No shell command, new crate edge, serialized record or runtime behavior changes in this proposal.

Future acceptance should exercise a frozen auto-task without a success, a skipped push, a compacted successful delivery, a foreign claim, an expired or stale grant, an interrupted final recovery and an ambiguous publication. Compare step selection, preserved evidence, task effects, audit rows and mutation counts against current behavior. A second recovery activity after restart, an expanded grant or a replay of stale validation blocks migration.

## Task References

- ORB-39570 records the run boundary design and its review.

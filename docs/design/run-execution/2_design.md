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
  - [Construction hierarchy](#construction-hierarchy)
  - [Binding the target run](#binding-the-target-run)
  - [From a checkpoint to a PR observation](#from-a-checkpoint-to-a-pr-observation)
- [Direct dependencies](#direct-dependencies)
- [Completion repair and final recovery](#completion-repair-and-final-recovery)
- [Placement of existing responsibilities](#placement-of-existing-responsibilities)
- [Review and compatibility](#review-and-compatibility)

## Reading the proposal

The starting point is Orbit at `44650c0c77` (design recorded in [ORB-39570]). Links to Rust files show the current paths. Trees and signatures show a proposed destination. Braces group private files. Each directory has a module entry. The interface sketches omit lifetimes where obvious and use `Type.method` for a receiver and `Type::new` for a constructor. They describe the intended callers and return values. A later migration needs a complete export inventory and compile checks.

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
│       ├── assembly.rs                    private action construction
│       ├── operations/                    contract
│       ├── git/
│       ├── pr/
│       ├── worktree/
│       ├── validation/
│       ├── candidate/                     workflow
│       │   └── identity.rs                pinned value
│       ├── review/                        policy
│       └── delivery/                      workflow
└── expression/                            private namespace
    └── {condition,template}.rs             transforms
```

### Job entry and replay

The application supplies the source run's recorded input, resolved definition and optional checkpoint. It identifies the requested operation and the source hold. The engine inspects what could be reused. The application checks that the caller may do that work, then the engine builds a plan for the admitted target. Only the planner can construct a plan.

```text
job
  Executor::new(lifecycle, checkpoints, recovery_port, activities) → Executor
  Executor.execute(Request) → Result<Outcome, Error>
  Executor.resume(Request, checkpoint::Snapshot) → Result<Outcome, Error>

job::catalog
  Catalog.resolve(Reference) → Result<Definition, Error>
  Definition.validate() → Result<(), Error>
  Definition.steps() → &[Step]

job::resume
  Planner::new(&catalog::Definition, Source, Option<&checkpoint::Snapshot>) → Planner
  Planner.inspect(Intent) → Result<Inspection, Error>
  Planner.plan(&Inspection, AdmittedRequest) → Result<Plan, Error>
  Intent = Resume | CompletionRepair | MergeQuotaRecovery
  Inspection.route() → Route
  Route = Restart | Continue | CompletionRepair | MergeQuotaRecovery
  Inspection.reused_worktree() → Option<&WorktreeRef>
  Inspection.task_bindings() → &[TaskBinding]
  Inspection.batch_id() → Option<&BatchId>
  Inspection.publication() → Option<&Publication>
  Inspection.promotions() → &[Promotion]
  Inspection.auto_task() → Option<&AutoTaskSummary>
  Inspection.source() → &SourceVersion
  Plan = Restart(Restart) | Continue(Continuation)
       | CompletionRepair(Repair) | MergeQuotaRecovery(QuotaRecovery)
  Plan.into_seed() → checkpoint::Seed
```

#### Selecting a resume route

Inspection is read-only. Use the pinned definition when present and otherwise resolve the catalog entry. Refuse a read error, corrupt checkpoint or mismatched run identity. Only a successful lookup can report absence. For an eligible source, apply the first matching row. A failed prerequisite ends the request without falling through.

| Request and source | Route | Required behavior |
| --- | --- | --- |
| Authorized completion repair | `CompletionRepair` | Require reusable state and a finished prefix before the selected completion. Restore compacted outputs, rewind the suffix and reset completion deadlines on the copy. |
| Explicit quota recovery or ordinary resume of a merge-quota hold | `MergeQuotaRecovery` | Require the unsent-merge hold and recorded PR. Match the original batch and PR for automatic recovery. Keep publication and review pins. Remove only that PR's deadline and recheck landing gates. |
| Ordinary resume with frozen auto-task state or a successful step | `Continue` | Preserve the reusable state, including auto-task admission, definitions, deadline, bindings and completed branches even with zero successful steps. |
| Other eligible ordinary resume | `Restart` | Start at the first step from the recorded input with a fresh checkpoint. Keep retry lineage and the resume audit. This remains distinct from a new replay submission. |

See [source selection](../../../crates/orbit-core/src/app/run/resume/plan.rs#L328-L397) and [quota preparation](../../../crates/orbit-core/src/app/run/resume/submit.rs#L244-L271). The application checks input tasks on every route and adds checkpoint tasks only for a retained batch. It checks the workspace claim, source eligibility, owner liveness where required, retry lineage and task bindings. A [missing reused worktree](../../../crates/orbit-core/src/app/run/resume/plan.rs#L61-L87) refuses admission before target insertion or task readmission. A repair grant never confers merge authority.

`SourceVersion` identifies the source run and attempt, resolved definition, input, relevant hold and checkpoint revision or observed absence. The inspected route is a proposal. Core binds its grant to the inspection, workspace, task bindings and intended target attempt. The planner checks agreement and consumes the grant to produce a plan with private payloads. Recheck those bindings before seeding. A checkpoint appearing after an absent read invalidates the inspection too. Reject stale work and require fresh admission.

### State and recovery

```text
job::checkpoint
  Snapshot.run_id() → &RunId
  Snapshot.revision() → Revision
  Snapshot.summary() → Summary
  Port.load() → Result<Snapshot, Error>
  Port.commit(expected: Revision, Progress) → Result<Revision, Error>

job::lifecycle
  Port.observe() → Result<Observation, Error>
  Port.record(Event) → Result<(), Error>

job::recovery
  Recovery::new(&dyn Port) → Recovery
  Recovery.recover(&Failure) → Result<Decision, Error>
  Decision = Retry(Retry) | Resume(Resume) | Escalate(Escalation) | Stop(Reason)
  Port.admit(AdmissionRequest) → Result<Admission, Error>
  Port.settle(SettlementRequest) → Result<Settlement, Error>
```

#### Which run changes

| Operation | Guard | Write and owner |
| --- | --- | --- |
| Seed a new attempt | `app::run::lifecycle` checks the source version and admitted target identity, including the target's initialization state | Initialize the new run from `Seed` once. Leave the source unchanged. |
| Advance a step | The bound run matches the execution request and expected revision and still accepts progress | `checkpoint::Port.commit` applies ordinary progress to that run only. |
| Settle final recovery | Check the bound current run, expected revision, admitted recovery key, task and decision inside the guarded write | `recovery::Port.settle` records the decision and any engine-selected rewind together on the current run. Never follow it with a separate progress commit. |

Use distinct types for a new seed, ordinary progress and a recovery transition. A seed carries its source and target identities. A settlement request carries the admitted recovery key, expected revision, decision and any transition. A revision is an opaque token compared with the relevant stored state under the repository guard. A run ID alone cannot establish freshness. The concrete repository stays in core. The engine never receives a writable source handle.

The application reads the optional source through its repository before a target host exists. It [seeds the target](../../../crates/orbit-core/src/app/run/exec/finalize.rs#L46-L99) before worker handoff. Preserve target controls already recorded, including stop, cancellation, limits and window changes. [Re-key the copy](../../../crates/orbit-core/src/app/run/exec/finalize.rs#L620-L652) while retaining the original batch owner and any admitted final recovery key. Clear run-local parking, steering and interrupted-review markers. Reconcile ownership under the existing admission rules. A failure after insertion follows the [startup failure path](../../../crates/orbit-core/src/app/run/pipeline/admission.rs#L483-L508) without dispatching a worker.

Both foreground and detached execution consume the initialized target. Use `execute` for fresh state and `resume` for a matching reusable target snapshot. A replacement worker hands the initialized target to the shared entry ([worker handoff](../../../crates/orbit-core/src/app/run/pipeline/worker/execute.rs#L206-L217)), which [reloads the started target's checkpoint](../../../crates/orbit-core/src/app/run/exec/entry.rs#L329-L334) before dispatch, so execution continues from the target's own progress (links updated in [ORB-39927]). It never reapplies the source plan.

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
  Dispatcher::new(completion_ports, …) → Dispatcher
  Dispatcher.execute(ActionRequest) → Result<ActionOutcome, Error>

automation::vcs
  git::Reader.observe(GitQuery) → Result<GitFacts, Error>
  git::Writer.apply(GitChange) → Result<GitResult, Error>
  pr::Reader.observe(ForgeQuery) → Result<ForgeFacts, Error>
  pr::Publisher.publish(PublicationRequest) → Result<Publication, Error>
  pr::Merger.merge(MergeRequest) → Result<MergeOutcome, Error>
  validation::CommandPort.run(ValidationRequest) → Result<Execution, Error>
  validation::EvidencePort.retain(Evidence) → Result<Receipt, Error>
```

Each request and error belongs to its named subject. The adapter resolves sandbox and tool access through the authorized host. The [VCS design](../vcs-domain/2_design.md#allowed-dependencies) owns the complete VCS graph. Git and PR share operation identifiers and attribution. Core supplies their adapters. The sketches show selected effects. Give other mutations such as rerunning checks their own operation when needed. Existing deterministic action names stay stable.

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
lifecycle::Registration.seed(job::resume::SourceVersion, AdmittedTarget, job::checkpoint::Seed) → Result<SeededRun, Error>
execution::Execution.launch(SeededRun) → Result<Started, Error>
execution::ExecutionPort.invoke(AdmittedInvocation) → Result<job::Outcome, Error>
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
    └── version_control/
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
  automation::vcs::git::{Reader, IndexWriter, Rewriter, Writer, Integrator} → automation/version_control/git/
  automation::vcs::pr::{Reader, Publisher, Merger} → automation/version_control/forge/
  automation::vcs::validation::CommandPort  → automation/version_control/command.rs
  automation::vcs::validation::EvidencePort → automation/version_control/evidence.rs
```

The adapter translates a typed refusal, stale revision or uncertain effect without silently retrying it. Check the bound run before a mutation. Pre-run lookups use narrower read capabilities without a fabricated run ID. Preserve current audit attribution, worker routing and the refusal of writes to terminal runs.

Local integration already uses this binding. [`git::Integration::bind`](../../../crates/orbit-engine/src/executor/automation/vcs/git/integration.rs) asks [`HostEnvironment::git_integrator`](../../../crates/orbit-engine/src/context/hosts/runtime_host/environment.rs) for the executing run's integration port. The binding and every write carry the calling action (`git_merge`, `handoff_land` or `git_push`) so a refusal identifies the correct operation. The [Core adapter](../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/git/mod.rs) requires an owner, checks any supplied execution ID against the live bound run and rechecks ownership and liveness before every write. A resumed batch can still name its original run for attribution. Custom hosts and test fixtures must grant integration explicitly. If the grant is missing, binding fails before the action records landing intent or issues an integration write.

For validation, [`Command::bind`](../../../crates/orbit-engine/src/executor/automation/vcs/validation/command/mod.rs) takes a command port from the host and resolves the child environment per attempt. [Core](../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/command.rs) executes its request with the delivery settings. The [evidence adapter](../../../crates/orbit-engine/src/executor/automation/vcs/validation/adapter.rs) currently narrows the existing claim and task artifact methods to `EvidencePort`. This keeps the [owner checks](../../../crates/orbit-core/src/adapter/engine_host/runtime_host/validation.rs) in Core while the host capabilities migrate. [`Validation::new`](../../../crates/orbit-engine/src/executor/automation/vcs/validation/mod.rs) receives these collaborators alongside the checkout path and tested revision. Baseline replay receives only the runner.

### What each consumer receives

Only composition sees the complete host. At construction, lend a trait object for the named operation or a concrete collaborator built from it. Keep the underlying adapter private. A constructor, callback or returned value that exposes `Run`, `EngineHost`, the full `RuntimeHost` or a way to obtain more ports breaks this rule.

| Consumer | Supply | Exclude |
| --- | --- | --- |
| Resume planner | Definition, source facts and optional snapshot | Repository, launch and settlement |
| Job executor | Lifecycle and progress ports, concrete recovery and activity dispatchers | Source writes and raw task operations |
| Recovery | Its admission and settlement port | Ordinary checkpoint commits and launch |
| Activity implementation | Its invocation port and resolved sandbox settings | Sibling invocation ports and automation dispatch |
| Validation | Revision facts or a Git reader, command and evidence ports | Git writes, publication and merge |
| Candidate publication | Pinned identity, scoped checkout, validation and publication collaborators | Merge and owner settlement |
| VCS review | Immutable identity, evidence, status and requirements | All effect ports, including reads and clocks |
| Local landing | Checkout facts and a bound Git integration operation | Forge publication and merge |
| Authorized PR landing | Reviewed identity, decision and the PR merge operation | Raw forge client or alternate dispatch path |

Narrow the concrete collaborator too. A reader cannot return a writable repository. Only an admitted owner gets a landing operation. The [Core forge adapter](../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/forge/mod.rs) rechecks the owner role at merge dispatch. Both publication and merge require a [live bound run](../../../crates/orbit-core/src/adapter/engine_host/runtime_host/host/private_vcs.rs). Preserve the [requested and outcome audit records](../../../crates/orbit-core/src/app/task/external_merge/merge_audit.rs), including run, step, task and reviewed head. A lost response permits observation and reconciliation only.

## Composition and dependency direction

The [shared run entry](../../../crates/orbit-core/src/app/run/exec/entry.rs) gives an [admitted invocation](../../../crates/orbit-core/src/app/run/execution/port.rs) to [core composition](../../../crates/orbit-core/src/composition/execution.rs) (landed in [ORB-39845] and [ORB-39846]). Composition builds one host bound to the target and passes it to the existing [engine entry](../../../crates/orbit-engine/src/activity_job/job_executor/execute.rs#L56-L62). This intermediate step retains `&dyn RuntimeHost` at the engine entry. The constructor graph below describes the remaining migration to individual ports under [ORB-39838]. Unrelated preflight and repair callers retain the [host access port](../../../crates/orbit-core/src/app/task/engine_host_port.rs).

### Construction hierarchy

Static dependencies point from core to engine. Inside core, the run app owns the invocation trait and composition implements it on `Run`. The app imports neither composition nor the adapter. Each engine parent exposes a constructor and assembles its immediate children behind it. The order below follows construction, starting with the admitted target.

| Owner and proposed location | Entry point | What it constructs and keeps |
| --- | --- | --- |
| Core application, `app/run/execution/port.rs` | `app::run::ExecutionPort.invoke` | The app prepares an `AdmittedInvocation` from the checked run, request and optional target snapshot. The run parent exposes the trait and input within core. The execution workflow calls `rt.invoke(invocation)` through this trait. |
| Core composition, `composition/execution.rs` | `impl ExecutionPort for Run` | Bind one `adapter::engine_host::EngineHost` per invocation. Lend narrow interfaces to the automation, activity and job constructors below. |
| Engine automation, `automation/dispatcher/` | `Dispatcher::new` | Bind typed action handlers through their subject interfaces. Keep one handler per admitted action. |
| Engine activity, `activity/dispatcher.rs` | `Dispatcher::new` | Construct agent, shell, script and tool handlers from their individual ports. Borrow the automation dispatcher for deterministic actions. |
| Engine job, `job/executor.rs` | `Executor::new` | Construct and own `recovery::Recovery` from its port. Borrow lifecycle, checkpoint and activity interfaces. Build the private pipeline when executing the request. |
| Engine VCS, `automation/vcs/assembly.rs` | `CompletionAction.complete` | At dispatch, construct the [collaborators for the pinned revision](../vcs-domain/2_design.md#assembling-a-resumed-completion). Return an owned outcome. |

The first five rows prepare an invocation. The last runs only if the job reaches that action. Binding a handler in advance never selects a step or decides a review result. The [direct dependency tables](#direct-dependencies) apply inside each constructor too. See the [composition root](../../design-patterns/composition_root.md) and [dependency injection](../../design-patterns/dependency_injection.md) patterns.

### Binding the target run

For a repair of run A, the app inspects A and seeds run B before invoking the engine. A foreground caller and a detached worker enter the same port. The worker reconstructs its invocation from B's admitted record and [B's latest checkpoint](../../../crates/orbit-core/src/app/run/exec/entry.rs). The inspected source never supplies the executing host's identity.

The live binding through `ExecutionPort::invoke` is in [core composition](../../../crates/orbit-core/src/composition/execution.rs#L10-L20): the admitted invocation is consumed with `invocation.into_request()`, and the host is bound with the one-argument constructor plus `with_run_id(request.target)`. Core supplies [additional effects](../vcs-domain/2_design.md#binding-additional-effects) separately when authorized. The constructor graph after those two lines is proposed future work; it omits unrelated action bindings and error conversions.

```rust
// Current composition binding (composition/execution.rs):
let request = invocation.into_request();
let host = EngineHost::new(self).with_run_id(request.target);

// Proposed constructor graph (future work):
let completion = vcs::CompletionPorts {
    git: &host,                         // &dyn git::Reader
    forge: &host,                       // &dyn pr::Reader
};
let automation = automation::dispatcher::Dispatcher::new(completion, /* … */);
let activities = activity::Dispatcher::new(
    &host,                              // &dyn activity::agent::Port
    &host,                              // &dyn activity::shell::Port
    &host,                              // &dyn activity::script::Port
    &host,                              // &dyn activity::tool::Port
    &automation,
);
let executor = job::Executor::new(
    &host,                              // &dyn job::lifecycle::Port
    &host,                              // &dyn job::checkpoint::Port
    &host,                              // &dyn job::recovery::Port
    &activities,
);

match request.snapshot {
    Some(state) => executor.resume(request, state),
    None => executor.execute(request),
}
```

The application verifies the target, request and any reusable snapshot agree before dispatch. In the proposed graph, each field or parameter type coerces the same `&host` to a different trait object. For example, the checkpoint reference exposes `load` and `commit` only. The job constructor passes the recovery reference to `Recovery::new`. The pipeline receives the activity dispatcher and cannot obtain a recovery port from it.

Keep these values local to the call. The executor borrows the activity dispatcher, which borrows the automation dispatcher. All their port references expire before the host drops. Return an owned result or typed error. A worker restart rebuilds the graph from durable state. Never serialize a trait object, store a global host or return a graph borrowing these locals.

### From a checkpoint to a PR observation

The [test that republishes twice](../../../crates/orbit-core/tests/runtime/orphan_adoption/out_of_run_auto_fix.rs#L728-L738) checks the state a resumed run starts from. It records steps 4–7 of A as successful checkpoints, including two synthetic republications (`ddd2`, then `ddd3`). It then asserts that B reuses steps 0–7 for PR 85, that step 8 has no state and is the next cursor, and that the `re_push_2` output pins `ddd3` as the published head. Its substitute worker only waits until the fixture ends, so step 8 and its PR observation never run in that test (clarified in [ORB-39881]).

The trace below is proposed execution, not something the fixture runs. It shows how B's worker should run step 8 and observe the pull request after the seeded handoff. The separate refreshed-head test calls `pr_complete` directly and does not make the PR 85 test an end-to-end check of this path.

```text
run::exec → command chokepoint → run application
  ├─ inspect A through job::resume::Planner
  └─ admit and seed B, then launch the worker

worker for B
  └─ ExecutionPort.invoke
      └─ job::Executor.resume → pipeline
          └─ activity::Dispatcher.dispatch
              └─ automation::dispatcher::Dispatcher.execute
                  └─ vcs::CompletionAction.complete
                      └─ delivery::completion::Completion.complete → poll
                          └─ pr::ReadView.status
                              └─ pr::Reader.observe → EngineHost(B)
```

The last two calls are in place. The [completion driver](../../../crates/orbit-engine/src/executor/automation/vcs/delivery/complete/drive.rs) borrows a `pr::ReadView` from the existing run-bound host and keeps it across polls (isolated in [ORB-39841]). The view can only read. Core uses the shared [PR wire protocol](../../../crates/orbit-engine/src/executor/automation/vcs/operations/pr/mod.rs), whose [typed private operation identifiers and PR wire-label constants](../../../crates/orbit-engine/src/executor/automation/vcs/operations/identifier.rs) were introduced in [ORB-39847]. [ORB-39849] wired Core to this protocol and separated its [forge transport](../../../crates/orbit-core/src/adapter/engine_host/automation/version_control/forge/transport.rs), which selects the quota class, sends the request and decodes JSON. The [status view](../../../crates/orbit-engine/src/executor/automation/vcs/pr/status.rs) interprets the opaque answer with the PR parser.

In the proposed path, the adapter returns typed forge facts or an error. The PR domain interprets the facts, review evaluates immutable inputs and delivery decides how to proceed. The job records ordinary progress through B's checkpoint port. A final recovery decision follows the [separate settlement path](#which-run-changes). Neither path rewrites A.

The host callback may reach the named recovery operation, never the enclosing dispatch loop. Keep the existing [app order](../../architecture/orbit-core.md#app-order) and [crate boundaries](../../../ARCHITECTURE.md). The command runtime, execution scope and job executor have separate responsibilities.

## Direct dependencies

These tables list all permitted direct production dependencies **between sibling subjects** in each proposed namespace, including references in signatures, fields, aliases and callbacks. Read each row from consumer to supplier. Consumers grouped in a cell have identical permissions and no access to one another. An omitted edge is forbidden, even through an intermediary that hands back the supplier.

Parents construct their immediate children through the exposed interfaces. A child cannot reach back into the parent's dispatcher or assembler. Shared inputs belong in a lower contract with no dependency on either caller. Below these tables, keep private leaves independent unless their parent declares a narrower order, as [validation does](../vcs-domain/2_design.md#allowed-dependencies). Follow STD-02 §R6 and §R39 when implementing these boundaries.

### Job

| Consumer | May directly use | Purpose |
| --- | --- | --- |
| catalog | none | Resolve and validate definitions |
| checkpoint | none | Represent snapshots, seeds, progress and checked transitions |
| lifecycle | none | Observe and record the bound job's events |
| resume | catalog, checkpoint | Interpret the definition and source snapshot and produce a seed |
| recovery | checkpoint | Select an in-run transition and request settlement |
| pipeline | catalog, checkpoint, lifecycle | Advance steps and emit events |
| executor | pipeline, checkpoint, lifecycle, recovery | Run the pipeline and apply recovery decisions |

The job parent constructs the planner separately from the executor. Recovery never calls the resume planner. The executor gives the pipeline its activity dispatcher and handles failures returned from the pipeline. A checkpoint cannot emit lifecycle events.

### Activity

| Consumer | May directly use | Purpose |
| --- | --- | --- |
| sandbox | none | Describe the requested execution scope |
| agent, shell, script, tool | sandbox | Use their own invocation ports under that scope |
| dispatcher | agent, shell, script, tool | Select one invocation or forward a deterministic action to automation |

The activity parent constructs each selected invocation with its own port. An agent cannot invoke the tool sibling directly. A tool requested by an agent follows the host's existing authorized tool path.

### Automation

| Consumer | May directly use | Purpose |
| --- | --- | --- |
| ci, dependabot, task, review, vcs | none | Own the action's typed request, outcome and effects |
| dispatcher | ci, dependabot, task, review, vcs | Decode the action and call its selected entry point |

The automation parent assembles the chosen action. Its review actions are distinct from the pure policy inside `vcs::review`. Only the [VCS table](../vcs-domain/2_design.md#allowed-dependencies) grants edges within VCS. Across engine namespaces, job execution may call the activity dispatcher, the activity dispatcher may call the automation dispatcher, and job and activity may use pure expression transforms. No reverse calls are allowed.

### Run application

| Consumer | May directly use | Purpose |
| --- | --- | --- |
| catalog | none | Find the definition to resolve |
| admission | none | Check authority and bindings against supplied facts |
| lifecycle | admission | Register an admitted target, seed it and record its lifecycle |
| observation | catalog, lifecycle | Project definitions and recorded state through read interfaces |
| execution | lifecycle | Launch a seeded run and handle cancellation and worker exits |
| recovery | admission, lifecycle | Check and settle the bound attempt or report a proposed handback |
| submission | catalog, admission, lifecycle, execution | Admit a new submission or explicit replay and launch it |
| resume | catalog, admission, lifecycle, execution | Inspect a source through the engine, admit the target, seed and launch |

The run parent wires these workflows. If delivery recovery proposes a new attempt, the parent routes that result through resume admission after the callback returns. Recovery cannot launch execution, invoke resume or re-enter the command. The adapter reaches only the named recovery methods. The app never imports the adapter.

## Completion repair and final recovery

### Inspecting a completed run

The [resume planner](../../../crates/orbit-core/src/app/run/resume/plan.rs#L332-L397) currently reads the pipeline and [rewinds it](../../../crates/orbit-core/src/app/run/resume/completion_repair.rs#L50-L130) before the [executor restores outputs](../../../crates/orbit-engine/src/activity_job/job_executor/execute.rs#L548-L574). Pass the resolved job and source snapshot to the planner. Retain the pinned definition when one exists. The engine returns the following read-only facts.

| Current read | Inspection result | Application use |
| --- | --- | --- |
| Auto-task state or any successful step | Reusability and frozen auto-task summary | Preserve the original deadline, definitions and completed branches even before the first successful step. |
| `pipeline["pr_open"]["pr_number"]` | Published PR identity or absence | Refuse a merge-quota resume without its publication. |
| [Review checkpoints](../../../crates/orbit-core/src/app/run/resume/binding.rs#L65-L114) | Verified per-task promotions from the reusable prefix of this job and run | Restore review only for a resume that reaches completion. |
| [Batch and task ownership](../../../crates/orbit-core/src/app/run/resume/binding.rs#L116-L156) | Always include input tasks. Add checkpoint tasks only for a retained batch. | Check machine and retry lineage. Refuse foreign claims before copying state or dispatching. |

Core authorizes a scoped repair. The engine expresses the [existing input changes](../../../crates/orbit-core/src/app/run/resume/completion_repair.rs#L133-L144) through `auto_fix`, `footprint_deferred` and `out_of_run_auto_fix`. It selects the first completion after the latest recorded push, ignoring skipped pushes with null output. Preserve the existing fallback to the first completion and refusal when earlier steps are incomplete. Recheck authority and snapshot identity at commit. An operator block or a changed binding must survive a stale request.

### Applying an in-run recovery

The engine [requests admission](../../../crates/orbit-engine/src/activity_job/job_executor/final_recovery/attempt/admit.rs#L245-L261). [Core records admission](../../../crates/orbit-core/src/app/run/final_recovery.rs#L98-L138) before the activity starts so a restart cannot spend that recovery again. The [engine already supplies](../../../crates/orbit-engine/src/activity_job/job_executor/final_recovery/attempt/conclude.rs#L588-L600) `resume_step_index` and `preserved_steps`. It requests preserved publication history only for a resume without a repair commit. The [adapter forwards settlement](../../../crates/orbit-core/src/adapter/engine_host/runtime_host/recovery.rs#L159-L165).

| Current path | Collection behavior to characterize before migration |
| --- | --- |
| [Final recovery](../../../crates/orbit-core/src/app/run/final_recovery.rs#L400-L410) | Keep prefix and selected steps in `step_states`, `step_outputs` and `skipped_steps`. Keep only the prefix in `compound_outputs` and `script_output_sets`. |
| [Completion repair](../../../crates/orbit-core/src/app/run/resume/completion_repair.rs#L117-L129) | Remove the replayed suffix from all five. Also prune `step_output_pointers`, `pipeline_patches` and corresponding entries in `pipeline`. Reset cursor and completion deadlines. |

The difference alone does not establish a defect. Keep distinct transitions. The engine selects what survives. [PipelineState](../../../crates/orbit-types/src/workflow/run/state/pipeline.rs#L29-L41) would own checked methods applying those changes to its representation. Move callers to those methods before making the step collections private. Preserve the wire format and [restoration of compacted outputs](../../../crates/orbit-types/src/workflow/run/state/pipeline.rs#L755-L789). The lower contract must never import the engine. A public method on a shared value still needs review of its callers.

For a resume decision, include the transition in the settlement request. For a task effect, persist intent before the idempotent operation and record the outcome last. Use the original admitting run's key even after a restart. A claimed worker leaves task settlement to its owner. [Replay of a recorded terminal outcome](../../../crates/orbit-core/src/app/run/final_recovery.rs#L159-L205) is a read. Refuse conflicting decisions and any new write to a terminal run.

## Placement of existing responsibilities

| Current location | Proposed home |
| --- | --- |
| `app/run/exec/entry.rs` | Application launch and audit setup in execution, job steps in the engine |
| `app/run/resume/plan.rs`, `submit.rs` and `completion_repair.rs` | Application authority, lineage and quota admission, engine inspection and replay planning |
| `app/run/exec/finalize.rs` seeding | Engine prepares the seed, application lifecycle guards target initialization and ownership reconciliation |
| `app/run/resume/source_repair` and `pr_repair` | Application delivery recovery for admission and adoption, engine VCS for execution |
| `app/run/final_recovery.rs` | Application admission and settlement, engine transitions, state methods for field updates |
| `app/run/pipeline/worker` | Application launch policy, runtime supervision and resource sampling |
| `app/run/record` | Application lifecycle coordination and existing repositories |
| `app/run/script_step` | Engine activity execution and host script adapter |
| `app/run/delivery_attention`, `reliability` and `dashboard.rs` | Run observation |
| Engine `context` and host groups | Resolved data beside the subject, ports beside callers, concrete bindings in core |

## Review and compatibility

Review the [route selection](#selecting-a-resume-route), [write ownership](#which-run-changes), [consumer capabilities](#what-each-consumer-receives) and [direct dependencies](#direct-dependencies) separately. These are proposed contracts. The [decision record](4_decisions.md) remains open.

Before an implementation, inventory supported public paths and consumers, including unbound activity calls and test support. Preserve command, audit, error and persistence contracts. Keep any needed compatibility exports at the supported outer boundary. No shell command, new crate edge, serialized record or runtime behavior changes in this proposal.

Before moving code, characterize these cases through the existing entry points. Compare selected steps, stored state, task effects, audit rows and mutation counts.

| Exercise | Require |
| --- | --- |
| No usable state, frozen auto-task before first success, unreadable state | Restart, continue with original deadline, and error respectively |
| Skipped push and compacted successful delivery | Choose the last real publication and restore the reusable prefix |
| [Quota recovery](../../../crates/orbit-core/tests/runtime/source_repair/completion/quota.rs#L441-L521) | Retain pins, reset only the relevant deadline and refuse changed head or base |
| [Missing checkout](../../../crates/orbit-core/tests/runtime/source_repair/escalated_publication.rs#L446-L478), foreign claim or expired grant | No task readmission or worker dispatch |
| Source changes before seed, target stop before startup, worker restart after progress | Reject stale inspection, retain the stop and resume from target progress respectively |
| [Interrupted final recovery](../../../crates/orbit-core/tests/runtime/final_recovery.rs#L479-L680) | One admission, no duplicate effect and no checkpoint rewind without its recorded decision |
| Same review facts twice, then changed head or ambiguous merge | Same decision without I/O, invalidate on change, reconcile uncertainty without repeating the merge |
| Forbidden sibling import or a reader exposing a writer | Reject the import or constructor in the future dependency and compile checks |
| Resume B, interrupt it after progress and replace its worker | Rebuild the host for B, retain B's cursor and observe no calls for reused steps or writes to A |
| Supply only a fake PR reader to the status check | Observe the expected PR once per lookup and propagate read failures. A merge call through that reader must fail to compile. |

## Task References

- [ORB-39570] — recorded the run boundary design and its review.
- [ORB-39838] — tracks the epic migrating Orbit run execution and VCS.
- [ORB-39841] — isolated PR status observation behind `pr::ReadView` in completion polling.
- [ORB-39845] — defined the admitted run execution port (`ExecutionPort`).
- [ORB-39846] — bound one host per target invocation in `composition/execution.rs`.
- [ORB-39847] — typed private VCS operation identifiers and PR wire labels.
- [ORB-39849] — wired Core to the shared PR wire protocol and separated forge transport, publication and audited merge.
- [ORB-39881] — clarified what the PR 85 resume fixture exercises.
- [ORB-39927] — updated the replacement-worker links to point at checkpoint reload and host binding.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

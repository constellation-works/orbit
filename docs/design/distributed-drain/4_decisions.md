---
title: Distributed Drain — Decisions
owner: claude
created_date: 2026-09-18
updated_date: 2026-12-31
last_validated: 2026-12-31
status: Draft
feature: distributed-drain
doc_role: decisions
type: design
summary: Pull-based admission, durable request and attempt identity, machine-scoped run lookups, record-owned settlement, owner ordering, explicit landing authority, the epic and triage retirements, retained ship sweep, before-PR review on claimed leaves, non-pruning footprints, and scarcity-aware admission order.
tags: [distributed-drain, multi-host, decisions]
paths: ["crates/orbit-core/assets/jobs/workspace_auto_pipeline.yaml", "crates/orbit-runtime/src/stored/locks/"]
related_features: [distributed-drain, federated-mcp, host-registry]
related_artifacts: [ORB-12488, ORB-13992, ORB-13908, ORB-14247, ORB-14938, ORB-17304]
---

# Distributed Drain — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

## Followers pull; the owner never places

**Recorded:** 2026-09 · [ORB-12488]

### Context

Two hosts, different capacity, one of them a laptop that sleeps. The first sketch was a master that
round-robins tasks to followers. That requires the master to know each follower's slot count, to
notice when a follower dies, and to reclaim what it pushed there — a liveness protocol and a worker
table, which is the fleet control plane host-registry's vision explicitly forbids reviving.

### Decision

A host with a free slot asks the owner for work. The owner answers from its backlog and records
the execution machine its trusted invocation context names on each claim. Capacity stays local; it is not declared per
call. There is no liveness protocol. A follower that disappears stops taking new work; existing
claims remain until settlement or deliberate recovery.

### Consequences

- The owner has no worker table, no placement logic, and no host-specific configuration at all:
  after [ORB-12564] an SSH login to the owner is what admits a follower, and the destination
  keeps no per-caller row (see [SSH login is the admission; machine labels are
  attribution](#ssh-login-is-the-admission-machine-labels-are-attribution)).
- Joining or leaving the drain is a follower-side action.
- Cost: the owner cannot distinguish a dead follower from an unreachable one. Operators must
  inspect claim/run evidence and explicitly reclaim work; TTL expiry is not proof of death.

## `in-progress` plus a held task lock is the claim

**Superseded by:** [Requests identify admissions and claims identify attempts](#requests-identify-admissions-and-claims-identify-attempts). The original rationale below is retained as history.

**Recorded:** 2026-09 · [ORB-12488]
**Code anchors:** `crates/orbit-core/assets/activities/classify_workspace_auto_tasks.yaml`, `crates/orbit-core/src/runtime/task/locks/index.rs::lock_context_files_for_task`

### Context

A local drain's claim record is the live `task_auto_pipeline` run carrying a task; the task itself
stays `backlog` until the child moves it. That record is process-local and invisible to another
host. A lease-and-heartbeat scheme was drafted and rejected as machinery: it adds a row type, a
renewal timer, an expiry sweep, and a `stale_lease` error class to protect against a failure the
store already represents.

### Decision

`orbit.task.pull` moves each admitted task to `in-progress` and reserves its locks in one
transaction. That pair is the claim, on every host including the owner. No lease, no renewal, no
new table. Admission on any host treats an `in-progress` task with a held lock as carried and
nothing else as carried.

### Consequences

- One admission code path for local and pulled work; the "live wrapper run is the claim" special
  case in classify retires.
- Every existing status guard, TTL, and recovery path applies to pulled tasks unchanged.
- Cost: a pulled task is `in-progress` before any run exists for it, so the window between pull and
  the follower's first step has no run id to inspect. If the follower crashes in that window the
  task looks like an abandoned run with no run.

## Order lives in one owner queue, and a pull takes one task

**Superseded by:** [Owner ordering does not require a materialized queue](#owner-ordering-does-not-require-a-materialized-queue). The original rationale below is retained as history.

**Recorded:** 2026-09 · [ORB-12488]

### Context

The first draft of the pull tool took a `slots` count, an `allowed_crews` filter, and a scan bound,
and walked the backlog per call. That puts dependency readiness, priority order, and conflict
admission inside every call and lets each caller shape the answer — three hosts, three partial
schedulers. Dependencies were the tell: a per-call walk has to re-derive which tasks are ready
every time, on every host.

### Decision

The owner maintains one ordered ready queue per workspace (dependencies satisfied, priority/age/tag
order). `orbit.task.pull` pops the first conflict-free entry, one task per call,
with no count, no capacity declaration, and no crew filter. A follower that wants more calls again.

### Consequences

- Order is decided once, on the owner, by the readiness rules that already exist. Followers cannot
  disagree with it or with each other.
- The tool input shrinks to the selector, version parity, and run context.
- Crew-aware pulling is deferred until crews are auto-assigned by complexity; at that point crew is
  a property of the queued task, not a caller filter.
- Cost: a follower with N free slots makes N round trips per drain iteration, and a queue whose
  head conflicts is re-walked by every caller until the head clears.

## Validation runs where the work ran; the owner only lands

**Superseded by:** [Landing consumes durable evidence and explicit completion authority](#landing-consumes-durable-evidence-and-explicit-completion-authority). The original rationale below is retained as history.

**Recorded:** 2026-09 · [ORB-12488]

### Context

The constraint is Cargo. If followers implemented and the owner validated, every build would still
happen on the owner and the ceiling would not move.

### Decision

The follower runs the full leaf pipeline through push and `pr_open` in its own worktree, including
build, test, and the review gate. The owner performs only store writes and, through its existing
sweep, the merge.

### Consequences

- Follower capacity is real capacity: N followers give N times the build slots.
- The owner needs no warm target directory for follower tasks.
- Cost: the merge is authored on the owner from a branch it never built. CI on the PR is the check
  that the follower's validation was honest.

## The owner is the always-on host that followers can reach

**Recorded:** 2026-09 · [ORB-12488]

### Context

Pull means the follower initiates the connection, so only the owner must accept SSH. On the
operator's setup the Linux box accepts SSH over the tailnet and LAN; the Mac requires a
local-network grant per hosting app, sleeps, and has had its launchd drain clock die undetected
twice. Its CLI OAuth is also revoked by the desktop app's sessions.

### Decision

The owner checkout for a shared workspace lives on the host that is always on and already accepts
inbound SSH. Laptops are followers. This is an operator rule, not a code check.

### Consequences

- The single drain clock and the store live where they are least likely to stop.
- The Mac's current independent `ws_orbit` must be re-registered as a replica before pull mode is
  useful.
- Cost: the operator's interactive front-door sessions on the Mac now write task state over SSH
  rather than to a local store, and are blocked when the box is unreachable.

## Execution provenance is the destination's `machine_id`, stamped at write time

**Recorded:** 2026-09 · [ORB-12488]

### Context

Runs, task run links, and artifacts have never recorded where they were produced because there was
one host. A follower's run id is meaningless on the owner without the host it belongs to, and a
payload that names its own host can name any host.

### Decision

Every run, run link, and artifact carries the stable `machine_id` (with `host_id` for display) of
the host that produced it, set by the host that writes the record — or, for writes that arrive
over federated MCP, by the owner from the trusted runtime invocation context that fences the
claim. A forwarded machine label is attribution and never becomes provenance on its own, so a
remote write whose execution context is unknown reads as unknown rather than as the caller it
claims to be. Fields are additive and nullable; absent means unknown.

### Consequences

- Cross-host references (`job_run_id` + `job_run_host`) are resolvable without a fleet table.
- Provenance cannot be spoofed by a follower payload: a label in the payload is not the source.
- Cost: one schema bump across run, task, and artifact records, and every existing row reads as
  unknown until a run touches it.

## Epic is a tag, not a pipeline

**Recorded:** 2026-09 · [ORB-12488]
**Code anchors:** `crates/orbit-runtime/src/stored/locks/index.rs::lock_context_files_for_task`, `crates/orbit-types/src/task/epic.rs::EPIC_TAG`, `crates/orbit-core/assets/jobs/workspace_auto_pipeline.yaml`

### Context

The epic path gave one large body of work a single worktree, a sequential child drain, a
descendant-union reservation, and its own finisher agent. It pinned a drain slot for the epic's
life, shadowed unrelated leaves through the union reservation, needed its own admission exclusions
in two activities, and cannot run anywhere but the owner. A second host made the cost visible; the
benefit — one review artifact — was never worth it against a task a strong crew can take whole.

### Decision

Remove the epic pipeline, orchestrator, reservation union, admission exclusions, and GC rule. Keep
parent/child relations as plain hierarchy. Keep `epic` as a tag meaning *one large task for a
top-tier crew*, read by crew selection and ignored by admission.

### Consequences

- One admission path, one footprint rule (a task's own `context_files`), one leaf pipeline.
- Large work is one leaf; its size shows up as slot time, not as special machinery.
- The epic-owning resident-orchestrator design was removed; its drain-window and slot-refill work
  lives on in `workspace_auto_pipeline`. [ORB-21229] rewrote the resident orchestrator from scratch
  as coordination only (no worktree, no pinned drain slot, no admission path):
  [resident-orchestrator](../resident-orchestrator/1_overview.md). This decision stands under it.
- Cost: a big task no longer gets a stable, reattachable worktree across runs; a crash mid-epic
  restarts from the branch, like any other leaf.

## Blocked tasks wait for a reader, not a classifier

**Recorded:** 2026-09 · [ORB-12488]
**Code anchors:** `crates/orbit-core/src/app/automation/incidents.rs`, `crates/orbit-core/src/app/task/final_recovery/apply.rs::apply_final_recovery`, `crates/orbit-core/assets/jobs/blocked_task_recovery_pipeline.yaml`

### Context

Failed-run triage had an agent classify each failed run and re-backlog the environmental ones. It
reads the run from the local store, so a task blocked by a follower's failure is invisible or
misread on the owner. Its value was saving a human a look; its risk was hiding host-specific
failures behind an automatic retry.

### Decision

Remove the triage pipeline, routine, activities, and recursion guard. A failed run parks its task
in `blocked` with the failure and `job_run_host`; re-backlogging is a human or orchestrate-skill
transition.

### Consequences

- Terminal failed-run classification and automatic re-backlogging are removed. In-run
  `step_failure_recovery` remains; it may invoke an LLM against failure output within its existing
  authorization and recovery budget. Retirement does not disable that separate mechanism.
- Environmental failures accumulate in `blocked` until someone looks.
- Cost: the 30-second-read diagnosis triage attached is gone; the reader gets the raw failure.

**Amended by [ORB-13897].** Final recovery now reads a terminally failed task before a human
does. It is not a classifier that re-backlogs: an agent proposes one typed decision, and a
deterministic applier re-checks it against the base branch, a 2-per-24 h requeue bound, and any
human change since the failure. A requeue needs evidence the environment changed, and anything
uncertain still parks the task in `blocked`, now with a diagnosis and a named human action. See
[Final recovery decides; a deterministic applier acts](../activity-job/4_decisions.md#final-recovery-decides-a-deterministic-applier-acts).

## Requests identify admissions and claims identify attempts

**Recorded:** 2026-09 · design-review revision of the contract authored by [ORB-12488].
**Code anchors:** `crates/orbit-runtime/src/stored/locks/`, `crates/orbit-engine/src/executor/automation/vcs/commit/handoff.rs::load_handoff_context`

### Context

Status and a reservation prevent some duplicate admission, but a lost response can strand a claim
and a returning worker can encounter the same task status under a replacement attempt. Existing
run ownership checks are valuable but must be carried across hosts and checked inside mutations.

### Decision

Give every intended pull a durable request ID and every admitted attempt a distinct claim ID.
Record the request receipt with admission. Bind the claim to the execution machine its trusted
runtime invocation context names, and to one leaf run. Check it atomically on worker mutations and revoke it before reassignment.
No heartbeat or automatic reclamation is introduced. Age and TTL support inspection only.

### Consequences

- Retries can recover the original admission without consuming another task.
- Stale workers cannot overwrite a replacement's authoritative evidence or release its reservation.
- Cost: receipts, claim phases, owner write fencing, and explicit recovery become required v1
  storage/API work. Reclamation remains a human or supervised orchestrator responsibility.

## Owner ordering does not require a materialized queue

**Recorded:** 2026-09 · design-review revision of the contract authored by [ORB-12488].
**Code anchors:** `crates/orbit-core/src/unit/admission/backlog_exclusion/ordering.rs::sort_tasks_for_automatic_dispatch`

### Context

The earlier contract coupled centralized priority to a maintained queue projection and treated
per-request readiness evaluation as a second scheduler. An authoritative query on the owner has
one scheduler too, without a second consistency boundary for cache invalidation.

### Decision

Use a logical ordered query and revalidate within admission. A projection is optional optimization.
Pull takes one task. V1 participants must execute every eligible workspace task; future eligibility
filters may remain owner-evaluated without transferring priority authority to callers.

### Consequences

- One ordering/comparison contract serves readiness reporting and actual admission.
- Invalid entries yield diagnostics without blocking unrelated work.
- Cost: transactional selection can scan a conflicting prefix repeatedly. If measured contention
  warrants caching or bounded internal scans, preserve exact readiness and ordering semantics.

## Landing consumes durable evidence and explicit completion authority

**Recorded:** 2026-09 · design-review revision of the contract authored by [ORB-12488].
**Code anchors:** `crates/orbit-core/assets/jobs/task_landing_pipeline.yaml`, `crates/orbit-engine/src/executor/automation/vcs/pr/merge.rs`, `crates/orbit-core/src/unit/landing/mod.rs`

### Context

The existing ship sweep starts backlog execution; it does not complete arbitrary review tasks.
The existing completion action also depends on an execution run and local worktree. Treating
follower promotion as a complete handoff would leave delivery stuck or lose its evidence gates.

### Decision

Validate where execution happens, then submit a durable candidate, validation evidence, and typed
`review_policy: none` / `not_required` disposition to a new owner-side landing consumer. Admission
and review promotion never grant merge rights. Completion requires a recorded authorization and
pinned delivery evidence. Persist external merge intent and reconcile uncertain outcomes before task
reassignment or completion. Conflicts require a newly validated repair, not an owner-side
unvalidated rebase.

### Consequences

- The owner can land a candidate without resolving follower-local paths or rebuilding its code.
- Review-only delivery remains distinct from authorized merge and verified completion.
- Cost: a handoff store/consumer and adaptation of existing completion checks are required. Failed
  landing can hold a review lock until repair or explicit recovery, limiting throughput.

## Explicit drains replace the unused ship sweep

**Superseded by:** [Ship sweep remains an admission entry point](#ship-sweep-remains-an-admission-entry-point). The original decision below is retained as history.

**Recorded:** 2026-09 · the owner requested retirement during revision of the design authored by [ORB-12488].
**Code anchors:** `crates/orbit-core/assets/routines/ship_sweep.yaml`, `crates/orbit-core/assets/jobs/workspace_ship_pipeline.yaml`, `crates/orbit-core/src/app/routine/`

### Context

The scheduled ship sweep exists to start a workspace backlog drain. The owner has never used it and
has no intended use for it. Keeping it disabled would still retain its wrapper, seeded workspace
configuration, documentation, and migration burden alongside explicit drain invocation.

### Decision

Remove the ship-sweep routine, its seed, and the `workspace_ship_pipeline` wrapper. Keep explicit
owner/follower drain commands. Authorized landing is driven by durable requests for accepted
handoffs, with restart recovery; it must not depend on or recreate a scheduled backlog sweep.
The generic scheduler and unrelated routines remain.

### Consequences

- There is one explicit way to start the workspace drain, with local or pull execution mode.
- Landing can complete authorized work even when no drain is running.
- Cost: operators who configured ship-sweep instances must remove or retarget them and reconcile
  active wrappers during migration. The built-in periodic backlog-start feature is no longer
  available; this change installs no replacement schedule.

## Ship sweep remains an admission entry point

**Recorded:** 2026-09 · the owner reversed ship-sweep retirement after review of [ORB-12488].
**Superseded by:** [7.3 Ship sweep](./2_design.md#73-ship-sweep). The original decision below is
retained as history.
**Principles:** CP-3 over CP-4: every retained entry point uses the same claim admission and
serialization semantics, at the cost of claim-aware admission and capacity coverage on each.
CP-9: the owner reversed retirement after review found the independent CLI dispatch path the
original proposal missed.
**Code anchors:** retired seeded-copy provenance: `crates/orbit-core/assets/routines/retired/ship_sweep.yaml`;
current owner dispatch: `crates/orbit-core/assets/jobs/workspace_auto_pipeline.yaml` and
`crates/orbit-cli/src/command/run/ship.rs`.

### Context

The earlier removal proposal covered the seeded routine and wrapper but missed the independent CLI
dispatch path. The owner now wants the feature retained.

### Decision

Keep all three entry points and their existing opt-ins. Adapt them to common claim admission; none
may rediscover and dispatch around owner serialization or imply completion authority. Preserve
schedules and enablement without enabling new ones. The handoff consumer remains independent of
whether a sweep or drain is running.

### Consequences

- Existing scheduled and explicit starts remain supported.
- Cost: every retained entry point needs claim-aware admission and capacity coverage.

## V1 review policy is none

**Recorded:** 2026-09 · the owner narrowed v1 after review of the contract authored by [ORB-12488].
**Superseded by:** [A claimed leaf runs the before-PR review its claim captured](#a-claimed-leaf-runs-the-before-pr-review-its-claim-captured)
**Code anchors:** `crates/orbit-core/src/app/review/gate/`, `crates/orbit-core/assets/jobs/task_pr_pipeline.yaml`

### Context

The previous handoff required reviewed SHAs and review artifacts even though the default `none`
policy produces neither. Supporting multiple review timings would require distinct handoff and
completion contracts.

### Decision

V1 admits only `review_policy = none` on both owner and executor. Capture it on the claim and carry
an explicit `not_required` disposition alongside candidate/base SHAs and validation artifacts. Do
not fabricate reviewed SHAs or run an automatic review. Review task status remains the delivery
handoff state; completion still requires explicit authorization and verified landing evidence.

### Consequences

- Default no-review execution can produce a valid handoff without pretending a review happened.
- Cost: workspaces configured for before-PR review must explicitly turn it off or wait for a later
  version; pull never silently downgrades their policy.
- Narrowed by [ORB-13992]: `operation.review_policy` became the `review.before_pr` switch plus the
  `delivery-code-review` auto-task flag. Admission keys only on the `before_pr` each endpoint
  captured; after-landing review runs on the owner after landing and never refuses a pull. Protocol
  revision 5 carries `caller_before_pr` and `ship.before_pr`.
- Prepared by [ORB-13895]: revision 6 captures the owner's before-PR review contract on the claim
  and lets a handoff carry typed before-PR evidence the owner verifies and records. Admission still
  refuses `before_pr` until an executor declares the gate.

## A claimed leaf runs the before-PR review its claim captured

**Recorded:** 2026-10-04 · [ORB-13908], at the owner's direction to run the [ORB-13989] reviewer model
on claimed leaves, gated on the `review.before_pr` the claim captured ([ORB-13992], [ORB-13895]).
**Code anchors:** `crates/orbit-store/src/claim/admission/refusal.rs::admission_refusal`,
`crates/orbit-runtime/src/stored/job_runs/pull.rs` (`claimed_leaf`, `claim_review_admission`),
`crates/orbit-core/src/app/review/gate/context.rs::claimed_leaf_claim`,
`crates/orbit-core/src/app/review/gate/settle/output.rs::handoff_evidence`,
`crates/orbit-core/src/unit/pull_drain/refill/owner.rs::reviewer_refusal`,
`crates/orbit-core/assets/jobs/task_claimed_pr_pipeline.yaml`

### Context

V1 admitted pulls only with `review.before_pr` off on both endpoints, so a workspace that wanted
every candidate reviewed before its PR could not use followers. The claim already pins the owner's
review contract (crew, minutes, contract version) and the owner already verifies typed before-PR
evidence at acceptance; what was missing was a leaf that runs the gate on a follower, where the
task lives in the owner's store and the follower may not write it.

### Decision

The owner's captured contract alone decides whether a claimed leaf is reviewed. The executor's own
`review.before_pr` is diagnostic and never refuses or changes a pull; the store seeds the leaf's
review admission from the claim's ship contract when it creates the leaf, so the follower's
settings never reach it. An executor declares `review_gate` because its PR leaf runs the gate; the
ladder still refuses an owner with `before_pr` on for a leaf that does not, or for the local ship
mode, where no gate runs.

On the follower the gate is the owner pipeline's gate with three substitutions:

- **Task facts come from the claim.** The gate reviews exactly the claimed task as the bound run,
  read through the worker binding, instead of matching a local `job_run_id`.
- **The ledger stays on the follower, keyed to the claim.** The claim ID is the lineage root: a
  claim is one delivery attempt and is never resumed.
- **Every task write crosses the binding as claim evidence.** The manifest, report, certificate
  and verdict comment land on the owner's task; selector widening does not happen on the leaf
  (the claim footprint is fixed until handoff) and the certificate lists the selectors the owner's
  acceptance will add.

A follower that cannot run the captured reviewer crew — unset, unresolvable, or excluded from its
window — refuses before it requests a claim, at `orbit run auto --pull` and on every drain pass,
rather than claiming a task whose gate would escalate.

The alternatives were to keep requiring both endpoints to agree, which made a follower's local
setting able to veto or, worse, skip a review the owner asked for; or to run the review on the
owner after handoff, which would put an agent on the owner for every follower delivery and review
a PR that is already open.

### Consequences

- A `reject` or `incomplete` verdict fails the leaf before push; its failure settlement blocks the
  task on the owner, where the findings comment already is, the same escalation as the owner path.
- The owner checks the handed-off certificate against its own copy and observation at acceptance,
  so a follower cannot claim a review it did not record on the owner.
- Cost: the certificate's task-meaning digest is the claim's footprint before acceptance widens it.
  A delivery whose candidate touched paths outside the footprint no longer matches the certificate
  once accepted, so after-landing coverage reviews it again; the fail-safe direction, paid in
  reviewer time.
- Cost: report staleness compares the owner's artifact timestamp with the follower's attempt start,
  so owner/follower clock skew larger than the reviewer's runtime can read a fresh report as stale
  and escalate the review as `incomplete`.
- Cost: every follower serving a before-PR owner must have the owner's review crew configured and
  runnable; one that does not stops pulling until it does.

## Declared context survives missing filesystem targets

**Recorded:** 2026-09 · the owner requested removal of context-file pruning after review of [ORB-12488].
**Code anchors:** `crates/orbit-runtime/src/base/path/declared_context.rs::declared_context_files`, `crates/orbit-runtime/src/stored/locks/index.rs::TaskLockIndex::declared_lock_surface`, `crates/orbit-core/src/app/task/context_repair.rs` (landed in [ORB-12490], replacing the former envelope-context existence pruning in the locks module)

### Context

Filesystem-existence pruning drops selectors for files a task intends to create. On a follower, that
also lets an owner-computed status lock lose declared scope after reservation expiry.

### Decision

Canonicalize and boundary-check declarations without dropping absent files or symbols. Apply the
same rule to task context storage/projections, reservations, and status locks. Freeze the admitted
canonical footprint through execution and review, independent of checkout contents. Empty declared
context remains a pre-admission diagnostic requiring operator correction, not a zero-file claim.

### Consequences

- New-file work retains its declared conflict protection before creation and after TTL expiry.
- Cost: obsolete selectors continue holding locks until deliberately corrected; declarations
  already pruned from stored tasks need history-backed restoration (`orbit task lint
  --restore-pruned`, which re-declares only what a `context_files_pruned` history entry recorded)
  or operator repair.

## SSH login is the admission; machine labels are attribution

**Recorded:** 2026-09 · the owner's backlog-audit decision, 2026-09-19, reconciling this design with
the caller-authorization removal shipped in [ORB-12564]; applied to the code by [ORB-12495].
**Code anchors:** `crates/orbit-mcp/src/remote/identity.rs::mcp_server_identity`,
`crates/orbit-mcp/src/remote/proxy.rs::remote_serve_command`,
`crates/orbit-core/src/unit/distributed/contract.rs`

### Context

This design was written while destination-side caller authorization still existed, so its §5 asked
for a `KeyBound` caller identity: a destination callers file, a forced-command acceptance
requirement, and a per-caller row the owner would check before admitting a pull. [ORB-12564]
removed that machinery — an SSH login to a destination is ownership of it, and a destination now
serves the authority its session's argv asks for — which left this folder requiring an
authorization mechanism with nothing behind it. A backlog audit parked the dependent work rather
than let an implementation quietly rebuild the retired path or reinterpret an audit label as proof
of identity.

### Decision

The removal stands, and this feature follows it. SSH login establishes owner access; there is no
destination callers file, forced-command acceptance requirement, key-bound proof, or replacement
identity registry, and none is to be reintroduced under another name. What still decides a
distributed call is the session's `agent`/`operator` capability, the caller-side rule that a client
running inside a managed run never propagates operator authority, and the trusted runtime
invocation context that fences a claim to its machine, bound run, and phase. A forwarded
`--remote-caller-machine-id` is attribution: it names a receipt namespace and appears in
diagnostics, and it grants nothing. Operator access is not narrowed by the retired cross-caller
ACL: an owner operator retains cross-attempt receipt inspection and deliberate recovery.

### Consequences

- Adding a host is an SSH-access decision on the owner, not an Orbit configuration step.
- Claim fencing, receipt namespacing, and revocation carry the whole weight of attempt ownership;
  there is no second identity check behind them to fall back on.
- Validation covers SSH session capability and claim revocation instead of caller-file contents and
  key revocation, which is what [design §8](./2_design.md#8-required-validation-scenarios) now lists.
- Cost: anyone who can log into the owner can ask it for work, and the accident guard is the
  session capability rather than a per-caller allowlist. That is the same boundary every other
  Orbit destination already has, and a second one here would have bought protection Orbit does not
  actually provide.

## An owner completion policy lands accepted handoffs without per-task approval

**Recorded:** 2026-09-27 · [ORB-13637], after the first live follower drain [ORB-13625].
**Code anchors:** `crates/orbit-store/src/claim/handoff/accept.rs::accept_typed_handoff`,
`crates/orbit-core/src/unit/distributed/contract.rs::owner_completion_authority`,
`crates/orbit-config/src/registry/settings/table/workflow_key.rs` (`workflow.distributed_completion`)

### Context

The owner always resolved `completion: review`. After operation grants were removed a `done`
contract had nothing to authorize it and failed closed at handoff. So every follower delivery
waited for a per-task **Approve handoff**, while the owner's own `orbit run auto --complete` drain
landed its tasks unattended. With a follower running several leaves, the operator merged follower
pull requests by hand instead. That skipped the owner's validation gate: one was merged while its
leaf was still running `make ci-fast`. The dashboard's task-level approve was refused outright for
claimed tasks, because a claim only accepts claim-scoped mutations.

### Decision

One owner key, `workflow.distributed_completion = "review" | "done"`, default `review`. With `done`:

- The probe and admission pin a `done` ship contract whose `authorization_reference` names the
  policy (`workspace-config:workflow.distributed_completion`). A follower re-probes when it changes.
- Accepting the handoff records a `HandoffAuthorizationSource::OwnerPolicy` authorization and the
  landing-start request in the same transaction that moves the task to `review`. It then
  dispatches `task_landing_pipeline`, the same consumer an operator approval starts.
- Authority comes only from the owner's own configuration, read by trusted owner code into the
  handoff observation for that decision. The ship contract alone authorizes nothing: a `done`
  contract accepted after the owner withdrew the policy is still accepted, and waits in review for
  an operator.
- Landing rechecks the owner's current configuration before merge intent and completion.
  Withdrawing the key stops every handoff that has not landed. Revocation works as it does for an
  operator approval.

This is not operation mode again. There is no grant table, scope, expiry or preset. It is one owner
setting with the same meaning as `--complete`, recorded per handoff so the audit trail names what
authorized each landing.

The dashboard's task-level approve on a review task with a handed-off claim now sends the
claim-scoped handoff approval instead of the refused status write.

### Consequences

- Follower deliveries land with the owner's checks, pinned candidate and verified merge. No human
  merges on the provider.
- The per-candidate operator approval remains the path whenever the key is `review`, and for any
  handoff accepted without the policy.
- Cost: an owner with `done` merges every validated follower delivery without a human seeing it
  first. The only gate is the owner's required validation commands, and an empty list is no
  gate. A handoff authorized by the
  policy and then fenced by withdrawing it cannot be re-approved by an operator (one
  authorization per handoff); restore the key, or revoke and recover the claim.

## A run is its id plus the machine that executes it

**Recorded:** 2026-09-28 · [ORB-13649], after the owner's drain and a follower leaf both minted
`jrun-20260928-0230-c1` and both commit steps failed.
**Principles:** CP-1 and CP-2 decided it. CP-1 over CP-4: a shared run id resolves to each
machine's own task instead of refusing the claim or matching a machine-marked string, at the
cost of one local run-record read per lookup. Before [ORB-13649] (`39d4898d12e9`)
scoped the owner's projection to the follower's trusted execution machine, an
older owner's projection could answer a follower's run-keyed read using the run
id alone. [ORB-13958] (`3cf41ef36339`) added the integer protocol revision
check: its `protocol_mismatch` compared the probe's integer `protocol_schema`.
[ORB-14264] (`bd9a8fcd5417`) later added type-derived fingerprint negotiation
(`distributed_drain_protocol_fingerprint` and `caller_fingerprint`). Current
pull admission checks the protocol schema and fingerprint before a fresh claim
sends its pull request, refusing an incompatible owner. CP-2: run ids stay unchanged because
worktree paths, branch names, role parsing and stored runs already depend on the format.
**Code anchors:** `crates/orbit-core/src/app/task/query.rs::list_run_tasks`,
`crates/orbit-runtime/src/stored/task_access/observe.rs::run_task_scope` (local read, owner
scoped), `crates/orbit-core/src/adapter/tool_host/worker_tools.rs` (`filtered` owner read),
`crates/orbit-engine/src/context/hosts/runtime_host/lifecycle.rs::RunLifecycle::list_run_tasks`,
and the direct core callers `crates/orbit-core/src/app/run/record/block_on_run_failure.rs` and
`crates/orbit-core/src/app/run/resume/plan.rs` (`task::list_run_tasks`)

### Context

A run id (`jrun-<YYYYmmdd-HHMM>-<role><n>`) is minted from one machine's store, so it is unique
only there. The owner's store holds bindings from its own runs and from every follower's leaves, and
the run-keyed task lookups in the commit, merge, failure-blocking and resume paths matched on
`job_run_id` alone. Two machines starting a run in the same minute bound two tasks to one id, and
`commit_batch_changes` refused both runs (`expected exactly one task ..., got 2`).

### Decision

Scope every run-keyed task lookup to the pair (`job_run_id`, executing machine), option (a) in the
task. Run ids stay as they are.

- A local run is scoped to the machine its own run record names (`executed_on`). A binding with no
  recorded machine is local: only a claim binds a task for another machine, and a claim always
  records it.
- A claimed leaf's lookup goes to the owner, which keeps only bindings made by the leaf's trusted
  execution machine (`WorkerInvocation.execution`). The follower cannot name another machine.
- Automation in the engine reaches this through the `RunLifecycle::list_run_tasks` adapter:
  `git_commit` (all three scopes), `git_merge` and `merge_batch_pr`. Blocking tasks when a run
  fails and resume reclaiming a lineage's tasks call the core helper `task::list_run_tasks`
  directly instead.
- Checks that already hold a task id and compare its `job_run_id` with a run are not lookups. A
  colliding run could only pass them for a task it was handed, and a claimed task accepts only
  claim-scoped mutations. They are unchanged.

A machine marker in the run id (option b) would change a format that worktree paths, branch names,
role parsing and every stored run already depend on, and it would still leave the lookups matching
on a string. Refusing a colliding bind (option c) turns the collision into a failed claim instead of
removing it, and it cannot stop the owner's own drain binding an id a follower already used.

### Consequences

- The collision is harmless rather than rare: an id shared across machines resolves to each
  machine's own task.
- A runtime host that records no execution locations keeps the id-only lookup, which is correct for
  a single store.
- Cost: a local run-keyed lookup reads the run record once more to name `executed_on`; a claimed
  leaf's lookup goes through the owner's filtered projection scoped to its trusted execution
  machine and reads no run record to determine scope. The older owner's run-id-only response
  belongs to behavior before [ORB-13649] scoped projections by machine; current admission
  refuses a protocol mismatch before requesting a new leaf.

## Settlement belongs to the admission record, not to the drain that admitted it

**Recorded:** 2026-09-28 · [ORB-13663], after the Mac follower's drain `jrun-20260928-0242-t1`
was cancelled at 04:14Z and its six live leaves finished with four handoffs recorded but
undelivered, two failures recorded nowhere, and every owner claim left `running`.
**Code anchors:** `crates/orbit-core/src/unit/pull_drain/settle.rs`
(`best_effort_settle_terminal_claimed_leaf`, `settle_pending_pulls`),
`crates/orbit-core/src/unit/pull_drain/drain/settlement.rs::PullDrain::carry_settlement`,
`crates/orbit-core/src/app/run/record/conflict.rs::finalize_job_run_with_reservation_cleanup` (and `crates/orbit-runtime/src/run/task_coupling/reservation_cleanup.rs`),
`crates/orbit-core/src/app/run/record/action/cancel.rs::cancel_job_run_with_reason`

### Context

Only the coordinator that admitted a claim settled it: its `pull_refill` loop saw the leaf
terminate, recorded the settlement and delivered it. `orbit run auto --stop` kept that loop alive,
but a *cancelled* coordinator — the dashboard's cancel and `orbit run cancel`, which is how every
recent Mac drain ended — took the only settlement path with it. The leaf itself could not simply
call the owner either: the agent inside it runs under the macOS sandbox, which denies `~/.ssh`
(the reason claimed leaves hand off through step output, [ORB-13642]).

### Decision

A follower's settlement does not depend on any one process staying alive. The admission record is
the outbox, and any unsandboxed follower process carries it, idempotently:

- **The leaf records its own settlement as it terminalizes.** Run finalization, in whichever
  process terminalizes the leaf, records the failure a terminal leaf implies (success already
  recorded its typed handoff in `claim_handoff`). The leaf's own worker then delivers it. The
  worker is an ordinary Orbit process with the host's federated route; only the agent subprocess
  is sandboxed, and nothing runs in the agent.
- **Any settle-only pass delivers what is recorded.** `orbit run cancel` and `orbit run auto
  --stop`, and the dashboard's cancel and stop, run one over every owner. A settle-only pass never
  requests work or launches a leaf. For an admission no live drain will carry it also ends what
  was never launched — a claim with no leaf, a queued leaf (cancelled first) — as a failure, so
  the owner never holds a claim no follower process is responsible for. An admission a live drain
  for the same owner will carry is left to it.
- **A new drain carries every earlier admission for its owner**, whichever drain made it.
- **Cancellation does not kill live leaves.** They finish and settle themselves; a cancelled
  drain's work is not wasted, and nothing is stranded.

The rule for future follower-side work: anything that must eventually reach the owner is recorded
durably first, and its delivery is an idempotent operation any follower process may repeat. Never
make delivery the private job of a long-lived coordinator, and never put it inside the sandboxed
agent.

The alternatives were narrower. Mapping the dashboard's cancel of a pull drain onto "stop
admissions" would keep today's coordinator alive but leave a killed, crashed or rebooted
coordinator stranding its leaves exactly as before. Cancelling every child and settling it as a
failure would strand nothing but would throw away finished work, and a leaf would still need
somewhere to deliver from. Delivering from a sweep alone would depend on the scheduler clock, which
is off on the Mac by design.

### Consequences

- Leaves deliver seconds after they end, whether or not a drain is watching, and `orbit run auto
  --stop` is the one command that flushes anything left, including settlements an older binary
  stranded.
- Two processes may deliver the same settlement at once — a leaf's worker and a live drain pass.
  The owner's per-claim mutation IDs make the second a replay, and a recorded settlement is
  immutable locally, so whichever process records first is the value both deliver.
- A `Created` admission (bind possibly lost) is bound before it is settled, because the owner
  fences a failure that names a leaf against the claim's binding.
- Cost: a settlement whose delivery fails while no drain is running waits for the next follower
  process to reconcile — a drain, a cancel or a stop. Nothing retries on a timer, and orphan
  reconciliation only records, since it runs while a workspace opens and must not wait on the
  owner.
- Cost: cancelling a pull drain or running `--stop` now makes owner calls, one delivery timeout at
  most per unreachable owner per pass, so the command can take seconds when the owner is down.
- Cost: a cancelled drain's unlaunched claims end as `blocked` with evidence rather than returning
  to the backlog; returning work to the backlog stays an owner-operator recovery.

## No-diff-expected work does not hold context locks

**Recorded:** 2026-10-06 · [ORB-14247]
**Paths:** `crates/orbit-runtime/src/stored/locks/`, `crates/orbit-core/src/unit/admission/backlog_exclusion/`, `crates/orbit-engine/src/executor/automation/vcs/candidate/commit_action.rs`

### Context

Full-crate review chores tagged `no-diff-expected` sit `in-progress` for hours. Every `in-progress` or `review` task was an exclusive context-lock holder, so those chores serialized the backlog, including CI repairs that overlapped the same `dir:` selectors. The tag already means the run's durable result is outside the repository. Holding a lock on files it is not supposed to change spends the lock on a reader.

The open question was what happens when that contract is wrong and the task ends with a diff. Refusing the commit would fail the run closed. Letting the existing commit and `sync_base` path deliver it reuses the conflict handling every other shipment already has.

### Decision

A task tagged `no-diff-expected` neither holds nor waits on task context locks. Its selectors remain visible; explicit reservations, dependencies and its own claim still apply. The claim journal fences its own writes, and a live claim is still not dispatched twice.

Drain admission and the work-start guard both exempt a known `no-diff-expected` claim holder from blocking other tasks. When holder tags are unavailable, both conservatively treat the claim as ordinary; the claim continues to fence its own task.

Its `reserve_locks` grant, once other holders are clear, records a reservation with no files. Release still has an id. The row does not block a later overlapping task. An explicit `files` reservation is unchanged.

An unexpected diff is committed. `git_commit` treats a non-empty stage as a normal shipment commit (`decision: performed`). A clean stage still skips. `sync_base` (`git_rebase`) is the conflict boundary and reports `RecoverableVcsConflict` the same way it does for any other task. The tag does not refuse the diff.

### Consequences

- Overlapping backlog work stays eligible while a `no-diff-expected` task is `in-progress` or `review`, and a drain can admit it.
- Two ordinary overlapping tasks still conflict.
- A tagged task that produces a diff lands through the same rebase conflict path as every other shipment, including a clean merge when the edits do not overlap.
- Cost: a tagged run that edits files can race an implementation task on the same paths. The race is visible at `sync_base`, not prevented by admission. A mistagged implementation task therefore no longer serializes its neighbours.
- Cost: the empty reservation means `orbit task locks` does not show the tagged task's selectors as held. Operators inspecting locks will not see that review as a holder, which is the point of the exemption.

## Admission prefers work only the requesting executor can run

**Recorded:** 2026-10-20 · [ORB-17304] (refines [ORB-14938])
**Code anchors:** `crates/orbit-types/src/task/model/task.rs::automatic_dispatch_cmp_with_affinity`, `crates/orbit-store/src/contract/task/coordination/census.rs::census_dispatch_order`, `crates/orbit-store/src/claim/selection.rs::TaskCoordination::admission_snapshot`, `crates/orbit-core/src/unit/admission/executor_order.rs`

### Context

Admission is first-fit over one canonical order. Executor capability (OS, crews, browser kit)
only filters candidates. [ORB-14938] added one preference: within the same band and priority,
work the executor's OS satisfies and the owner's does not. That rule compares against the owner
alone, reads `os:` tags but not crew-derived `host_os`, knows nothing of crews, and yields to any
higher-priority fungible task. On 2026-10-20 the Mac was the only host running the `opus` crew.
dk-server-1 and the owner could not run it. The Mac kept taking fungible work that the Linux
hosts would have taken on their next pass, while opus-assigned and `os:macos` work waited.
Throughput was lost on the scarce host, not the plentiful ones.

### Decision

The owner orders each admission against the workspace's *live executor census*. That is a
persisted row per executor machine, holding its declared capability, drain run and `seen_at`.
Each follower's row is upserted in the same commit as each of its admission receipts. The owner
writes its own row on each pass of its local drain, with the crews of that drain's window. A
row is live within ten minutes of `seen_at`, or while its machine holds a claimed or running
claim. Reading the census never scans receipts.

A candidate that only the requester can run sorts first within its band, ahead of higher
priorities. Among the rest, fewer eligible executors sorts first within a priority. Band stays
the outer key. Owner-local admission uses the same comparator, with the owner as the requester.
`workflow.admission_affinity` (`band` | `priority` | `off`) bounded how far exclusivity reaches;
[ORB-22808] removed the key and fixed the reach at `band`.
The contract is the [executor census](./specs/task-pull.md#executor-census-and-affinity).

The owner still holds ordering authority. Followers declare capability, as before, and the owner
derives the order from those declarations. Placement stays pull-based: the owner never pushes
work at a host ([Followers pull; the owner never places](#followers-pull-the-owner-never-places)).

### Consequences

- A scarce host spends its slots on work no other live host can take. Fungible work stays for
  the hosts that can run it.
- A census of one executor reproduces the canonical order, so single-host workspaces see no change.
- Order now depends on which executors are live. The same backlog can admit in a different order
  as drains start and stop. Receipts record the affinity class and the census they were ordered
  against, and a same-request replay still returns its stored receipt.
- An unreadable census, or a missing table, reads as empty: the canonical order, never a failed
  admission.
- Cost: priority inversion inside a band. A medium task exclusive to the requester beats a high
  fungible task, even when every other executor that could run the high task is saturated. The
  census tracks liveness, not free capacity. `priority` mode is the escape hatch.
- Cost: an executor stays counted for up to ten minutes after its drain stops, or longer while a
  claim it holds is live. During that time, work it shares is not exclusive to anyone else.
- Cost: every admission reads the census and evaluates each candidate's capability predicates
  against every live executor. That cost grows with backlog size × live executors, which is small
  today.

## Held delivery leaves are handed back to the auto-fix drain pass

**Recorded:** 2026-11-09 · [ORB-23809]
**Code anchors:** `crates/orbit-core/src/app/run/resume/pr_repair/held.rs::handed_back_hold`, `crates/orbit-core/src/app/run/resume/pr_repair/adoption/verdict.rs::repair_verdict`, `crates/orbit-core/src/app/run/resume/plan.rs`

### Context

An `--auto-fix` drain pass handed back only delivery leaves that ended `failed`, `timeout` or
`interrupted`. A leaf that ended `held` with its pull request open left its task in `review`
for good: orphan adoption continues only a base-chase hold and the clock only a forge-push hold.
On 2026-11-09 three tasks sat in review for hours, held as
`delivery_check_evidence_inconclusive`, `delivery_completion_budget_expired` and
`delivery_evidence_stale`, whose documented next step was "the next auto-fix pass" or a fresh
forge read. [ORB-23737] turns more in-review landing stops into
`delivery_check_evidence_inconclusive` holds, which widened the gap.

### Decision

The out-of-run pass, and the dashboard's Fix PR, hand a held leaf back to its completion step
through the same resume, rules and authority as a stopped one when its hold is one a fresh
forge read can clear. Per code:

| Code | Handed back | Why |
|---|---|---|
| `delivery_check_evidence_inconclusive` | yes | Its next step is the next auto-fix pass rereading the status. |
| `delivery_completion_budget_expired` | yes | The forge is authoritative; completion reruns with a fresh budget. |
| `delivery_evidence_stale` | yes | Completion re-reads its pins; one that still disagrees holds again. |
| `delivery_requirements_unsatisfied` | yes | A gate that clears is visible to the next read. |
| `delivery_base_checks_pending` | yes | The base's own result arrives with time. |
| `delivery_forge_observation_unavailable` | yes | Its documented next step is a resume that reads the forge again. |
| `delivery_check_runs_absent` | yes, once the unchanged head reports a required check run | Until then the pass lists it under the code and spends no hand-back or repair ledger. A queued workflow run is not this hold. |
| `delivery_head_changed` | no | Another head than the one the run published; a new attempt adopts it. |
| `delivery_repair_dispatched` | no | Needs a new head and a new delivery attempt. |
| `delivery_pr_draft` | no | A person keeps the PR in draft; marking it ready is their decision. |
| `delivery_pr_closed` | no | Nothing open to complete. |
| `delivery_task_not_promotable` | no | The task's status is an operator decision. |
| `delivery_landing_conflict` | no | Owner landing needs fresh validation and a new handoff. |
| `delivery_completion_conflict` | no | The branch conflicts and no authorized repair is admitted; the per-PR ledger repairs a conflict, not a hand-back. |
| `base_chase_exhausted` | no | Orphan adoption already continues it. |
| `delivery_origin_unavailable` | no | Backlog admission, no pull request. |
| `delivery_dependency_not_delivered` | no | Backlog admission, no pull request. |
| `delivery_check_repair_activity_absent` | no | Needs recovery configured and a new head. |
| `delivery_landing_repair_requeue` | no | The claim already ended and the task returned to the backlog (or is blocked). Resuming the held run would land a revoked handoff. |
| `delivery_visual_*` | no | Retired; nothing raises them. |

A conflict or failed required check on the held PR is repaired through the per-PR ledger as
for a stopped leaf. Without one, the hand-back repairs nothing, so it spends none of the
ledger's budget and records `hold_code` (with a null `blocker`) in `pr_auto_fix_out_of_run`.
Its own bound: a drain hands a held leaf back no earlier than 5 minutes after it held, doubled
for each earlier hand-back of that PR for that code, and at most 3 times per PR, head and code.
A waiting or spent lineage is listed under `auto_fix.skipped` with the hold code as `reason`.
A `completion.hold` on the task skips it as `completion_held`. Fix PR skips the backoff, not
the ceiling.

### Consequences

- Held tasks whose hold a forge read clears no longer wait for an operator, and the drain
  summary, run history and reliability counts still count the source leaf as `held`.
- No new authority: the resumed leaf keeps its own `completion`, and auto-fix repairs stay
  under the ledger.
- Cost: a lineage that keeps holding on the same head runs completion up to three more times
  before a person is asked. Each costs a resume and forge reads, never an agent unless a
  blocker appears.
- Cost: the backoff counts earlier hand-backs of the PR for the code on any head, so after a
  new head the wait starts longer than for a first hold.
- Cost: a pass reads the forge for each held candidate past its backoff, including a spent one,
  because the ceiling is per head and only the forge names the head.

## Approve one held pull request version

### Context

On 2026-12-30 the operator was asked, “Should ‘Approve and merge’ on a held pull request let Orbit merge that exact version?” The operator answered, “Yes, build it”.

### Decision

On an accepted follower handoff, a dashboard operator can answer the displayed completion hold. Keep the workspace authorization unchanged. Record the operator, handoff, pull request, candidate, base, stopped attempt and hold together with the reservation for its successor. Replaying the request cannot reserve another attempt. Withdrawing the workspace authorization also invalidates this approval.

An owner publication has no handoff or landing attempt; the same operator decision applies. Keep the original hold and existing completion authority. Record the operator's approval in the task journal with request ID, timestamp, workspace, owner machine, run, task, repository URL, pull request number, branch, head, target branch, publication base commit and exact hold (see [An approved held pull request survives a moved base branch](#an-approved-held-pull-request-survives-a-moved-base-branch) for how base commits are checked). Only the owner sweep consumes the approval; withdrawal and write-ahead merge intent serialize under the task lock, pending approvals survive restart, proven unsent refusals (`TaskHeld`, `LocalMergeQuotaRefused`, pre-send `NotSent`, and HTTP 405 `BaseModified`) settle the intent and keep the approval usable, GitHub refusals end final with guidance to merge on GitHub, and an unconfirmed send waits for merge readback.

### Consequences

An older owner that cannot read the additional record still enforces the hold. The landing checks the approved head and base, open decisions, required checks, review and other rules. It never updates the approved branch. After a verified merge, normal task settlement applies. A pull request already merged elsewhere follows external settlement.

## An approved held pull request survives a moved base branch

**Recorded:** 2026-12-31 · [ORB-44557]
**Code anchors:** `crates/orbit-engine/src/executor/automation/vcs/delivery/landing/pull_request/merge.rs`, `crates/orbit-engine/src/executor/automation/vcs/delivery/gate/base_guard.rs`

### Context

On 2026-12-31 the operator was asked, “May your approval of a pull request stay valid when the main branch has moved on?” and answered, “Yes, keep it valid”. They were told that Orbit still merges only the exact version they saw, and only with green required checks, no conflict and no other rule in the way, and that the pull request may not fit something merged meanwhile, as with Orbit’s normal merges. Previously, `handoff_land` compared the live base tip against the candidate’s recorded base commit before merging, which refused almost every approval on an active base branch.

### Decision

An **Approve and merge** decision on a held pull request — for both a follower handoff and an owner’s own delivery — stays valid when the base branch moves forward. The approval pins the pull request, its repository, the head commit, the source branch, the base branch name and the exact hold. The base commit the candidate was built on is still recorded for audit and diffing, and is no longer compared against the live base tip at the press or before the send.

`completion.hold` rules continue to check the change of the approved head since the commit it was built on. Required checks, review, open decisions, task holds, every other matching rule, merge conflicts and the final base read immediately before the merge request all remain in force. Orbit never updates the approved branch.

### Consequences

- Approvals no longer expire every time another change lands on the base branch while checks run or before the sweep merges.
- Orbit still merges only the exact reviewed head commit into the pinned base branch name, with every remaining gate enforced.
- Cost: an approved pull request can merge onto a newer base commit than the one the operator saw at approval time, so it may not fit an unrelated change merged meanwhile, as with Orbit’s normal merges.

## Task References

- [ORB-12488] — authored this design folder for the pull-based multi-host drain.
- [ORB-13625] — opened follower pull: owner mutation tools, routed peer, `orbit run auto --pull`.
- [ORB-13637] — added the owner completion policy ([An owner completion policy lands accepted handoffs without per-task approval](#an-owner-completion-policy-lands-accepted-handoffs-without-per-task-approval)).
- [ORB-13649] — scoped run-keyed task lookups to the executing machine ([A run is its id plus the machine that executes it](#a-run-is-its-id-plus-the-machine-that-executes-it)).
- [ORB-13663] — moved settlement from the admitting drain to the admission record ([Settlement belongs to the admission record, not to the drain that admitted it](#settlement-belongs-to-the-admission-record-not-to-the-drain-that-admitted-it)).
- [ORB-13958] — added the integer protocol revision check (`protocol_mismatch` on the probe's `protocol_schema`).
- [ORB-14264] — added type-derived owner/follower protocol fingerprint negotiation (`distributed_drain_protocol_fingerprint` and `caller_fingerprint`).
- [ORB-13992] — narrowed [V1 review policy is none](#v1-review-policy-is-none) to the `review.before_pr` switch.
- [ORB-13895] — prepared [V1 review policy is none](#v1-review-policy-is-none) for before-PR review on claims and handoffs.
- [ORB-13908] — superseded it ([A claimed leaf runs the before-PR review its claim captured](#a-claimed-leaf-runs-the-before-pr-review-its-claim-captured)).
- [ORB-14938] — added owner-relative OS affinity to pull admission, refined by [Admission prefers work only the requesting executor can run](#admission-prefers-work-only-the-requesting-executor-can-run).
- [ORB-17304] — ordered admission against the live executor census ([Admission prefers work only the requesting executor can run](#admission-prefers-work-only-the-requesting-executor-can-run)).
- [ORB-14247] — stopped `no-diff-expected` tasks holding context locks, and kept an unexpected diff on the ordinary commit and `sync_base` path ([No-diff-expected work does not hold context locks](#no-diff-expected-work-does-not-hold-context-locks)).
- [ORB-12490] — preserved missing-file declarations through task storage, projections and locks.
- [ORB-12495] — added claim lifecycle APIs, the read-only probe and receipt lookup.
- [ORB-12564] — removed destination caller authorization and made SSH sessions honor argv authority.
- [ORB-13642] — made sandboxed claimed implementations hand off through structured output.
- [ORB-13897] — added typed final-recovery decisions and the deterministic applier.
- [ORB-13989] — made the before-PR reviewer repair findings in a second commit.
- [ORB-21229] — rewrote the resident orchestrator as coordination only, under the epic-is-a-tag decision.
- [ORB-23809] — handed held delivery leaves back to the auto-fix drain pass ([Held delivery leaves are handed back to the auto-fix drain pass](#held-delivery-leaves-are-handed-back-to-the-auto-fix-drain-pass)).
- [ORB-22808] — retired the configurable admission-affinity reach cited by the census decision.
- [ORB-23737] — held in-review landing stops instead of marking the run failed.
- [ORB-44474] — extended **Approve and merge** to an owner's own held single-task pull request ([Approve one held pull request version](#approve-one-held-pull-request-version)).
- [ORB-44557] — kept an approved held pull request valid when the base branch moves on ([An approved held pull request survives a moved base branch](#an-approved-held-pull-request-survives-a-moved-base-branch)).

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
title: Resident Orchestrator — Decisions
owner: claude
created_date: 2026-07-17
updated_date: 2026-12-10
last_validated: 2026-11-27
status: Draft
feature: resident-orchestrator
doc_role: decisions
type: design
summary: "Why the rewrite owns coordination only, rides the clock, keeps loops out of chats and consoles, gates widening on the human, trusts only Orbit state, keeps evolution apart from friction, lets `dispatch` re-pilot and requeue, lets live cycles read drain status, lets cycles update friction without a right or re-homing, lets `refresh` merge base into a delivery PR without re-review, bounds review-only recovery under `recover`, lets `recover` free an abandoned drain claim, lets `accept_shortfall` complete a landed task held on partial criteria, and lets `archive_superseded` archive work the base branch already resolved"
tags: [resident-orchestrator]
paths: ["crates/orbit-core/src/app/resident/**", "crates/orbit-core/assets/jobs/**"]
related_features: [distributed-drain, routines, activity-job, human-decision-channel, fleet-notices]
related_artifacts: [ORB-21229, ORB-12488, ORB-10815, ORB-10776, ORB-26832, ORB-26833, ORB-26834, ORB-30761, ORB-34717, ORB-34718]
---

# Resident Orchestrator — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions
remain in place so their original reasoning stays legible. See
[CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.
Entries were admitted through Door 2 as standing rules for resident and manager work, many of them
before the code existed. Slices 1–9 have since landed ([1_overview.md §3](./1_overview.md#3-at-a-glance));
[2_design.md §5.1](./2_design.md#51-slice-3-as-implemented) and the specs record the shipped
behavior. Entries keep their original reasoning. Where an entry states a figure such as a default
cadence floor, a lease length or a same-workspace limit, it is the reasoning at the time: read the
design and specs for the current value. Slice 10, the pilot, has not run.

## Coordination only: the resident owns no execution

**Recorded:** 2026-11 · [ORB-21229] (supersedes nothing live; the earlier folder was removed by [ORB-12488])

### Context

Orbit had a resident-orchestrator design before. It was first written in PR #630 (`442c00361`,
"design resident orchestrator epic pickup") and revised in PR #934 (`6c31b58c0`). [ORB-10815]
(`3a09021e8`) then rewrote it as v2. V1 was two jobs: a workspace sequencer that took one action per
auto tick and could `decision: hold` the whole workspace behind an epic, and an epic orchestrator
that could dispatch children but not edit the tree. [ORB-10776] had already pushed the fire clock
out of Orbit and added an internal session log as the orchestrator's memory. V2 gave every epic one
stable worktree and branch. Children landed into it sequentially in local mode, an epic finisher
agent worked inside that worktree, and an `epic`-tagged root held one reservation over the union of
its descendants' `context_files`.

[ORB-12488] removed it with the epic pipeline ("Epic is a tag, not a pipeline",
[distributed-drain decisions](../distributed-drain/4_decisions.md#epic-is-a-tag-not-a-pipeline)).
The design owned execution, and every execution feature cost something everywhere else. It pinned
a drain slot for the epic's life. The union reservation shadowed unrelated leaves. Two activities
needed admission exclusions for it. It ran only on the owner. It needed its own GC rule, an internal
session-log store, and drain-scan exclusions. The benefit, one review artifact per epic, was never
worth that against a single leaf a strong crew can take whole. A second host made the cost visible.

What the old design did not solve is what this one is for: who drives a mandate when no human chat
is open. The old resident was a supervisor for an epic's execution, fired by an external cron. It
was not a front door, had no authority model, and no human channel beyond comments.

### Decision

A resident owns **coordination only**, and any future resident change must keep it that way:

- no worktree, branch or tree edit of its own; it changes code only by filing or dispatching leaf
  tasks;
- no pinned drain slot; a cycle is an ordinary short job run, and leaf work takes slots through the
  normal drain;
- no admission path, reservation or footprint of its own; the leaf tasks it dispatches are admitted
  by their own `context_files` like any other;
- no store beyond the records listed in [2_design.md](./2_design.md): checkpoints are task comments,
  authority is a task record, escalations are decision requests, costs feed evolution records.

When a resident change seems to need one of these, the need goes to the leaf pipeline or the drain
as a generic feature, not into the resident.

### Consequences

- The [ORB-12488] decision stands unchanged: epics stay tags, and there is one leaf pipeline.
- A resident crash loses at most one cycle of coordination. It never strands a worktree or holds a
  slot.
- A resident cannot finish a large change by editing the tree itself, as the v2 finisher could. A
  combined result is reviewed as a leaf task, filed by the resident when needed.
- Cost: work that genuinely needs one integrated review across several leaves takes one more leaf
  task (an integration or review leaf) and its slot time, rather than happening in an epic worktree.

## Residents ride the clock: no resident daemon

**Recorded:** 2026-11 · [ORB-21229]

### Context

A resident has to react to events (a run finishing, a decision answered) and also wait for hours.
A long-lived process per resident, or one daemon hosting all of them, would react instantly and
could keep a provider conversation warm. Orbit already decided against resident processes: the OS
owns the clock, and the sweep is stateless-in, durable-out
([routines decision](../routines/4_decisions.md#the-os-owns-the-clock-stateless-orbit-sweep-under-launchdsystemd-no-resident-daemon)).
A daemon also needs supervision, restart policy and an upgrade story (polaris RB-15 replaces the
binary on every host), and it would hold state that a crash loses.

### Decision

A resident is an Orbit activity fired by the existing clock through a typed state trigger. Nothing
runs between cycles. Reaction latency is bounded by the clock cadence and the mandate's cadence
floor, not by a listener. Any later design that wants a resident to react faster lowers the
cadence or adds a trigger source to the clock; it does not add a resident process.

### Consequences

- A binary upgrade needs no resident restart: the next cycle runs the new binary.
- Crash recovery is the general recovery of a job run plus the checkpoint contract.
- Cost: reaction latency is at least one clock tick (60 s by default) and at most the cadence floor
  after a change, and a provider conversation is not kept warm between cycles. The 10 min floor
  was the original default; the floor now defaults to the mandate's heartbeat and is lower only
  when the operator sets it ([2_design.md §4.3](./2_design.md#43-cadence-floor), [ORB-25105]).

## Orchestration loops do not live in chat sessions

**Recorded:** 2026-11 · [ORB-21229]

### Context

Today's loops live in interactive chats, as self-scheduled wakeups, 30-minute monitors and ssh
polls. They work while the chat is open and stop at a closed laptop, a crash or a compaction. Making
them more robust in place (longer monitors, a persistent session host) was one alternative.

### Decision

No orchestration loop runs in a chat. A chat session, including the manager's, holds no loop and no
state that Orbit does not hold. It can be closed at any moment without losing work. A chat is for
the human conversation, an override (`takeover`) or a probe, and anything that must keep happening
after it closes becomes Orbit state and a resident cycle.

### Consequences

- The manager can run on any provider, and two manager sessions can coexist.
- Takeover is a state change on the mandate, not a hand-off of a chat transcript.
- Cost: the manager has to re-read Orbit to answer "what is going on", which takes a few tool calls
  where a long-running chat would remember. The digest and `orbit resident show` exist to keep that
  cheap.

## No tmux or PTY console for residents

**Recorded:** 2026-11 · [ORB-21229]

### Context

One way to keep orchestrator sessions alive without the human's chat is to host them in tmux or a
PTY on the server, through the [web terminal](../_archived/web-terminal/1_scope.md) or ssh, so the human can
attach and the session keeps running. That keeps the familiar chat shape and needs no new records.

### Decision

Residents are not hosted consoles. A console session is a daemon with a terminal: it holds state in
the provider's context, dies with its process, compacts, and can be driven by typing into it. That
bypasses the authority grant and the audit trail. The web terminal stays a human tool; it is not a
resident runtime, and no resident feature may depend on attaching to one.

### Consequences

- What a resident did is always in Orbit records, never only in a scrollback.
- Cost: the human cannot watch a resident think in real time. They see checkpoints after each cycle,
  and live run logs only while a cycle runs.

## Narrowing is free, widening needs the human

**Recorded:** 2026-11 · [ORB-21229]

### Context

Several actors touch a resident's authority: the human, the manager, the resident itself, fleet
notices and workspace config. A model where every change needs the human makes pausing a misbehaving
resident slow. A model where the manager can grant on the human's behalf makes the manager's
honesty and reading comprehension the security boundary.

### Decision

Any change that reduces what a resident may do (removing a right, dropping a workspace, shortening a
deadline, pausing, stopping, a maintenance notice going observe-only) may be made by any actor that
can write the mandate and is recorded. It takes effect for cycle execution at the next cycle
boundary. Pause and stop prevent a new cycle from starting. A live cycle keeps its frozen grant,
completes, checkpoints (or receives a synthesized checkpoint from `resident_finalize`), and exits at
the next cycle boundary, within at most one agent budget. A stop then hands the assignment to
`review`. Any change that increases authority takes effect only when the human records it: directly
with operator authority, or by answering a `resident_authority` decision request that quotes the
relay verbatim. No relay, notice, direction, config default or resident decision widens authority.
This rule applies to every future authority dimension added to residents.

### Consequences

- A bad relay or a prompt-injected notice can at worst pause a resident, never unlock a merge.
- Current applicability: "any actor that can write the mandate" is the original wording. As
  shipped, a model cycle is refused `orbit.resident.grant`, relay and control
  ([ORB-21244], [2_design.md §3](./2_design.md#3-authority)), so the human and the manager narrow
  through those tools; a maintenance notice or a passed deadline still narrows a cycle by itself.
  Widening is unchanged.
- The manager is a relay, not a delegate: its words never carry authority.
- Cost: every widening costs the human one decision, even when the human just said it in the
  manager chat. A mandate that needs a new right mid-flight waits for that answer.

## A cycle is correct from Orbit state alone

**Recorded:** 2026-11 · [ORB-21229]

### Context

A cycle's agent could hand its successor a summary in its final message, or the successor could
resume the same provider conversation and remember. Both are cheap and often better context. Both
are lost on a crash, an expired conversation or a provider switch, and the root guide forbids
activities that rely on agent output
([activity-job](../activity-job/2_design.md)).

### Decision

Every resident cycle must be able to act correctly with no previous final message and no provider
conversation, using only the mandate, the authority, checkpoints, task and run state, decision
records, notices and the audit log. The cycle job declares no response envelope. A resumed
conversation is an optional adapter that may add context but never supplies a fact the brief lacks.
A finalizer synthesizes a checkpoint when the agent wrote none.

### Consequences

- Any registered crew can pick up any mandate at any cycle.
- What a resident must remember goes into the checkpoint's `notes`, where the human can read it too.
- Cost: every cycle pays to rebuild its brief, a few thousand tokens of checkpoints and state,
  whether or not a warm conversation could have skipped it.

## Evolution records are separate from friction

**Recorded:** 2026-11 · [ORB-21229]

### Context

Recurring workarounds could be recorded as friction, which already has dedupe, triage and a
`resolves` link. But friction is a repair queue: one record per thing that broke, closed by a fix. A
missing capability that costs ten minutes in every cycle never "breaks". Logged as friction, it is
either triaged as working-as-designed or drowned among real breakages. Its cost summed across
residents, which is the point, has nowhere to live.

### Decision

Capability gaps are evolution records, keyed by signature, corroborated by cost events, ranked by a
scheduled pass, and turned into `proposed` design tasks only above measured thresholds. Friction
stays the record for defects and contradicted assumptions. When a future signal could go to either,
the test is: would a fix make the system *behave as designed* (friction) or *be designed
differently* (evolution)?

### Consequences

- The human sees "what keeps costing us" ranked by measured cost, separate from "what broke".
- Proposals reach the human only as `proposed` tasks; what to build stays the human's decision.
- Cost: one more record kind, with its own tools and states, and agents must choose between two
  records for borderline events. Some events will be logged in both.

## Residents re-pilot and requeue under `dispatch`

**Recorded:** 2026-11-20 · [ORB-25959] · decided by the formation chief under the owner's delegation
of 2026-11-20 (the chief's ruling on on-call [ORB-25951]); not the owner's own approval

**Code anchors:** `crates/orbit-runtime/src/authorization.rs` `RESIDENT_CYCLE_RIGHT_GATED_OPERATIONS`;
`crates/orbit-tools/src/builtin/orbit/task/operation.rs` `TaskVerb::preempt`;
`crates/orbit-core/src/app/task/operation.rs` `dispatch`

### Context

The rights table gave `dispatch` `orbit.task.recover` actions `repilot` and `requeue`, but the
operator row ran before the cycle guard, so a cycle holding the right was refused
`capability_denied`; only `orbit.workflow` action `ship` was exempt. Every re-pilot or requeue a
resident had prepared became a blocking escalation to the human, pilot-warned tasks waited
overnight for a human orchestrator, and residents recorded the gap as a cost in nearly every
checkpoint. The alternative was to keep both operator-only and leave them to escalations.

### Decision

A resident cycle's run passes the operator row and the managed-run refusal for exactly two recover
actions, `repilot` and `requeue`, under the same guard as `ship`: the run is a cycle only by its
trusted managed-run binding, never by input, and the cycle guard requires its live cycle, the
`dispatch` right and a covered workspace, and keys the write on the action ledger. The handlers'
own operator checks are skipped only for a call that guard ledgered. Every other recover action,
`orbit.run` actions `auto` and `resume`, and `orbit.pipeline.invoke` stay operator-only. A future
operator-row tool reaches residents the same way: name it in the exemption list and let the cycle
guard decide, never by widening the row itself.

### Consequences

- A resident re-pilots a stale or warned task and requeues a held delivery itself, keyed and
  auditable, instead of escalating.
- Callers outside a resident cycle keep the operator requirement.
- Cost: a resident with `dispatch` can override a recorded escalation (requeue) and spend pilot runs
  (re-pilot) without a human in the loop; the grant is the only gate, so `dispatch` is a wider right
  than it was, and the change takes the security review the chief's ruling asked for.

## Residents cannot discard a candidate on requeue

**Recorded:** 2026-11-21 · [ORB-26184] · Approved by the owner in the chief's chat
(2026-11-21), who was asked “Approve all three as the captain recommends?” and approved
all three.

### Context

The [dispatch requeue decision](#residents-re-pilot-and-requeue-under-dispatch)
lets a live resident cycle requeue a blocked task so its next run can resume a
held delivery. The same action also accepted `discard_candidate: true`, which
skips publication authentication and discards the candidate and its undelivered
Orbit pull requests. The approval to let residents requeue did not include that
discard behavior.

### Decision

A live resident cycle may requeue only when `discard_candidate` is omitted or
false. A requeue with `discard_candidate: true` is refused with
`capability_denied` and names the parameter. Non-resident operator callers keep
the ability to discard a candidate through requeue.

### Consequences

- A resident requeue preserves the held candidate and its pull requests for the
  next run to resume.
- When a resident determines that a held candidate should be discarded, it
  leaves that decision to an operator.
- Cost: discarding a held candidate needs an operator action rather than being
  completed by the resident cycle.

## Live resident cycles read drain status without operator capability

**Recorded:** 2026-11-22 · [ORB-26832] · Approved by the owner in the chief's chat
(2026-11-22, [ORB-26762] follow-up)

**Code anchors:** `crates/orbit-runtime/src/tool_exec.rs` `RuntimeKernel::authorize_registered_tool`;
`crates/orbit-tools/src/builtin/orbit/workflow.rs` `WorkflowVerb::preempt`;
`crates/orbit-core/src/app/resident/guard/scope.rs` `resident_cycle_drain_status_allowed`;
`crates/orbit-core/src/adapter/tool_host/resident_guard.rs` `resident_guard_class`

### Context

`orbit.workflow.auto` multiplexes drain readiness observation (`action: "status"`,
mode `"status"` on the `orbit.workflow` family) and drain controls (`start`,
`stop`, `resize`) behind one operator-only row in `GOVERNED_OPERATIONS`.
Because the capability chokepoint runs before any per-action dispatch, every
resident cycle — even one holding `dispatch` — was refused `capability_denied`
when checking whether a drain was running, idle or throttled, forcing cycles to
infer drain state from task and run records.

The alternative was splitting `orbit.workflow.auto` into separate tools or
granting `McpCapability::Agent` on the governed row, which would either break
the shipped tool schema/goldens or expose drain controls and cross-workspace
drain readiness to every agent session.

### Decision

Keep `orbit.workflow.auto` as one operator-governed operation in the catalog so
application consent and non-resident callers stay unchanged, and admit only its
`status` action at the chokepoint and `WorkflowVerb::Auto` preempt guard when
the caller holds a live `resident_cycle_pipeline` cycle (`live_cycle` not
expired, home partition settled). Because observation is a read, no granted
right is required (`orbit.workflow.auto` `status` maps to `Read` in
`resident_guard_class`), and `controls_authorized` in the reply reflects the
caller's operator capability (`false` for a cycle). Any workspace outside the
mandate's covered scope is refused as `resident_scope_refused`. Drain controls
(`start`, `stop`, `resize`) and callers outside a live resident cycle keep the
operator requirement (`capability_denied`).

### Consequences

- Residents check live drain capacity, active runs and admission holds directly
  without operator capability or any granted right.
- Ordinary agent sessions, non-resident managed runs and stale or unstarted
  cycle runs remain refused `capability_denied`, and application consent stays
  blocked by the catalog's operator floor.
- Cost: future read-only sub-actions added to an operator-governed multiplexed
  tool must follow the same explicit action-and-run-binding check rather than
  widening the catalog row, or split into a separate read operation.

## Resident cycles update friction records without a right, without re-homing

**Recorded:** 2026-11-22 · [ORB-26833] · Requested by the owner in the chief's chat
(2026-11-22, [ORB-26762] follow-up); re-homing refusal decided by the formation
chief (2026-11-22)

**Code anchors:** `crates/orbit-core/assets/activities/resident_cycle.yaml` `tool_disallow_list`;
`crates/orbit-core/src/adapter/tool_host/resident_guard.rs` `resident_guard_class`;
`crates/orbit-core/src/app/resident/guard/grant.rs` `check_resident_cycle_grant_for`

### Context

`resident_cycle.yaml` disallowed `orbit.friction:update`, and `resident_guard_class`
refused `FrictionVerb::Update` as `Refused`. Overnight resident cycles such as
[ORB-26762] could file new friction records (`orbit.friction` action `add`) with no
granted right, but could not append landing evidence to or close an open friction
whose fix they had seen land, leaving those updates on the assignment for the
scheduled curation pass.

The alternative for gating was placing `orbit.friction` action `update` under
`promote`, alongside moving a `proposed` task to `backlog`. However, updating or
closing a friction record changes no task lifecycle, dispatches no work, and merges
no code; it is the same Orbit record-keeping class as `orbit.friction` action
`add` and `orbit.task.update` comments, and every write is numbered and deduped
on the mandate's action ledger. Moving a friction between workspaces (`rehome_to`)
belongs to the operator and the scheduled curation pass and must never happen
from a resident cycle regardless of its granted rights.

### Decision

Remove `orbit.friction:update` from `resident_cycle.yaml`'s `tool_disallow_list`
and admit `orbit.friction` action `update` in `resident_guard_class` as `Open`
(requiring no granted right, so observe-only cycles may call it too), except
that any call carrying `rehome_to` (or `move`) is refused as
`resident_tool_refused` whatever rights the cycle holds. The cycle's scope check
enforces that the friction's workspace is covered by the mandate's authority
(`resident_scope_refused` otherwise); when routed through another covered
workspace's runtime on the same host, the guard verifies the live cycle on the
mandate's home runtime and records the `resident:<mandate>:<cycle>:<n>` action
ledger row there.

### Consequences

- A live resident cycle — including an observe-only cycle — records landing
  evidence on and closes friction records in its covered workspaces under its
  action ledger.
- Cross-workspace friction moves (`rehome_to`) remain restricted to operators and
  the curation pass (`resident_tool_refused`), and updates targeting uncovered
  workspaces remain refused (`resident_scope_refused`).
- Cost: an observe-only resident cycle can mutate or close friction records in
  its covered workspaces without a right grant, relying on the action ledger for
  auditability and recovery dedupe rather than a human right gate.

## Refresh merges base into the PR head without re-review

**Recorded:** 2026-11-22 · [ORB-26834] · Requested by the owner in the chief's chat
(2026-11-22, [ORB-26762] follow-up); merge-commit and review-carry-over rules
decided by the formation chief on the owner's request (2026-11-22)

**Code anchors:** `crates/orbit-types/src/workflow/resident/mandate.rs` `ResidentRight::Refresh`;
`crates/orbit-runtime/src/authorization.rs` `RESIDENT_CYCLE_RIGHT_GATED_OPERATIONS`;
`crates/orbit-core/src/adapter/tool_host/resident_guard.rs` `resident_guard_class`;
`crates/orbit-core/src/application/task/external_merge/refresh.rs` `OrbitRuntime::refresh_task_pull_request`;
`crates/orbit-engine/src/executor/automation/vcs/checks/base_update.rs` `verify_refreshed_head_from_base`;
`crates/orbit-core/src/app/review/task_port.rs` `TaskPort::handoff_landing_review_ready`;
`crates/orbit-core/src/application/task/external_merge/land.rs` `OrbitRuntime::merge_delivery_pull_request`

### Context

During the overnight mandate [ORB-26762], three mergeable delivery pull requests
stayed held after flaky tests on the base branch were fixed on `agent-main`. The
resident held `dispatch`, `promote` and `merge`, none of which could advance a
published delivery branch to pick up the base-branch fix and re-run required
checks, so each waited for manual owner recovery.

Two questions needed a standing rule: how Orbit updates the branch (merge commit
versus rebase/force-push), and whether the review recorded for the head before
the refresh still counts at landing. Rebasing rewrites published commits,
invalidating provenance and squash markers and requiring a force-push. Requiring
a new review after every base refresh would burn reviewer budget even though the
base commits were already reviewed when they landed.

### Decision

Add a fifth right, `refresh`, granted and narrowed like the others, mapping to
`orbit.workflow` action `refresh` (`orbit.workflow.refresh`), executed through
the run's broker with the host's credentials like `land`:

- A refresh brings one held (`blocked`) or `review` task's open Orbit delivery
  pull request up to the tip of its base branch as **one conflict-free merge
  commit**. It never rebases, rewrites or force-pushes, makes no code edits, and
  lands nothing (`merge` still owns landing).
- Any conflict is refused as `task_refresh_refused` naming the conflicting paths
  and leaving the head unchanged; pull requests owned by a live run or active
  claim, or not published by an Orbit delivery, are refused; unrelated histories
  or forge rules that would require rewriting a published commit are refused. A
  head that already includes the base tip is a no-op (`already_up_to_date`).
  Each call is keyed on the resident's action ledger.
- A refreshed head needs no new review: the landing path accepts a head when a
  valid review certificate covered an ancestor head and every commit after that
  reviewed head along the first-parent chain is a conflict-free two-parent merge
  commit of a commit contained in the base branch, with its tree equal to the
  clean `git merge-tree` of its parents (zero conflict resolution or extra
  edits). `land` still requires the required checks to pass on the refreshed
  head. Any other commit after the reviewed head invalidates the review, as
  before.

### Consequences

- Residents holding `refresh` clear base-branch CI flakes on held or review
  delivery pull requests without writing files, dispatching a new implementer,
  or re-running review.
- Published commit SHAs, provenance and squash markers remain intact, and any
  conflict or non-base edit still fails closed.
- Cost: a refreshed pull request carries merge commit(s) of the base branch in
  its branch history until squash-landed, and landing must verify the
  first-parent merge chain in the owner's Git object store whenever the PR head
  moved past the reviewed commit.

## Held proposals require a separate resident promotion grant

**Recorded:** 2026-11-23 · [ORB-27598] · Approved by the owner on 2026-11-23; the assignment's approval comment
records his direction to implement the per-mandate right.

A live resident cycle can use `promote_held` to move a `no-auto-approve`
proposal to backlog when its latest pilot is current and clean. Eligible
proposals are bugs, refactors and chores. The `breaking-change`, `design`
and `no-drain` tags exclude a proposal. The update checks the proposal and
pilot under the task write lock and records the assessment and cycle grant
in a task comment with the approval.

The grant applies to eligible proposals in the mandate's own workspace,
including proposals filed by someone else. Ordinary resident promotion,
drain approval and human approval keep their existing authority.

One alternative was to limit the grant to proposals filed by the mandate
within its window. Another was to raise a human decision on each proposal.
The approved option gives the operator control at the mandate level and
uses the current pilot to bound each approval.

Cost: Every use needs a reusable pilot receipt and a separate grant.
Proposals with stale or warning assessments wait for a fresh pilot or
human approval.

**Code anchors:** `crates/orbit-core/src/app/task/pilot/promotion.rs::resident_promotion_assessment`,
`crates/orbit-core/src/app/resident/guard/grant.rs::resident_task_update_audit`.

## Residents may start review-only delivery recovery under recover

**Recorded:** 2026-11-23 · [ORB-26835]

### Context

A failed delivery can need source edits and fresh operator-host validation after the
base advances. Refresh brings in the base and starts checks. Requeue leaves admission
to a later dispatch.

### Decision

Add `recover` for `orbit.task.recover` action `resume_delivery`. The authenticated
cycle broker records the action and starts the source-repair pipeline for a blocked
task's stopped failed or held publication in a covered local workspace with
before-PR or before-landing review policy. The leaf continues the authenticated
candidate on the current base, makes its source changes and submits it through the
normal PR pipeline with review as the completion target. Fresh validation and review
run where their normal gates apply; light-delivery exemptions may make either gate
not applicable. Landing still requires a separate `merge` action and applicable
landing checks.

The operator retains decision answers, live-claim recovery, review resets and
reconciliation, handoff retry and revocation, and general source-repair submission
and reconciliation. The resident
can proceed with an open final-recovery decision only when every option explicitly
carries routine or reversible risk and the request has no separate human action.
Other open requests, unknown risk, and irreversible options hold recovery. The leaf
admission records no decision answer.

A cycle gets one attempt. The task gets one resident reservation per rolling 24
hours across all mandates, charging failed starts after reservation as well. Each
reservation gets a shared 120-minute agent deadline from admission. The ordinary
source-repair and review budgets also apply.

- Cost: stopped owner-local published candidates only. Cases requiring more time or
  authority remain visible to the operator with the preserved candidate intact.

## Recover also repairs a review delivery whose pull request conflicts

**Superseded in part by:** [Conflicting review repair under review timing off](#conflicting-review-repair-under-review-timing-off)
**Recorded:** 2026-11-28 · [ORB-29981]

### Context

A completion that finds its pull request in conflict with its base stops held and
leaves the task in `review`. `resume_delivery` admitted only blocked tasks, so a
resident with `recover` was refused, `refresh` refuses any conflict, and the
delivery waited for an operator although waiting never clears a conflict.

### Decision

`resume_delivery` also admits a task in `review` when the forge reports the stopped
run's published pull request conflicting with its base on exactly the authenticated
published head. Everything else in the decision above still applies: the same
leaf, fresh validation and review where their gates apply, before-PR or
before-landing review policy, and the rolling 24-hour resident reservation. A
review task whose pull request does not conflict, whose head moved, that is tagged
`security` or `security-review`, or that already holds a resident reservation is
refused with nothing written.

- Cost: one more review-state stop leaves the operator queue. Review-state stops
  for any other reason still need the operator.

## Conflicting review repair under review timing off

**Recorded:** 2026-12-10 · [ORB-35422]

**Code anchors:** `crates/orbit-core/src/app/run/resume/source_repair/admission.rs::submit_delivery_recovery`, `crates/orbit-core/src/app/run/resume/source_repair/resident.rs::require_resident_review_conflict`, `crates/orbit-core/tests/runtime/source_repair/held_publication/review_conflict.rs::resident_resumes_conflicting_review_delivery_when_review_timing_is_off`

### Context

The entry above admitted a conflicting review delivery only with before-PR or
before-landing review policy. A workspace with `review.timing = off` therefore
stranded an authenticated conflicting review pull request and its footprint
locks, although the leaf only reconciles that candidate with its base and
fresh validation and review still run where their gates apply.

### Decision

`resume_delivery` admits a task in `review` whose published pull request the
forge reports conflicting with its base on exactly the authenticated
published head under any review policy, including `review.timing = off`. The
blocked-task route still requires before-PR or before-landing review policy
(the preflight policy check applies only outside `Review`). The exact-head,
conflict, `security`/`security-review` exclusion, rolling 24-hour resident
reservation and pull-request repair-budget requirements still apply: a spent
budget, a nonconflicting pull request, a moved head and a blocked task without
a review layer are refused with nothing written.

- Cost: one more timing-off review stop leaves the operator queue for a bounded
  resident leaf instead of stranding its locks; blocked tasks without a review
  layer still need the operator.

## Recover also frees an abandoned drain claim

**Recorded:** 2026-11-29 · [ORB-30761] · approved by the owner

### Context

A resident holding `recover` saw two `claim_stale` items whose claims, taken by
another host, showed no activity and had expired reservations. Both
`orbit.drain.claims` and `recover_claim` were operator-only, although the
attention item's `next` named that call, so the tasks stayed claimed for about
nine hours until a later drain on another host picked them up.

### Decision

`recover` also reads `orbit.drain.claims` and reaches `recover_claim` through the
cycle's broker, in the mandate's own workspace. Core admits the recovery only for a
`claimed` or `running` claim with no merge intent to reconcile, an expired
reservation and no live run on the claiming host, and only to `blocked` or
`backlog`. The owner has no route to ask another host about its runs, so a remote
claiming host counts as unreachable past the reservation, and any claim event
recorded after the expiry keeps the claim. A claim on this host needs its bound
run absent or terminal. Every other recovery stays with the operator, as does
the decision whenever the evidence is not conclusive.

- Cost: a remote attempt that outlived its four-hour reservation and reported
  nothing since can be fenced while still running. Its later settlement is
  refused as stale and the work is redone. The bound is accepted because a leaf
  that has been silent that long is almost always dead, and leaving the claim
  costs hours of blocked work.

## Recover does not repair a review delivery whose required checks fail

**Recorded:** 2026-12-09 · [ORB-34192] · the operator set this route aside on 2026-12-09 and approved [landing stop requests](../human-decision-channel/specs/landing-stop.md) in its place

**Code anchors:** `crates/orbit-core/src/app/run/resume/source_repair/resident.rs::require_resident_review_conflict`

**Principles:** CP-5 over CP-9: no review pull request with a repair left and no repairer has been observed, so the resident gains no source-changing authority on an expected case. CP-2: the stop is made to ask first, and its answers shape the route.

### Context

A resident with every right watched a review pull request fail its required checks for seventeen
hours. `resume_delivery` admits a review task only when its pull request conflicts, the wake
rule sends failed checks to `refresh` alone, and `refresh` changes no source. A design proposed
admitting failed checks under `recover` too: after a thirty-minute stall on the authenticated
head, with a green base, once per pull request and inside the shared budget of three repairs.

That route would not have repaired the pull request it came from. Its three repairs were spent
before the resident's first cycle, and its head was one no repair route authenticates
([ORB-34198]). Of 4,249 delivery runs in one workspace from 2026-11-24 to 2026-12-09, 4,162
already ran with automatic repair. The case the route serves, a red review pull request with a
repair left and nobody to start it, was not counted: the task histories that hold the repair
ledger were out of reach of the read.

### Decision

`require_resident_review_conflict` keeps admitting a conflict and nothing else. A failed
required check on a review pull request stays the operator's to repair. Once
[landing stop requests](../human-decision-channel/specs/landing-stop.md) are built, the stop
reaches the operator as a request.

The route is deferred, not rejected. The evidence that reopens it is those requests: stops with
code `required_checks_failed`, a repair left, and the answer that repairs in place. Five in
thirty days is the starting bar, unmeasured. A reopened design starts from the proposal's
guards: the stall, settled checks, a green base, one resident check repair per pull request, and
a request when the repair fails.

### Consequences

- A resident that sees a red review pull request still has `refresh` and a notice, and nothing
  that changes source.
- Cost: a red review pull request with a repair left waits for the operator's answer where a
  bounded leaf could have started the repair, and under a keeper drain with automatic repair
  off that is every such pull request.
- Cost: the reopening evidence comes only from deliveries the owner landing records a stop for.
  A red pull request from a delivery that stopped at `review` raises no request and is not
  counted.

## A resident may accept a partial shortfall on a landed task

**Recorded:** 2026-12-10 · [ORB-34717] · approved by the operator

**Code anchors:** `crates/orbit-core/src/app/resident/shortfall.rs::resident_task_done_audit`, `crates/orbit-types/src/workflow/unmet_criteria.rs::ShortfallAcceptance`

**Principles:** CP-9 over CP-1: a landed task waiting hours on a person for a recorded partial is the bounded case a resident may settle, and the reason and follow-up it must record keep the waiver honest. CP-1: an unmet criterion, a task not landed and an excluded tag stay with the operator.

### Context

When an implementer reports a criterion unmet or partial, completion holds the task in `review`
for a person to accept the shortfall. On 2026-12-09 six merged tasks sat held for six to
seventeen hours until a captain completed them. Their work had landed; only the recorded
acceptance was missing. A resident holding `merge` could also move such a task to `done`, which
waived the held criteria without recording why. The
[decision-routing spec](../human-decision-channel/specs/decision-routing.md) keeps waiving an
acceptance criterion `operator_only`.

The operator approved the right on 2026-12-10, and its carve-out from the operator-only waiver
([ORB-34679]).

### Decision

A new right, `accept_shortfall`, lets a cycle complete a task held in review on its
implementer's report, through `orbit.task.update` with `status: "done"` and one
`accept_shortfall` entry per held criterion: the criterion, a reason, and a follow-up task or
`none` with a reason. Core admits it only when every held criterion is partial, the task's
delivery has landed, the task carries none of `no-auto-approve`, `breaking-change`, `security`
or `design`, and the cycle's grant covers the task's workspace. The reasons, follow-ups and the
cycle's ledger key are written to the task's history in the same update that completes it.

The carve-out is exactly this wide. An unmet criterion stays with the operator. Anything wider
goes back to the operator. `merge` no longer completes a held task: that call is refused and names
`accept_shortfall`.

### Consequences

- A landed task held on partial criteria completes within a cycle, and the history shows who
  accepted each shortfall, why, and what follows it.
- Cost: a resident's acceptance replaces a person's judgment on a partial. The follow-up it
  names, or its reason for none, is the only check, read after the fact.
- Cost: a cycle holding `merge` without `accept_shortfall` can no longer complete a held task,
  so an operator whose mandate relied on that must grant the new right.

## A resident may archive work the base branch already resolved

**Recorded:** 2026-12-10 · [ORB-34718] · approved by the operator

**Code anchors:** `crates/orbit-core/src/app/resident/archive.rs::resident_task_archive_audit`, `crates/orbit-core/src/app/resident/guard/scope.rs::ResidentCallClass::ArchiveTask`

**Principles:** CP-4 over CP-1: a queued repair whose break the base branch already fixed wastes a run when a drain admits it, so a resident may retire it, and the evidence core verifies and records keeps the archive honest. CP-1: a task a person made, holds, crews or tagged for the operator, and any archive without evidence, stay with the operator.

### Context

On 2026-12-09 a resident found five repair tasks superseded: other deliveries had fixed the base
break they targeted, and the base branch was green. It held no right to archive them, so they sat
in backlog for sixteen hours, and the drain admitted one the moment its lock freed and spent a
run on a fixed failure. The CI sweep already retires its own repairs on positive evidence at
admission; nothing covered superseded work in general. The
[decision-routing spec](../human-decision-channel/specs/decision-routing.md) makes archiving a
task `irreversible`, which is operator-only.

The operator approved the right on 2026-12-10, and confirmed its carve-out from the operator-only
archive on the same day ([ORB-34679]).

### Decision

A new right, `archive_superseded`, lets a cycle archive a task through `orbit.task.update` with
`status: "archived"`, an `archive_superseded` field naming the superseding evidence (a commit
on the workspace's base branch, or a `done` task) and a one-line reason as `note`. Core admits it only when
the task is `proposed`, `backlog` or `blocked`, no run owns it and no open pull request is bound
to it, it carries no hold, no human crew and none of `no-auto-approve`, `breaking-change`,
`security` and `design`, it was not created by a human or on an operator's request, and the
cycle's grant covers its workspace. Core resolves the commit and checks the base branch contains
it, or checks the task is `done`, and writes the evidence, the reason and the cycle's ledger key
in the archive note.

The carve-out is exactly this wide. Rejecting a task stays outside the right, and so does any
archive these conditions do not admit. Anything wider goes back to the operator.

### Consequences

- Superseded work leaves the queue within a cycle, and the history shows what resolved it, why,
  and which cycle archived it.
- Cost: a resident's judgment that a commit or a done task resolves the task replaces a
  person's. Core checks only that the evidence exists on the base branch, not that it fixes the
  task; the reason is read after the fact, and an operator can reopen an archived task.
- Cost: a task with no recorded creator, or filed on an operator's request, stays queued until
  the operator archives it, even when it is superseded.

## Task References

- [ORB-21229] — rewrote the resident-orchestrator design and recorded these decisions
- [ORB-25959] — let resident cycles with `dispatch` re-pilot and requeue
- [ORB-26184] — refuse resident cycles' candidate discards during requeue
- [ORB-26762] — overnight mandate whose follow-ups motivated drain status, friction updates and PR refresh
- [ORB-26832] — admit `orbit.workflow.auto` `status` reads for live resident cycles without operator capability
- [ORB-26833] — let resident cycles update friction records in covered workspaces without a right and without re-homing
- [ORB-26834] — add the `refresh` right to merge base into a held or review delivery pull request head and re-run required checks without re-review
- [ORB-26835] — add the `recover` right and bounded review-only recovery of a held delivery
- [ORB-29981] — let `recover` repair a review delivery whose pull request conflicts with its base
- [ORB-35422] — let `recover` repair a conflicting review delivery under `review.timing = off`, within the pull request's repair budget
- [ORB-30761] — let `recover` read the claim inspection and free an abandoned drain claim
- [ORB-34717] — add the `accept_shortfall` right to complete a landed task held on partial criteria
- [ORB-34718] — add the `archive_superseded` right to archive a queued task the base branch already resolved
- [ORB-34679] — records the operator's approval of the `accept_shortfall` and `archive_superseded` carve-outs
- [ORB-34192] — proposed letting `recover` repair a review delivery whose required checks fail; set aside by the operator
- [ORB-27598] — add the `promote_held` right for eligible `no-auto-approve` proposals with a clean pilot
- [ORB-25951] — on-call whose chief ruling delegated and conditioned that change
- [ORB-12488] — removed the epic pipeline and the earlier resident-orchestrator folder
- [ORB-10815] — revised the earlier design to v2: epic-owned worktree and windowed drain
- [ORB-10776] — moved the earlier design's fire clock outside Orbit and added its session log

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
title: Resident Orchestrator — Design
owner: claude
created_date: 2026-07-17
updated_date: 2026-12-10
last_validated: 2026-12-04
status: Draft
feature: resident-orchestrator
doc_role: design
type: design
summary: "Roles, mandate and authority, resident lifecycle and fires, the bounded cycle, the manager channel, notices, escalation, widening metrics, migration and pilot, and the manager digest and probes"
tags: [resident-orchestrator]
paths: ["crates/orbit-core/src/app/resident/**", "crates/orbit-core/assets/jobs/**", "crates/orbit-core/assets/activities/**", "crates/orbit-types/src/workflow/automation/members.rs", "crates/orbit-types/src/task/decision/request/**"]
related_features: [routines, condition-triggers, activity-job, human-decision-channel, operator-attention, fleet-notices, mid-run-steering, decision-assistance, granted-tools]
related_artifacts: [ORB-21229, ORB-21263, ORB-26833]
---

# Resident Orchestrator — Design

This document specifies how a resident orchestrator works and answers the nine design questions
of [ORB-21229]. Slices 1–9 ([ORB-21242] to [ORB-21250]) have landed, slice 3 ([ORB-21244], the cycle) as [§5.1](#51-slice-3-as-implemented) describes; slice 10, the pilot ([ORB-21251]), was archived on 2026-11-03 without running and is not done. Exact record shapes and tool contracts are in the specs:
[mandate-and-authority](./specs/mandate-and-authority.md),
[checkpoint-contract](./specs/checkpoint-contract.md),
[manager-channel](./specs/manager-channel.md). The question → section map:

| Question in [ORB-21229] | Answered in |
|---|---|
| 1. The resident's lifecycle | [§4](#4-lifecycle) |
| 2. The checkpoint and resume contract | [§5](#5-the-cycle), [checkpoint-contract](./specs/checkpoint-contract.md) |
| 3. The channel between manager and resident | [§6](#6-the-manager--resident-channel), [manager-channel](./specs/manager-channel.md) |
| 4. Notices | [§7](#7-notices) |
| 5. Escalation | [§8](#8-escalation) |
| 6. Metrics before widening | [§9](#9-metrics-that-gate-widening) |
| 7. Migration from today | [§10](#10-migration-and-pilot) |
| 8. A pilot | [§10](#10-migration-and-pilot) |
| 9. The manager digest and probes | [§11](#11-the-manager-digest-and-probes) |

## 1. Roles

| Role | What it is | Holds a loop? | Holds state? | Writes |
|---|---|---|---|---|
| Human | Daniel, the operator | — | — | Authority grants, decisions, approvals |
| Manager | An interactive session of any registered crew; the human's only conversational surface | No | No: everything it knows it reads from Orbit | Mandates, relays, control actions, notices |
| Resident | One per mandate; Orbit cycles, no process between them | No (the OS clock fires it) | Only in Orbit: mandate, checkpoints, task state | Checkpoints, dispatches and promotions within authority, escalations |
| Leaf executor | The existing drain and leaf pipeline | — | — | Unchanged |

The manager is a role, not a program. Orbit ships it an MCP role (`orbit mcp serve --role manager`)
and a skill reference
([ORB-21250]), not a process. Any session that loads them can act as manager, and two manager
sessions at once are safe because neither holds state: both read and write the same records. The
manager does four things for the human: files and scopes mandates; relays grants, decisions and
directions verbatim; posts fleet notices; and summarises residents on request or on the digest
cadence ([§11.1](#111-the-manager-digest)).

A resident owns **coordination only**. When the workspace's integration base can be resolved, its
reviewer-profile agent receives a disposable, read-only managed checkout of that base for the live
cycle, passed as matching `workspace_path` and `repo_root` declarations. This is a cycle inspection
checkout, not a leaf implementation worktree: the resident acts through Orbit tools rather than
editing source files, and checkout changes are not committed or delivered. The resident has no pinned drain slot or admission path of its own; leaf
tasks it dispatches run on the normal pipeline under the normal footprint rule. The
epic-is-a-tag decision of [ORB-12488] stands
([4_decisions.md](./4_decisions.md#coordination-only-the-resident-owns-no-execution)).

## 2. The mandate

A mandate is an `[orchestration]` assignment task, the record constellation already keeps, with two
additions ([specs/mandate-and-authority.md](./specs/mandate-and-authority.md)):

- the `resident` tag, which makes it a resident's mandate;
- a versioned `resident/mandate.json` artifact: goal (the task description stays the narrative),
  exit criteria, deadline, covered workspaces, the tasks or tags it watches, crew, cadence floor,
  heartbeat and continuity preference.

The mandate's **authority** is a separate record on the same task, with its own write rule (§3).
Keeping it apart from the mandate means the manager can draft and edit a mandate freely while
authority changes stay human-only.

The assignment is `in-progress` while the resident runs. Core moves a handoff to `review` for
the human to close as `done` with an execution summary. At a standing seat's routine deadline,
core archives the assignment with its summary ([standing residents §3](../standing-residents/2_design.md#3-shift-change)).

## 3. Authority

Authority answers one question per action: may this resident do this, here, now? Core answers it,
not the prompt.

- **Rights.** `dispatch` (start or requeue leaf runs and drains), `promote` (move an ordinary
  `proposed` task to `backlog`, where the drain can admit it), `merge` (land a reviewed PR),
  `plugin_upgrade` (a recognized right with no cycle tool: no resident cycle installs or upgrades
  a workspace plugin), `refresh` (merge the base tip into
  a held or review delivery PR and start its required checks, when the merge is conflict-free),
  `recover` (for a blocked task when the workspace requires before-PR or before-landing review,
  and for a review task whose pull request conflicts with its base under any review policy; start a recovery
  leaf that may make the needed source changes to a stopped delivery's preserved candidate and
  submits it to the normal PR pipeline with review as the completion target; fresh validation
  and review run where their gates apply, subject to normal light-delivery exemptions; handoff
  remains at review),
  `promote_held` (move an eligible `no-auto-approve` proposal to `backlog` with a current clean
  pilot), `answer_triage` (answer a final-recovery block-triage request with its low-risk,
  reversible recommended answer), `jobs` (invoke a directly runnable catalog job or cancel a run
  in a covered workspace), `config` (set one non-floor configuration key in a covered workspace),
  `auto_task` (create or update an auto-task definition in a covered workspace),
  `accept_shortfall` (complete a landed task held in review on partly met criteria, recording a
  reason and a follow-up for each [ORB-34717]) and `archive_superseded` (archive a queued task
  the base branch already resolved, recording the superseding commit or `done` task, a reason
  and the action key [ORB-34718]). Task-pilot assessment
  is a separate gate: it can assess
  eligible `proposed` or `backlog` tasks. Reading (including `orbit.attention` runtime attention
  for covered workspaces [ORB-25254]), commenting, filing `proposed` tasks, filing
  friction records in the mandate's own workspace, updating friction records in any covered
  workspace (without moving them via `rehome_to`) [ORB-26833], and checkpointing need no right. Anything not
  listed (releases, tags, publishing, host changes, secrets, and any configuration key on the
  resident config floor) is not grantable to a resident in v1.
- **Scope.** A list of covered workspaces. A tool call naming a workspace outside the list is
  refused. The cross-workspace writes are friction updates, which need no right, and four
  brokered routes: delivery recovery (`recover`), job invoke and cancel (`jobs`), config set
  (`config`) and auto-task add and update (`auto_task`). Each brokered call goes through the
  run's authenticated broker on the mandate's home workspace, where core verifies the live
  cycle, the right and that the target is covered before the target opens or anything is
  written. Every other write stays in the mandate's own workspace.
- **Enforcement.** The cycle's tool grant is computed from the authority at cycle start and frozen
  for the cycle, like a dispatched attempt's [granted tools](../granted-tools/1_overview.md). A right the
  mandate lacks is a tool the cycle cannot call; a workspace outside scope fails the call in core.
  Exercising a resident right on an operator-only operation requires the run's authenticated
  resident broker [ORB-26169]. Core also refuses `resident.*` writes whose cycle id is not the mandate's live cycle.
- **Who widens.** Only the human. The operator at a native terminal writes a grant directly
  (`orbit resident grant`); any MCP session, even one served `--operator`, counts as a relay. The
  manager, which is an agent session, submits the same input and gets a
  **grant request** instead: a decision request on a new `resident_authority` gate that quotes the
  human's words verbatim, names the relaying session and lists the exact rights added. The authority
  changes only when the human answers it through the decision channel (dashboard, CLI or a
  registered channel such as email). The manager therefore cannot widen authority on its own, and a
  fabricated or misread relay costs one refused decision, not a merge.
- **Widening from the dashboard.** The dashboard Residents view ([§6.1](#61-the-dashboard-path)) widens
  only when its server runs `--operator`, through the governed operation `resident.write`. It does
  not grant like a native terminal. It raises the `resident_authority` request with the operator's
  quote, naming the dashboard as the relaying session, and answers it `grant` as the human in the
  same action. So the change is recorded `via: decision:<id>`, and the request, the answer and a
  `dashboard.operations` audit row all name it. A dashboard served without `--operator` cannot
  widen, narrow or answer a `resident_authority` request (403 `authorization_denied`). Agents and
  MCP sessions are unchanged: they only raise requests.
- **Who narrows.** The human and the manager, through `orbit.resident.grant` and
  `orbit.resident.control`. A model cycle cannot narrow itself that way: core refuses grant, relay
  and control calls from a resident cycle. Removing a right, dropping a workspace, shortening the
  deadline, pausing and stopping are all narrowing. Widening is gated and narrowing is free
  ([4_decisions.md](./4_decisions.md#narrowing-is-free-widening-needs-the-human)).
- **What always goes to the human.** Product scope, architecture, security, material cost, and
  anything beyond the mandate. [§8](#8-escalation) lists the classes.

### 3.1 Recover a preserved delivery

With `recover`, the cycle calls `orbit.task.recover` action `resume_delivery` for a blocked
task and its exact stopped, failed or held delivery run. A task still in review is admitted
too when the forge reports that run's published pull request conflicting with its base on the
exact published head; waiting never clears a conflict, and the leaf reconciles it. The host authenticates the published
candidate, records the cycle's action key, and admits a separate recovery leaf (for a blocked task, when the
workspace requires before-PR or before-landing review; a conflicting review task needs no review policy). The leaf continues the preserved
changes on the current base, makes all source changes it needs, and updates the same PR through
Orbit's ordinary publication pipeline with review as the completion target. That pipeline
runs fresh candidate validation and review where their gates apply; normal light-delivery
exemptions may make either gate not applicable. The task still returns at review for handoff.
The cycle acts through Orbit tools from a read-only checkout. Landing a changed head remains a
separate `land` action under `merge`; applicable landing gates and branch protection still
govern it.

The same `resume_delivery` action can continue a held PR completion whose only
failure was a host-recorded exhaustion of GitHub's core quota. The task stays in
review while the run is held. After the recorded reset, the host checks fresh
core capacity for the same credential, the unchanged PR and head, and the
original validation and exact-head review. It resumes the original completion
from its checkpoints. Open decisions still require the operator, and replay
cannot start another completion of that hold.

The operator retains decision answers (except a qualifying final-recovery triage answer under
`answer_triage`), claim recovery (except bounded recovery of an abandoned claim in a mandate's
own workspace by a live cycle holding `recover`; see
[Claim recovery](specs/mandate-and-authority.md#claim-recovery)), review resets and reconciliation, handoff
retry and revocation, and general source-repair submission and reconciliation. For source repair, an open
block-triage request raised by final recovery permits recovery only when it has at least one answer,
requires no human action, has a recommended answer, and both its request risk tier (the highest risk
across offered answers) and its recommended answer's risk are routine or reversible. The recommended
answer may not archive, reject or land the task. A non-recommended archive is reversible and does not
block recovery; a non-recommended reject or land is irreversible, so it raises the request risk tier and
blocks recovery. Other open requests hold recovery. Starting a leaf never records a decision answer.

A cycle can attempt one recovery. A task can reserve one resident recovery per rolling 24 hours
across all mandates. Each reservation permits at most 120 minutes of agent slot time, using one
shared deadline from admission. The task's usual source-repair and review budgets still apply.

## 4. Lifecycle

### 4.1 Creation

1. The human tells the manager what they want ("finish the scribe v2 slices; you may dispatch and
   promote in orbit-office, not merge").
2. The manager files or reuses the `[orchestration]` assignment in the owning workspace with the
   `resident` tag and writes `resident/mandate.json` (goal, exit criteria, deadline, covered
   workspaces, watched tasks, crew, cadence).
3. The manager submits the authority grant with the human's words verbatim. From an MCP session
   that always raises a `resident_authority` decision request, and the human answers it.
4. The mandate becomes `active` when it has a valid mandate artifact and its assignment is open
   (tagged `resident`, control active): a grant is not an activation prerequisite. Its
   first fire follows on the next clock tick.

From the dashboard, steps 2 and 3 are one start flow in the Residents view
([§6.1](#61-the-dashboard-path)): it creates the tagged assignment with its
`resident/mandate.json`, widens it with the human's words as an answered request, and turns the
workspace's cycle routine on when it is off. These are three separate writes; a refusal names the
step and says what already exists.

Granted rights authorize action, not activation. A mandate without granted rights still runs
observe-only cycles by default. That is useful for a resident that only watches and reports.

### 4.2 Fires

Residents ride the existing clock: there is no resident daemon
([4_decisions.md](./4_decisions.md#residents-ride-the-clock-no-resident-daemon)). One seeded,
default-disabled routine per owner workspace, `resident-cycle-<workspace>`, uses a new typed state
trigger kind, `resident_due`. Its observation rule, deterministic and model-free like
`preparation_eligible`, evaluates every active mandate whose assignment task lives in that
workspace and marks it due when:

- an item its **wake digest** covers changed in a way the mandate acts on since its last
  checkpoint's observation ([§5.1](#51-slice-3-as-implemented)); or
- its latest started cycle's own **planned next wake** arrived and, clamped between the floor and
  the heartbeat, is strictly before the heartbeat; a checkpoint from an earlier cycle does not
  apply, and if the latest started cycle has no usable checkpoint of its own (missing or
  superseded, or ended `incomplete`), its heartbeat is the planned check instead. A plan clamped
  to the heartbeat itself adds no independent planned-wake reason: it coincides with the ordinary
  heartbeat below, so an otherwise unchanged mandate can still take the unchanged heartbeat skip
  when its other guards pass; or
- its **heartbeat** has elapsed since the last published resident cycle; or
- its **sweep** has elapsed: `cadence.sweep_minutes` is set and that much time has passed since the
  sweep clock last started. A tracked cycle (one with a `resident_model_launch_tracked` record) starts
  the clock at its `resident_model_launched` record, and contributes nothing without one. An untracked
  cycle (one from before launch tracking) starts the clock at its own start, unless it has an
  `unchanged` checkpoint. The clock is the latest such time; task creation applies only when no cycle
  gives one. An unchanged heartbeat check publishes a cycle without launching a model, so it does not
  reset the sweep clock; or
- a control action asks for a cycle (`wake`, `resume`, `release`);

and in every case only when the **cadence floor** has elapsed since the last published cycle (default:
the heartbeat; validated minimum 5 min, checked at clock ticks) and no cycle is live. The sweep is an
independent reason, not a second heartbeat: `sweep_minutes` is at least the floor. A sweep due without
the heartbeat in the same scheduling check starts a model cycle even when nothing changed. When the
sweep and heartbeat are both due, the unchanged-heartbeat rules below may skip the model cycle.

A heartbeat makes a mandate due for a scheduling check; it does not promise to start a model
cycle. When the heartbeat is the only due reason, or the only other one is a sweep due in the same
check, and the watched baseline is unchanged, the cycle entry point can record an `unchanged`
checkpoint and return without starting a model cycle, but only while all of these hold: the deadline
has not passed, no maintenance notice is open, the previous checkpoint exists and did not end
`incomplete` or `handoff`, and no request the resident raised on the assignment, or on a task in its
baseline, is still open. Otherwise the heartbeat runs the model cycle. A coincident sweep also needs
a complete qualifying attention read for the mandate's covered workspaces and rights (the items the
would-wake log records). A complete read advances the digest stored in the grant; the combined wake
skips only when that digest matches the last complete read (an assignment with no earlier read
compares against an empty one), the watched baseline is unchanged and every guard above passes. A
failed, degraded, truncated or unresolved-workspace read starts the model cycle even if no visible
items changed, and leaves the last complete digest untouched until a complete read is available. A
sweep due without the heartbeat, a sweep that finds a changed item (`digest_changed`), new or changed
attention, or any other wake reason also runs the model cycle. Only a sweep reads attention: the wake
digest and the due decision of every other wake ignore it.

The heartbeat clock uses the last published resident cycle, while the sweep clock follows the
launch-or-cycle-start rule of the sweep wake above. An unchanged heartbeat check publishes a cycle
without launching a model, so it advances the heartbeat timestamp but leaves the sweep timestamp
unchanged. Equal heartbeat and
sweep intervals therefore do not guarantee that both reasons become due in the same check: an idle
heartbeat skip may happen before the sweep is due, leaving a later sweep-only check to start a model
cycle. Conversely, when both reasons are due together and the unchanged guards pass, the sweep may be
skipped. The interval values alone do not promise a fixed model count per sweep interval for an idle
mandate.

The wake digest is a hash over the facts that can change what a cycle should do:

| Event | Observed from |
|---|---|
| A watched task's status, revision or pilot assessment changed | task store |
| A watched task's run finished, failed or stalled; its PR or CI state changed | run store, the existing PR/CI evidence |
| A decision request the resident raised was answered or expired | decision requests |
| A notice in a covered workspace opened, changed or closed | notice store ([fleet-notices](../fleet-notices/1_overview.md)) |
| A new comment on the assignment not written by the resident (a relay, an operator note) | assignment history |
| The mandate or authority changed | assignment artifacts |

The watch set is built in this order and cut at 200 tasks per mandate: the tasks and tag matches
the mandate's `watch` names (by id, sorted), then the subjects of the last checkpoint's actions,
then the tasks the previous shift of the same seat acted on, then tasks still open in the previous baseline. Tasks past the
cap contribute no item at all, not even a status and revision hash, so a change to one wakes
nothing until it enters the set. The explicit `watch` entries sort first, so a large `watch` can
crowd out the resident's own acted-on tasks.

Waiting costs one store read per mandate per tick and starts no agent. That is what "waiting is a
cheap no-op" means here.

Why a typed kind and not a [condition trigger](../condition-triggers/1_overview.md)? A condition fires
once per subject edge of a predicate. A resident needs "anything in this set changed since my last
checkpoint", with the checkpoint as the cursor, plus a heartbeat and a floor. That is one
observation rule, not an expression. Workspaces may still add condition-triggered routines that call
`orbit resident control wake`, for situations the digest does not cover.

### 4.3 Cadence floor

The floor bounds cost when there is something to react to. It defaults to the heartbeat
([ORB-25105]), so the heartbeat makes a mandate due for a check at that interval even when nothing
changed. A heartbeat-only check with an unchanged watched baseline can record an `unchanged`
checkpoint without starting a model cycle. A manager sets a lower floor only when the operator asks
for faster reaction. The validated floor minimum is 5 min; the clock cadence is not part of that check.
The clock observes the floor at each tick, so the floor takes effect at the first tick at or after it
elapses. A busy mandate whose qualifying changes arrive on every tick starts one model cycle per floor
interval and sees all
accumulated changes together. With complete unchanged attention and no other wake reason, an idle
mandate with `sweep_minutes` set can start a model cycle when the sweep is due without the heartbeat.
A sweep due with the heartbeat records `unchanged` only when the watch baseline and complete
qualifying attention read are unchanged and every skip guard passes; the sweep remains due after that
skip because no model was launched. Since heartbeat checks use the last published cycle and sweeps
use the sweep clock described above, the configured periods do not determine a fixed idle model count.
An incomplete, degraded or truncated attention read starts a model cycle and leaves the last complete
digest in place until a complete read can be compared with it.

Heartbeat-only due checks per hour at steady state (STD-08 R1): with a 20-minute heartbeat and an
unchanged watched baseline, a mandate may record 3 unchanged checkpoints an hour (60 / heartbeat),
without starting model cycles. Drain churn on tasks it acted on is not a qualifying change. A planned
next wake or a qualifying change can start a model cycle sooner, subject to the floor; with an
explicit 5-minute floor on a clock that ticks at least every 5 minutes, the ceiling is 12 model cycles an
hour, only while the resident keeps planning early wakes or qualifying changes keep arriving.

### 4.4 Ending

A mandate ends when one of these is recorded, and the cycle that sees it writes a final checkpoint
with `outcome: ended` and the reason:

- **exit criteria met**, judged by the resident and verified against task state where the criterion
  is checkable (all watched tasks `done`, for example). The resident writes an execution summary
  and a `handoff` checkpoint; `resident_finalize` moves the assignment to `review` and the human
  closes it.
- **deadline passed**. The owner sweep stops the mandate. Core settles the assignment after any live cycle finishes or is recovered. The summary can carry the last recorded checkpoint notes and blocking requests. A live cycle may checkpoint and finalize, but cannot exercise delivery rights after the deadline.
- **human stop** (`orbit resident control stop`, through the manager or directly). The stop then
  hands the assignment to `review`.
- **takeover**. The human or an interactive session takes the mandate; firing stops until `release`
  ([§6](#6-the-manager--resident-channel)).

Pause and stop prevent a new cycle from starting. A live cycle keeps its frozen grant subject to the current deadline, completes,
checkpoints (or receives a synthesized checkpoint from `resident_finalize`), and exits at the next
cycle boundary, within at most one agent budget.

### 4.5 Handoff to the human

A handoff is the final checkpoint plus the assignment's execution summary: what was done, what is
open, which decisions are pending. Core, not the resident, sets `review`: the
cycle's own run owns the task, so `resident_finalize` settles the `handoff` checkpoint, and
`resident_observe` settles one whose finalize never ran. Reopening the assignment resumes its cycles.
While the mandate is active core keeps the assignment `in-progress`, set when the mandate is created
or attached and at the latest when a cycle starts: `backlog` would offer it to drains. The
manager surfaces it in the next digest and `orbit attention` lists the review as `review_waiting`.
A seat's routine deadline handoff is archived and goes to the next shift's first brief and the
digest. A blocking decision, an incomplete ending, or an operator stop still goes to review.

## 5. The cycle

A cycle is one run of `resident_cycle_pipeline`, a catalog job with three phases:

1. **`resident_observe`** (deterministic). Takes the cycle lease (a fenced lease keyed by the
   mandate; a held lease defers the fire). Loads the mandate, effective authority, the latest full checkpoint
   and up to four earlier summaries (both skip heartbeat `unchanged` records; [checkpoint contract](specs/checkpoint-contract.md#resume)), open requests and their answers, the wake reasons and their facts, the
   notices in scope, and the workspace's standing goals. Computes the cycle's tool grant
   ([§3](#3-authority)), narrowed to observe-only when a maintenance notice is open
   ([§7](#7-notices)). If the previous cycle has no checkpoint, it marks this cycle a **recovery
   cycle** and adds the dead cycle's audit rows (actions taken under its action keys) to the brief.
2. **one `agent_loop`** (the crew from the mandate). The mutually exclusive `cycle` and
   `cycle_fallback` steps select the managed checkout or the registered-checkout fallback.
   The agent does one bounded cycle of work: check, recover, dispatch, promote, merge within
   the grant; escalate what it must not decide; and
   write its checkpoint with `orbit.resident.checkpoint`. The loop has a turn and wall-time budget
   (default 30 min); it is coordination, so it should rarely need it.
3. **`resident_finalize`** (deterministic). If the agent wrote no valid checkpoint, writes a
   synthesized one with `outcome: incomplete`, the actions found in the audit log under this cycle's
   action keys and the wake digest it observed, so the next cycle neither repeats nor loses them.
   Releases the lease.

**Durable artifacts are the system of record.** The next cycle reads checkpoints, task state,
decision records and the audit log, never the previous agent's final message. The job declares no
response envelope ([4_decisions.md](./4_decisions.md#a-cycle-is-correct-from-orbit-state-alone)).

**Idempotence.** Every mutating action in a cycle carries an action key
`resident:<mandate>:<cycle>:<n>`, recorded in the checkpoint. Orbit already dedupes other keys, but
none of them resolves a resident key from the cycle's mutating tools today:

- **Action keys on admission.** Run submission resolves an automation attempt's key to an existing
  run before submitting, and task creation reserves it. Landing attempts
  (`landing:{handoff}:{attempt}`) use the same run-submission path, and visual follow-up tasks
  (`visual-follow-up:…`) reserve their keys in task creation.
- **Guarded `orbit.task.add` with `request_id`.** Creation reserves `desktop-create:{request_id}`,
  and a repeat with the same payload returns the existing task. The guarded create takes no
  relations or tags. The dashboard proposal path dedupes `dashboard-create:{request_id}` the same
  way.
- **Guarded `orbit.task.update` with `request_id`.** Edit, comment and review each dedupe on a
  receipt in task history. A promote is a status edit, so its only caller-supplied key is this
  `request_id`.


Both `request_id` forms accept only 1 to 128 ASCII letters, digits, `.`, `_` or `-`, so the `:` in a
resident key is refused. Dispatch, requeue and promote do not accept a resident key on any
agent-callable tool (`orbit.task.recover` action `requeue` takes `id`, `reason` and `discard_candidate` only), and an
ordinary `orbit.task.add` without `request_id` passes no action key. Slice 3 ([ORB-21244]) therefore takes
the other route: core assigns the key. The cycle's tool guard numbers every write and records it in
an action ledger, and a recovery cycle's identical retry gets the recorded result
([§5.1](#51-slice-3-as-implemented)). No mutating tool takes a caller-supplied resident key.

**Crash recovery.** A killed cycle leaves a live-cycle record whose lease expires 40 minutes after
observe (the agent step's 30 min budget plus margin) and no checkpoint. The record counts as dead,
and the next due check adds a `recovery:<cycle>` reason, as soon as any of these holds: the lease
expired, the cycle's run is terminal with a stopped owner, or the run is gone. So takeover can
happen well before expiry when the run died, and the lease is only the fallback for a run that
cannot be shown dead. Recovery is still subject to the cadence floor, which counts from the dead
cycle's start and defaults to the heartbeat, so a mandate with the default floor waits until the
heartbeat has elapsed since that start, then for the next eligible clock tick (60 sec default). A
mandate with a lower explicit floor recovers as soon as that floor has elapsed. The finalize step
of the killed cycle never ran, so the next observe synthesizes its `incomplete` checkpoint as
described above. Recovery latency is therefore bounded by the later of death detection and the
floor plus one tick, not by the lease alone. Recovery cost is measured
([§9](#9-metrics-that-gate-widening)).

**Checkpoint and resume contract.** The checkpoint carries the cycle id, the wake reasons and digest,
actions with keys and results, decisions taken with their class and reversibility, open requests,
delta-only `notes` of at most 600 characters for the next cycle, the next planned wake, and the outcome. The
`resident.request` and `resident.answer` shapes cover escalated questions and manager relays. An
expired provider conversation reconstructs from the mandate, the authority, the latest full checkpoint and bounded earlier summaries (the brief's selection, which skips `unchanged` heartbeat records),
open requests with answers, wake events and notices: the same brief every cycle gets. Continuity, a
resumed conversation, is an adapter that adds context and never changes correctness. Full schemas:
[specs/checkpoint-contract.md](./specs/checkpoint-contract.md).

**Where it runs.** On the owner host of the assignment's workspace, as owner-only automation, like
every state routine. v1 requires every covered workspace to be owned by the same host; a covered
workspace on another owner is refused at grant time ([3_vision.md](./3_vision.md#1-open-questions)).
Slice 1 approximates that check: a granted workspace must be the assignment's own or registered in
the granting host's workspace catalog
([mandate-and-authority](./specs/mandate-and-authority.md#widening)).

**Provider-neutral.** The cycle is an ordinary `agent_loop` with a crew from the mandate, so any
registered crew can run a resident. Provider-specific continuity sits behind the adapter in
[ORB-21246].

### 5.1 Slice 3 as implemented

Slice 3 ([ORB-21244]) ships the fire, the cycle job and the tool guard. Where it differs from the
sections above, this subsection is the authority.

**Fire.** The seeded `resident_cycle` routine (`resident-cycle-<workspace>`, disabled, owner-pinned
like every state routine) uses the `resident_due` state kind with `batch_size: 1` (the kind refuses
any other size). Each tick it reads every `resident`-tagged task in `proposed`, `backlog`,
`in-progress` or `blocked` whose mandate is `active`, and computes:

- the **wake items** ([ORB-25105]), one keyed state each: `mandate` (its hash), `authority` (the
  revision), `assignment` (the assignment's settled decision requests), `watch` (one hash over the
  tasks `watch` names by id or tag: status, review decision, `updated_at` and settled decision
  requests, so any change to them wakes), `task:<id>` for each task the resident acted on,
  `notice:<id>` for each open `warn`, incident or maintenance notice in scope, and `comments` (a hash over
  the wake comments). Tasks the resident acted on are the subjects of the last checkpoint's actions
  plus the still-open ones the previous baseline carried; with the `watch` tasks they are capped at
  200. Their state is a class (`active` for proposed, backlog and in-progress; otherwise the
  status), the review decision and the settled (non-open) decision requests, never `updated_at`.
  Wake comments are every `resident.answer`, and every other non-resident comment except, while a
  cycle is live, those written by the cycle itself (only `human*` writers count inside a live
  window). The **wake digest** is a sha256 over the items;
- the **baseline**: observe records the items in the cycle's grant (`wake_items`), and finalize
  appends a `resident_wake_settled` history entry with the items of the tasks the finished cycle
  acted on (outside `watch`), which replace the observed ones, so the resident's own actions on
  them do not wake it again. Size (STD-08 R1): about 300 bytes of fixed items plus about 40 bytes
  per open task the resident acted on and per open notice, on each grant and settled entry, so a
  resident tending 20 open tasks adds about 1.1 KB to the assignment's history per cycle, 26 KB over
  24 cycles. The due check decodes both maps into a resident wake observation with typed task
  keys and classes. It compares legacy suffix bytes exactly, including suffixes from older
  records. The grant in the cycle brief, the settlement history, and the digest use the
  original sorted string-map format;
- the **reasons**: `first_cycle`; `digest_changed` when, against the baseline of the last
  checkpoint's cycle, an item present in both changed, a new item needs attention (a task the
  resident acted on that is `blocked` or in `review`, a notice opening, any other new key), or an
  item other than such a task is gone (a notice cleared), while a task that only joined or left the
  tasks the resident acted on does not count (a grant without `wake_items`, written before
  [ORB-25105], compares the digests instead); `heartbeat` (since the last cycle *start*, or task creation);
  `next_wake` only when the last checkpoint's `next_wake.not_before`, clamped between floor and
  heartbeat after the last cycle start, is strictly before the heartbeat (ignored when that
  checkpoint is not the last cycle's own — missing or superseded — or ended `incomplete`, in which
  cases the heartbeat is the planned check; a plan clamped to the heartbeat adds no `next_wake`
  reason and leaves the unchanged heartbeat skip eligible when its other guards pass); `sweep` (the mandate sets `cadence.sweep_minutes` and the sweep clock is that old: a tracked cycle advances it at its model launch, not at lease publication; an untracked cycle advances it at its start; an `unchanged` heartbeat skip, including one a coincident sweep rode, does not); `deadline` (once, when the deadline passed after the last cycle started) and
  `recovery:<cycle>` (a dead live cycle);
- **withheld**: `cycle_live` (a live cycle that is not dead) or `cadence_floor` (the floor since the
  last cycle start has not elapsed).

A due mandate becomes a member whose fingerprint is `after:<last cycle>|<why>` (`wake:<at>`,
`heartbeat`, `sweep`, `next_wake`, `changed`, or else the digest), with
its debounce clock at the last cycle start, so it is admitted on the first tick the floor allows.
Admission re-evaluates with the observation's clock and retires a member whose reason changed. A
cycle run settles its member once it stops: applied if it started its cycle, failed (and retried)
otherwise. A control-action wake (`wake`, `resume`, `release`, [ORB-21245]) written after the last
cycle start makes the mandate due with reason `wake` (`status_request` too when asked), as does a
comment on the assignment; `pause`, `takeover` and `stop` stop it firing.

**Lease.** There is no separate fenced lease: the live-cycle record (`resident_cycle_changed`,
compare-and-set) is the lease, with `expires_at` 40 minutes after observe (the agent step's 30 min
wall clock plus margin). A live cycle is dead when it expired, or its run is terminal with a stopped
owner, or the run is gone. Cycle ids are `rcy-<run id>`, so a retried member never reuses one.

**Observe.** `resident_observe` re-checks due state under the run's own clock and either skips
(`cycle_count: 0`, with `skip_reason`), or synthesizes the dead predecessor's `incomplete` checkpoint,
publishes the live cycle and records a `resident_cycle_granted` history entry: the frozen grant
(`rights`, `workspaces`, `observe_only`, `narrowed_by`, `recovery_of`, `digest`, `reasons`). An open
maintenance notice in a covered workspace (or the global scope) empties the rights with
`narrowed_by: notice:<id>`; a passed deadline does the same with `narrowed_by: deadline`. An
unreadable notice store narrows too. The brief carries the mandate, the grant, the latest full checkpoint and up to four earlier summaries (both skipping heartbeat `unchanged` records), open requests, comments since the last cycle, the wake, the notices (title and body as
`untrusted_*`; open ones first, then closed or expired, at most 20, each body cut to 600 characters, with `notices_total` counting every scoped row and `notices_omitted` the rows outside the quote, whose ids the brief does not carry: the resident consults `orbit.notice.list` and `orbit.notice.show` before relying on a notice's absence), and for a recovery cycle the dead cycle's ledger rows. Standing goals and the skill
reference arrive with [ORB-21250]. Observe also makes a detached managed checkout for this cycle of the workspace's integration base:
`refs/remotes/origin/<branch>`, else `refs/heads/<branch>`, with no fallback to the registered
checkout's `HEAD` (with Git's parallel checkout workers, which write the same files). It includes
the checkout's path in the brief as `workspace_path`, and the commit it holds as `worktree_sha`; the
job forwards that path to the cycle activity as both `workspace_path` and `repo_root`, so the
agent-launch integrity check can validate the distinct checkout. A resumed run that already holds
its cycle reuses that checkout, including its scratch. If the integration base cannot be resolved
or checkout creation fails, observe logs a warning, leaves `workspace_path` and `worktree_sha` null
and reports the reason as `worktree_error`. The `cycle_fallback` step
omits both path declarations and launches in the registered checkout; a direct launch there can
still be refused when the sandbox cannot enforce its filesystem policy.

**Finalize.** `resident_finalize` writes the synthesized `incomplete` checkpoint when the agent wrote
none (its `actions[]` from the ledger rows under the cycle's keys), clears the live cycle and
discards its managed checkout. If finalize never runs, the next observe treats the predecessor as
dead, synthesizes its checkpoint and discards its checkout during recovery before starting a new
cycle. Removal is best-effort: failures are logged and may leave a checkout on disk, but its contents
are never committed or delivered. An unlocked registered checkout's contents are cleared in
parallel before `git worktree remove --force` unregisters it; a locked checkout is never cleared
first, so Git's refusal leaves it untouched and is reported. Cleanup requires matching owner
evidence even for a registered checkout. The parallel clear retains its owner nonce until Git
confirms removal, so a restarted cleanup can still verify ownership after an interrupted clear.

**Tool guard.** Core, not the activity's tool list, scopes the cycle. A tool call carries the run id
from the trusted managed-run binding, never from input. For a `resident_cycle_pipeline` run, reads
pass; every write needs this run's live, unexpired cycle (else `resident_cycle_stale`), every
`workspace`/`workspaces` input must resolve to a granted workspace or the assignment's own (else
`resident_scope_refused`), and a right-gated write needs its right (else `resident_right_refused`,
naming the observe-only cause when narrowed). The rights mapping is
[mandate-and-authority](./specs/mandate-and-authority.md#rights--tools). A cycle cannot move a task
to `review` (`resident_handoff_by_checkpoint`): it hands off with a checkpoint
([§4.5](#45-handoff-to-the-human)). Everything else that writes and is not in the mapping is refused as `resident_tool_refused`. Lint without restoration remains a read;
`orbit.task.lint` with `restore_pruned: true` is refused for both a named task and a sweep, including
through native `orbit task lint --restore-pruned`. Context maintenance has no resident right;
operator restoration outside a cycle is unchanged.

The provider envelope uses the live grant recorded for the dispatched run [ORB-27590]. A grant with delivery
rights advertises the corresponding `orbit.workflow` and `orbit.task.recover` families and
supplies them in the nested MCP toolset stamp. Expired and observe-only cycles contribute no
delivery families.
Individual actions still pass through the activity policy and Core's tool guard.

**Action ledger.** Each admitted write (except the checkpoint itself) is keyed
`resident:<mandate>:<cycle>:<n>`, numbered under the assignment's write lock. A `resident_action`
history row with phase `started` precedes the call, and a row with `ok`, `failed` or `refused`
follows it; the response carries `resident_action_key`. In a recovery cycle, a call with the same
tool and input digest that the dead cycle recorded `ok` returns
`{"resident_action": "already_done", "key", "ref", "subject"}` without running; one the dead cycle
left `started` is refused as `resident_action_in_doubt` for the agent to check by reading.

**Deviations from §4–§5.**

- Wake reasons are coarse: `digest_changed` does not say which fact changed; the brief carries the
  facts and the agent compares.
- PR and CI state are seen only through a task's status and review decision (and `updated_at` for
  tasks `watch` names), not read from the PR or CI evidence directly: a red check wakes the
  resident when the pipeline blocks the task or files a repair task it watches.
- Info notices and a notice's edits that keep its status do not wake (§7 says any notice change
  does); they still reach the brief. A `notice:<id>` item is keyed only by "open", so editing an
  open warn leaves it unchanged; opening or clearing one wakes. The resident's own notices (its
  status line rows and any notice authored by the mandate's cycles) are excluded, because a status
  line changes every cycle and would wake the mandate at its floor.
- Cross-workspace writes through another workspace's MCP server are limited to `orbit.friction`
  action `update` and the brokered writes of rights that name a covered workspace:
  `orbit.task.recover` action `resume_delivery` (`recover`), and `orbit.pipeline.invoke` and
  `orbit.pipeline.cancel` (`jobs`). Direct calls to `orbit.config.set`, `orbit.auto_task.add`
  and `orbit.auto_task.update` whose input names a workspace outside the mandate are refused
  as `resident_scope_refused`; the same calls with no workspace or a covered workspace are
  refused as `resident_act_route`. The `config` and `auto_task` rights grant nothing. The
  cycle raises a configuration
  or auto-task definition write as an `orbit` act, and Orbit runs the approved call itself. For
  brokered writes with a covered-workspace target, the guard verifies the live cycle and that the
  target is covered before the write; an uncovered target is refused as `resident_scope_refused`.
  `orbit.friction` action `update` in a covered workspace on the same host
  records its action ledger row on the mandate's home workspace, while updates carrying `rehome_to`
  or `move` are refused as `resident_tool_refused`.
- `plugin_upgrade` maps to no builtin tool yet; `orbit.task.update` with `approve` or `force`
  and `orbit.resident.grant` are refused to a cycle. `orbit.notice.close` is admitted only for
  notices posted by the mandate's own cycles in its own workspace; a cycle cannot post a
  `maintenance` notice, so it cannot close the notice that narrows its authority.
- The heartbeat counts from the last cycle start, not the last checkpoint, so a cycle that never
  checkpoints still cannot fire faster than the heartbeat.

## 6. The manager ↔ resident channel

The channel mostly composes existing records. It adds the grant, relay and control writes and the
`show`/`list` reads, all in a `resident` MCP toolset that the `manager` and `resident` MCP roles
serve ([specs/manager-channel.md](./specs/manager-channel.md)):

| Manager wants to | Mechanism | New? |
|---|---|---|
| Delegate a mandate | `orbit.task.add` / `orbit.task.update` for the assignment, plus `orbit.resident.grant` for authority | `orbit.resident.grant` (S1) |
| Relay a decision or direction verbatim, with provenance | `orbit.resident.relay`: a `resident.answer` comment with the human's words, `relayed_by`, the source (session, channel, time) and, when it answers a request, the request id. A wake event | New tool, existing comment store |
| Relay an authority grant | `orbit.resident.grant` → a `resident_authority` decision request the human answers | New gate kind |
| Answer a resident's escalation | The human answers the decision request directly (dashboard, CLI, email); the manager only reminds | Existing `orbit.decision.*` |
| Ask for a status update | Read the latest checkpoint (`orbit resident show`); if it is staler than the human wants, `orbit.resident.control wake --status-request` forces one cycle | `orbit.resident.control` |
| Stop, pause, take over | `orbit.resident.control pause|resume|stop|takeover|release` | `orbit.resident.control` |
| Post a fleet notice | `orbit.notice.post` ([fleet-notices](../fleet-notices/specs/notice-tools.md)) | Existing |
| See everything waiting on the human | `orbit attention`, filtered to the mandates' workspaces | Existing, plus kind `resident_stalled` |

The resident reports back only through Orbit: checkpoints and the execution summary on the
assignment, decision requests for escalations, and `orbit attention` items. Its escalations are
`decision_open` items, its handoffs `review_waiting`, and a resident with no checkpoint for twice its
heartbeat, three incomplete cycles in a row, or its workspace's cycle routine
disabled — no cycle can fire at all then, however recently it checkpointed — is a new `resident_stalled` kind
([operator-attention](../operator-attention/specs/attention-item.md)). The manager reads those; it
needs no inbox of its own.

A relayed direction is steering within authority, weighed like task text, with the latest relay
winning over earlier ones ([mid-run-steering](../mid-run-steering/1_overview.md) is the leaf-level
precedent). A direction cannot change authority: `orbit.resident.relay` refuses input that names
rights or workspaces, and a direction the resident reads as a widening goes back as an escalation.

### 6.1 The dashboard path

The dashboard's Tasks dock › Residents tab is the human's own surface for the same records, so a
mandate can be set up and steered without a manager session ([ORB-21649]). The list read uses the
batched core card read (`list_resident_mandate_cards`); writes go through the `orbit.resident.*`
tools or the governed core operations beside them, and every write also leaves a
`dashboard.operations` audit row under the governed operation `resident.write` (operator session
only):

| View action | Route | Mechanism |
|---|---|---|
| List mandates, ended ones included, with state, stalled flag, effective rights and workspaces, deadline, open requests, live cycle and latest checkpoint, plus this workspace's configured seat | `GET /api/residents?all=true` | Batched core card read `list_resident_mandate_cards`: what `orbit.resident.show` reports, with the checkpoint time moved to `latest_checkpoint.at` (below), including `ended_at` from the ending stop or terminal status event (null when unknown), plus `goal`, `open_decisions` and `cycle_authority`, in one bundle read per mandate and one notice scan. `seats` is the same status `orbit resident list` reports for this workspace |
| Show one mandate, with its grant and narrow history and the latest checkpoint's wake digest | `GET /api/residents/{id}` | `orbit.resident.show` |
| Create a mandate | `POST /api/residents` | One action: the `resident`-tagged assignment and its `resident/mandate.json`. The draft is checked first by the rule every mandate read applies (the `resident.mandate/v1` parser plus a configured crew), and a refused draft returns that message and writes nothing |
| Widen | `POST /api/residents/{id}/grant` with rights or workspaces to add and a quote | The request-and-answer of [§3](#3-authority), recorded `via: decision:<id>` |
| Narrow | the same route with rights or workspaces to remove | `orbit.resident.grant` |
| Answer a `resident_authority` request another caller raised | `POST /api/decisions/{id}/answer` | The decision channel; operator session only for this gate |
| Pause, resume, wake with a status request, take over, release, stop | `POST /api/residents/{id}/control` | `orbit.resident.control` |
| Relay a direction | `POST /api/residents/{id}/relay` | `orbit.resident.relay`, source `via: dashboard` |
| Enable or disable the workspace's resident cycle routine | `POST /api/routines/toggle` | The existing routine toggle, audited like other operator toggles |

`GET /api/residents` and `GET /api/residents/{id}` add two reads beside that show payload: `cycle_authority` is the grant recorded for the live cycle, or for the latest checkpoint's cycle when none is live, and `open_decisions` is every open decision on the mandate plus a checkpoint request that is still open on another task. `open_requests` remains the open `resident_authority` grants. Both HTTP reads also move the checkpoint comment time: `orbit.resident.show` and `orbit resident show --json` keep it top-level as `latest_checkpoint_at`, while the GET reads put it at `latest_checkpoint.at` (the persisted time of the latest checkpoint comment, not the cycle id's minute) and drop the top-level field. With no checkpoint, `latest_checkpoint` is null and has no `at`; the parsed `latest_checkpoint` record is otherwise unchanged ([checkpoint contract](specs/checkpoint-contract.md#implemented-write-and-read-boundary)). An answer whose risk tier is `irreversible` confirms the chosen label and its consequence before `POST /api/decisions/{id}/answer`; cancelling sends no request. Other answers, including a `resident_authority` grant, still post on click.

The dashboard runs the tools with its own session envelope (Agent, plus Operator when served
`--operator`), never the terminal it was started from. So the tools' own authority rules apply
unchanged.

The dock lists each configured seat first: the workspace name, a status pill, the crew, and under that either the live shift's state and next wake or the reason the seat is empty. Mandates with no seat stay as one compact card per live resident: its one-line ellipsised goal, status pill, task id, crew, deadline, next wake, last checkpoint time, and its warning line when present. Those ended mandates stay behind the `Ended (N)` disclosure and collapse to one row each (goal, `ended`, task id, and when it stopped). Each card has a `Details` button that opens a wide native modal `<dialog>` (`#resident-detail-dialog`) holding the full mandate state — Status (the full-status grid, status line, open requests and controls), Current authority (effective rights, workspaces, effect, and the widen/narrow form), Latest checkpoint (actions, decisions, requests, and notes), and History (exit criteria and authority history) — with all existing controls and gating unchanged. Opening a filled seat opens that shift's dialog and adds the seat's recent handoff checkpoints (shifts on the seat that are ended, or handed off to `review`, whose latest checkpoint outcome is `handoff`). A handed-off shift on a configured seat appears only in that seat's history, never as a live card or in the `No seat` list. An empty seat opens `#tasks/residents/seat:<workspace>` with the empty reason and those handoffs, and no shift controls. A saved copy of that empty-seat link, opened after the seat has filled, is rewritten in place to the live shift's `#tasks/residents/<task-id>` (including when that shift is already cached), so Back, Forward and the copied link stay on the shift the dialog shows. Opening a resident's details sets `#tasks/residents/<task-id>` so reload, Back/Forward and pasted links reopen that dialog; closing via `Esc` or the `esc` close button returns to `#tasks/residents` and restores focus to the card's `Details` button, and following a task link inside the dialog closes it and navigates. Background refreshes keep an open dialog open, preserve each `detailsPanel` disclosure's open state, and keep its scroll position. Both the details dialog and the start flow (`#resident-start-dialog`) fill the viewport at phone widths. Legacy `#operations/residents` links normalize in place to `#tasks/residents`. The tab counts live mandates (non-ended, excluding a handed-off shift on a configured seat), omitting the count at zero.

The start flow offers the assessed complexity tiers `low`, `medium`, `hard` and `xhard`;
the API validates the submitted tier. Repeating a widening whose rights and workspaces are
already held reports unchanged authority and records no grant request. Applied widening is
reported as an answered request; a combined deadline change reports its separate outcome,
including a refused narrowing after an applied or unchanged widening.

**Takeover.** `takeover` sets the resident to `taken_over`: no fires until `release`. The interactive
session works in the same assignment task and comments as usual. On `release`, the next cycle reads
those comments as new non-resident comments and resumes from them; a takeover needs no export or
import.

**Role-scoped MCP surfaces.** Each session serves only its role's surface, through an MCP role
rather than one more add-on toolset ([federated-mcp specs/mcp-roles.md](../federated-mcp/specs/mcp-roles.md),
[ORB-21263]). Every tool belongs to one capability toolset, and `orbit mcp serve --role <role>` (or the
global `machine.mcp.role`) serves the role's toolsets; `--toolset` adds to it. A role grants no
authority: `--operator` still decides operator capability. Today `--role manager` serves task and run
reads, decisions, notices and search, and `--role resident` adds task writes and dispatch for the
bounded cycle. Both also serve the `resident` toolset, which [ORB-21242] introduced with
`orbit.resident.grant`, `show` and `list`; [ORB-21245] added relay and control for the manager, and
later slices the resident's own checkpoints for the cycle. Without a role a server serves
the core profile (`core` plus `tasks-read`, `tasks-write`, and `search`); `--toolset` adds to it. Daniel (2026-11-02): "mcp surfaces are getting too large lately."

## 7. Notices

Fleet notices ([ORB-21207]) are quoted into every managed agent's brief, which includes a resident
cycle. The resident design adds rules on top; the notice record and poster classes are unchanged.

- **Who posts.** Both, under the existing poster classes. The manager posts as `orchestrator` (or as
  `operator` when the session holds operator authority): `maintenance` and `global` notices, and the
  human's broadcasts. A resident cycle is a run-bound session, so it posts as `agent`: one live
  `info` status-line notice per mandate (excluded from the `max_open_per_resident` blocker cap [ORB-25095],
  [ORB-27591]), and `workspace`-scope `incident` or `info` notices, about what it observed, with a
  linked task or evidence, for at most 24 hours ([notice-authority](../fleet-notices/specs/notice-authority.md)).
  That is enough for "the review gate refuses every candidate, fix ORB-N in flight", and keeps
  residents from broadcasting fleet-wide instructions. No new poster class.
- **Reacting to a maintenance notice.** While a `maintenance` notice is open in a covered workspace,
  or a global one, `resident_observe` narrows the cycle's grant to observe-only: no dispatch,
  promote, merge or plugin upgrade. The cycle still checkpoints, comments and escalates. The notice's
  close is a wake event, so the resident resumes on the next tick after it. A notice can narrow a
  resident; it can never widen one ([4_decisions.md](./4_decisions.md#narrowing-is-free-widening-needs-the-human)).
  This is the resident's own policy reading notice data. Notices still never hold the leaf drain in
  v1.
- **Orbit binary update (polaris RB-15).** The operator or manager posts a global maintenance notice
  before the lockstep deploy. Residents go observe-only and stop starting work, but leaf runs already
  in flight are not cancelled. Because a resident has no process, the first cycle after the notice
  closes runs under the new binary with no restart step. A cycle that is live when its binary is
  replaced finishes on the old process and checkpoints. The next one, if it is a recovery cycle,
  reads that checkpoint under the new binary's schema, so the checkpoint record follows the
  state-compatibility rules (additive fields, versioned schema).
- **Notices as wake events.** An incident or maintenance notice opened or cleared in scope wakes the
  resident ([§5.1](#51-slice-3-as-implemented)).
  An `incident` notice about a watched task's failure is the usual reason for an early cycle. An
  open `warn` notice from another author in scope wakes the same way, and the resident's own
  notices do not.

## 8. Escalation

The note's rule is: ask when `P(wrong branch) × remaining rework > question cost + delay`. Nobody
can compute those terms, so the design uses two layers: fixed classes that always escalate, and a
rubric for the rest.

### 8.1 Classes that always escalate

| Class | Examples |
|---|---|
| Product scope | Dropping, adding or reshaping a deliverable; changing acceptance criteria the human wrote |
| Architecture | A new crate dependency, a new persisted record, a public contract change, an ADR-level choice |
| Security | Anything touching auth, sandboxing, secrets, a `security` finding's disposition |
| Material cost | Raising concurrency or crew tier beyond the mandate, a spend the workspace's cost policy marks material |
| Irreversible | Force pushes, deleting branches or records, releases, tags, publishing |
| Authority | Any action outside the grant, including one a relay seems to authorise |
| Cross-mandate conflict | Two mandates want the same files or contradict each other |
| Human-reserved | A merge or approval the workspace reserves for the human, even when `merge` is granted |

These map onto the decision record's existing per-option `risk_tier`: `irreversible`, `authority`
and `spend` always escalate, and `routine` and `reversible` go through the rubric.

### 8.2 The rubric for the rest

For a decision outside those classes the resident estimates, in its checkpoint:

- **P(wrong)**, as a bucket (low, medium, high), raised one step when there is no precedent (no
  matching decision in the [workspace decision corpus](../../agents/corpus/INDEX.md))
  and when this category has a recorded reversal in the window ([§9](#9-metrics-that-gate-widening)).
- **Remaining rework**: how much work follows the choice before anyone would notice it was wrong,
  counted as the leaf tasks it would dispatch or block (from relations) times their complexity
  weights (low 1, medium 2, hard 4, xhard 8).
- **Question cost + delay**: the decision channel's measured median answer time for this workspace,
  plus a fixed attention cost per question (default one leaf-unit), raised when the human's open
  question count is above the daily budget.

Then:

1. A reversible choice with rework ≤ 2 units: **decide**. Record it in the checkpoint as a
   `decisions[]` entry marked `reversible` and continue. The digest lists such decisions for veto.
2. P(wrong) high, or rework > 8 units with no precedent: **escalate**, and keep working on whatever
   the question does not block. A question is non-blocking by default.
3. Otherwise: decide, record, and add it to the digest as a decision awaiting veto.

The thresholds are workspace config (`[resident.escalation]`), not constants in core. The rubric is
an approximation and is tuned by the reversal and escalation metrics, not argued about. If the
reversal rate in a category rises, its P(wrong) rises; if the human answers almost every question
with the recommended option, the residents are over-asking.

### 8.3 How a resident escalates

It composes existing tools. The resident files a human-crew task in the assignment's workspace,
`related_to` the assignment and `blocked_by`-linked from any work it must wait for (and routes any
security/policy choice on a machine-owned repair task onto a related human-crew task [ORB-25507]), and raises a
multiple-choice decision on it with `orbit.decision` action `raise`: two to four options, one recommended,
each with a `risk_tier`. The human's answer completes that task, which unblocks the dependents and
changes the resident's wake digest. Agent-raised requests are already deduplicated and capped per
filer and per workspace, which bounds escalation load. The checkpoint's `requests[]` lists the
questions and the next cycle reads their answers.

## 9. Metrics that gate widening

Widening means going from `1:1:many:many` to `1:many:many:many`: several managers, for example one
per domain. These four measures gate it. All are derived from records that already exist, or from
the checkpoints above, by `orbit resident metrics` ([ORB-21247]); none needs a new store.

| Measure | Definition | Measured from |
|---|---|---|
| Manual interventions per mandate | Distinct human requeues, cancels, status changes, steering comments, stops, takeovers and typed unprompted relays on the assignment or its watched tasks, per mandate and per active mandate-day. Escalation answers, their side effects and authority grants are handled separately. | Task history and eligible local comments with recorded actor and write surface, typed control entries and typed unprompted relays |
| Escalation load on the human | Resident-raised decision requests per mandate-day and per human-day across all mandates; median answer latency; share answered with the recommended option; expired-unanswered count | Decision requests filed by resident runs |
| Reversal rate | Share of resident decisions and actions later undone by a human within 7 days: a promoted task sent back to `proposed` or rejected, a reverted merge, a requeue undone, a relay with `reverses: <decision>`, a vetoed digest decision | Checkpoint `decisions[]` and `actions[]` with action keys, joined to later human writes on the same subject |
| Recovery cost of a crashed cycle | Cycles that ended without an agent checkpoint; time from the dead cycle's start to the next good checkpoint; recovery cycle slot minutes; actions repeated (must be 0: slice 3's action ledger answers a retried completed action); human interventions needed | Cycle leases, `outcome: incomplete` checkpoints, run records, action keys (slice 3, [ORB-21244]) |

**Provider usage.** Checkpoints identify cycle runs whose persisted model invocation counters and model-price-derived costs appear per cycle, split by `progress` and `idle`, and in total across outcomes. Missing counters or prices leave the corresponding total unavailable; native provider input and cache counters are not necessarily disjoint.

**Baseline.** `orbit resident metrics --baseline <assignment>` computes the same measures, where
they are derivable, from an interactive orchestration task's history. The first baseline is
[ORB-21178]. Interventions and escalations are partly derivable from its comments. Reversals and
crash recovery are mostly not: a chat loop that died left no record, which is part of the point.
Measures that cannot be derived report `not_derivable`, never zero.

**As implemented ([ORB-21247], updated in [ORB-25960]).** `orbit resident metrics [--mandate <task>] [--since <window>]
[--baseline <task>]` (tool `orbit.resident.metrics`, read-only; `--since` takes a span such as
`7d`, `24h` or `2w`, or an RFC 3339 instant, default `30d`) reports per mandate and, without
`--mandate`, across mandates with workspace totals; `totals` is absent only for a `--baseline` run
without `--mandate`, which reports the baseline alone. Without `--mandate`, only `resident`-tagged
tasks that carry a `resident/mandate.json` artifact are counted as mandates; tagged tasks without
the mandate artifact are excluded. `--mandate` checks the artifact only (`metrics/measure.rs` explicit
lookup): the named task counts when it carries the artifact, whatever its tags, and it is reported
even when its active span does not overlap the window. Each mandate's active span is bounded by its activation (when
`resident/mandate.json` was attached, or its earliest resident lifecycle event if the artifact was
later edited) and its end (`resident_control` stop, passed mandate `deadline`, or closed/`review`
assignment status), intersected with the report window `[start, now]`; unfiltered reports omit
mandates whose active span does not overlap the window. Interventions, escalations (`raised_at`),
reversals and recovery checkpoints count only inside that active span.

**Intervention attribution and linkage.** The report preserves the recorded actor, surface and
caller alongside the writer label where available. An agent session or job run retains agent
attribution even on an owner surface. A CLI record with a human or unknown actor identifies the
owner CLI channel. The identity of the person or agent behind that account remains uncertain.
Ordinary human-form records without a qualifying surface also have uncertain attribution.
Dashboard writes with a recorded human actor, explicit human stop/takeover records without a
surface and typed unprompted relays contribute to the human count. This classification applies to
reporting only.

`interventions.raw_events` contains the underlying candidate records, and `raw_event_count` is its
length. `count` and `items` represent distinct human interventions. A paired comment has a
`related_event` index into the same `raw_events` array. A shared recorded operation ID can pair a
comment with an action on the same task. Requeue records without an operation ID can pair when
the generated comment and action record the exact same reason, with compatible provenance,
within five seconds. A pair must be unique in both directions. The action represents the
intervention and supplies its timestamp to recovery metrics.

**Rate divisors and escalation states.** `per_mandate_day` divides by **mandate active days**: for
each mandate, its bounded active span within the window rounded up to whole days with a 1-day floor
(`ceil().max(1.0)`), and in `totals`, the sum of active mandate-days across all included mandates
(with a 1-day floor). `per_human_day` divides by **human calendar days**: the length of the report
window (`window.days`, from `--since` to `now`, rounded up to whole days with a 1-day floor) for
both individual mandates and `totals`, because one human operator fields escalations across the
whole calendar window. Only escalations carry a per-human-day rate. A resident-raised escalation is a
decision request named by a checkpoint `requests[]` or a `resident.request` record, or an
agent-raised request on a task related to the assignment. Every counted escalation lands in exactly
one state bucket among `answered`, `open`, `expired_unanswered` and `superseded`
(`answered + open + expired_unanswered + superseded == count`): `superseded` is a request whose
binding stopped matching before an answer arrived, and `expired_unanswered` is one whose expiry
passed while it was still open.
A reversal is counted once per checkpoint decision or completed action: a `resident.answer` with
`reverses` naming the decision id or action key, or a human status write on the action's subject to
`proposed` or `rejected` (or a revert), within 7 days of the checkpoint. Recovery cost counts
`outcome: incomplete` checkpoints, measures to the next non-`incomplete` checkpoint from the dead
cycle's recorded start, sums recovery-cycle time to its checkpoint as slot minutes, and counts a
completed dead-cycle action run again as `ok` (rather than the ledger's `already_done`) as a
repeat. A baseline task with no checkpoints reports reversals and recovery as `not_derivable`.

**References outside the assignment's workspace ([ORB-21642]).** Run the report in the
workspace that owns the mandate or baseline task. Its references (watched and related tasks,
checkpoint action subjects and request tasks) often live in other workspaces: an orchestration
baseline sits in `ws_constellation` while its work sits in the owning repositories' workspaces.
Each reference not in the assignment's workspace is read through its registered owner on the
same machine, read-only, by the same route that resolves cross-workspace dependencies. Its
history counts toward interventions and reversals, and its decision requests count toward
escalations. Its comments are not read: no cross-workspace comment read exists. These
references are listed under `references.foreign`, with the owning workspace and what was and
was not read. A reference that no workspace registered on the machine holds is listed under
`references.unreachable` with a reason (`missing`, `foreign_authority` or `invalid_id`) and
skipped. The rest of the report is still produced, so one foreign id no longer fails the
whole report with `task_not_found`. A standing warn's dedupe key (`resident:<mandate>:warn:<blocker>`)
in the subject of a `warn`, `warn-covered` or `warn-escalation` action names a notice, not a
task, so it is not a reference at all; a `warn-escalation` of a blocked task names that task
and resolves it as usual. Notice actions and `ntc_` subjects are not references either.

**The widening bar** (proposed, decided by the human at the pilot's go/no-go):

- interventions per mandate no worse than the baseline, and falling over the pilot;
- at most 2 resident escalations per mandate-day and at most 8 per human-day;
- a reversal rate at or below 10 % over at least 30 resident decisions;
- every crashed cycle recovered within one heartbeat with zero repeated actions (via the slice 3 action ledger) and no human step.

## 10. Migration and pilot

### 10.1 What changes for the `orchestration-session` skill

The skill lives in constellation, not in Orbit; this section states what the Orbit design implies
for it. The constellation change is the operator's to schedule, after slice 9.

- The `[orchestration]` assignment task stays the system of record. It gains the `resident` tag, a
  mandate artifact and an authority record. The skill's "Authority limits" prose becomes the
  authority record, written through a grant.
- The wake loop in the on-call procedure, together with its self-scheduled wakeups, monitors and ssh
  polls, becomes the resident cycle. What one wake did becomes the resident-cycle procedure Orbit
  ships ([ORB-21250]). Constellation-specific know-how (hosts, RB-15, repo lists) stays in
  constellation's skills, which the resident's crew loads as it does today.
- "Comment every decision" becomes the checkpoint's `decisions[]` plus prose comments for major
  ones. The decision log is the checkpoint stream.
- "Treat every manual intervention as a defect signal" becomes friction records and checkpoint
  actions ([§11](#11-the-manager-digest-and-probes)), so the signal is recorded, not just written.
- The scribe keeps indexing: a resident's major decisions get scribe lines citing the assignment, as
  an interactive session's do.

### 10.2 Interactive orchestration sessions

They stay, as an **override** and as a **probe**, not as the default:

- **Override.** The human, or the manager on the human's behalf, can `takeover` any mandate and run it
  interactively, then `release` it. That covers incidents, delicate releases, and anything the
  resident escalates more than it decides.
- **Probe.** Deliberate interactive runs keep a baseline and catch what no metric shows
  ([§11.2](#112-deliberate-interactive-probes)).
- **Default.** New mandates start as residents once the pilot clears the bar. A session that opens an
  orchestration without a resident is not refused; the skill points it at the manager.

The manager's own session is not orchestration: it holds no loop. Closing it loses nothing.

### 10.3 The pilot

- **Mandate.** The remaining orbit-office scribe v2 slices that [ORB-21178] orchestrates
  interactively today: bounded, mostly leaf delivery, one workspace (ws_orbit-office), and a live
  baseline to compare with.
- **Authority.** `dispatch` and `promote` in ws_orbit-office; no `merge` and no `plugin_upgrade` for
  the first week. `merge` is added through a grant if the reversal rate allows.
- **Exercises.** One deliberately killed cycle, one maintenance notice during the mandate, and one
  takeover and release.
- **Success bar.** The mandate reaches its exit criteria or deadline with no orchestrator chat session
  open, and the human reaches it only through a manager session. The metrics meet the widening bar
  in §9 against the [ORB-21178] baseline. Every exercise is recovered as designed.
- **Owner.** [ORB-21251].

## 11. The manager digest and probes

Daniel (2026-11-02) worried that once orchestrator sessions are abstracted away, the pain a human
felt across sessions would no longer reach anyone. A first answer was an evolution loop: cost events
in every checkpoint, an evolution ledger and a weekly pass that filed proposals. That loop was
removed ([ORB-22844], then [ORB-33314]): the ledger tables, the orbit evolution command, its tools,
the checkpoint `costs[]` field and the weekly pass are gone. A resident now records a refusal or a
capability failure as an ordinary action in its checkpoint, a repeated defect as friction, and a
missing capability in its notes for the manager to raise. The records archived at removal are not
read by Orbit.

### 11.1 The manager digest

`orbit resident digest` is a derived view. It lists residents and their state, one line per seat
handoff in the window, open escalations and reversible decisions awaiting veto. The manager
surfaces it to the human weekly, at the start of a manager session, or on request. Constellation's
session-brief hook can inject it, as it does `orbit attention`.

### 11.2 Deliberate interactive probes

About one mandate in ten, or one a month (whichever comes first), the human runs a mandate
interactively from the start through a takeover, as a hands-on review. A probe is tagged `probe` in
its checkpoints, so `orbit resident metrics` can set the probe's interventions beside residents' on
comparable work. The probe also catches what the metrics cannot see, such as a resident that is
correct but slow, or one that is solving the wrong problem well.

## 12. Placement in the code

Proposals that the slices confirm:

| Concern | Proposed home |
|---|---|
| Mandate, authority and checkpoint shapes | `crates/orbit-types/src/workflow/resident/` |
| `resident_authority` gate | `DecisionGate` in `crates/orbit-types/src/task/decision/request/gates.rs` |
| `resident_due` kind and observation | `StateTriggerKind` in `crates/orbit-types/src/workflow/automation/members.rs`; observation beside the existing rules in `crates/orbit-core/src/app/automation/members/member_host/observation.rs` |
| Grants, control, relay, checkpoint, metrics, digest | `crates/orbit-core/src/app/resident/` |
| Cycle job and activities | a new `resident_cycle_pipeline` job under `crates/orbit-core/assets/jobs/` and `resident_*` activities under `crates/orbit-core/assets/activities/` |
| Seeded routines | `crates/orbit-core/assets/routines/` (disabled) |
| Dashboard Residents view | `crates/orbit-web/src/api/residents.rs` and `crates/orbit-web/assets/dashboard/js/operations-residents.js`; one-action creation in `crates/orbit-core/src/app/resident/create.rs` |
| `resident` toolset, `manager` and `resident` MCP roles | `crates/orbit-types/src/tool/mcp_toolset.rs` |
| `resident_stalled` attention kind | the attention item kinds of [ORB-21168] |
| Skill references | `crates/orbit-core/assets/skills/orbit/references/` |

## 13. Slices

Slices 1–9 have landed (slice 3 as [§5.1](#51-slice-3-as-implemented) describes); slice 10 ([ORB-21251]) was archived on 2026-11-03 without running and is not done. All are in ws_orbit tagged `resident-orchestrator`. Dependencies are
`blocked_by` links inside ws_orbit; cross-workspace links (the [ORB-21178] baseline) are
`related_to`.

| # | Task | Delivers | Blocked by |
|---|---|---|---|
| 1 | [ORB-21242] | Mandate record, operator-only grant, grant requests, narrowing, `resident show/list`, the `resident` toolset | — |
| 2 | [ORB-21243] | `orbit.resident.checkpoint`, request/answer shapes, stale-cycle refusal | 1 |
| 3 | [ORB-21244] | `resident_due`, cycle job, lease, core-assigned action keys and ledger, authority-scoped tools, maintenance and deadline narrowing, the handoff to `review` | 1, 2 |
| 4 | [ORB-21245] | `orbit.resident.control`, `orbit.resident.relay`, `resident` toolset, `resident_stalled` | 1, 2 |
| 5 | [ORB-21246] | Brief reconstruction, continuity adapter | 3 |
| 6 | [ORB-21247] | `orbit resident metrics`, baseline mode | 2, 3 |
| 7 | [ORB-21248] | Cost events, evolution record kind and tools (removed in [ORB-33314]) | 2 |
| 8 | [ORB-21249] | Evolution pass routine, `orbit resident digest` | 6, 7 |
| 9 | [ORB-21250] | Manager and resident-cycle skill references | 4 |
| 10 | [ORB-21251] | Pilot on the scribe v2 mandate and the go/no-go | 3, 4, 6 |

## 14. Concerns & Honest Limitations

- **The authority boundary is only as strong as the tool grant.** A resident with `dispatch` can still
  dispatch the wrong task. The grant bounds the kind of harm, not judgment; reversals measure
  judgment.
- **Operator authority in a manager session.** Slice 1 closes most of this: only a native CLI caller
  with operator capability and no agent, model, orchestrator, MCP-session or managed-run context
  grants directly, so a manager over MCP, even one served `--operator`, always goes through a grant
  request. An agent that shells out to `orbit resident grant` in the operator's own terminal without
  any agent context still resolves as the operator; that is the existing caller model
  ([notice-authority](../fleet-notices/specs/notice-authority.md) records the same limit).
- **The wake digest can miss a relevant change.** Anything outside the watched set (an unrelated task
  that starts touching the same files, say), and any change that keeps a task it acted on in the same
  state class, does not change the wake digest. A heartbeat-only due check with an unchanged watched
  baseline may write an unchanged checkpoint without starting a model cycle, so the heartbeat does
  not guarantee those changes are examined. A shorter heartbeat adds due-check and checkpoint work;
  a longer one delays the next due check. Workspaces can add condition-triggered wakes.
- **The escalation rubric is a heuristic.** Its numbers are guesses until the pilot measures them. The
  fixed classes carry the safety; the rubric only trades question load against rework.
- **Same-owner restriction.** v1 residents cover only workspaces owned by their own host. Cross-owner
  mandates wait for federated writes.
- **More automation on the owner host.** Each active resident's heartbeat can produce a due check.
  When heartbeat is the only due reason and the watched baseline is unchanged, the check can write an
  unchanged checkpoint without starting a model cycle. Ten residents with unchanged watched
  baselines at a 2 h heartbeat can write up to 120 such checkpoints a day; qualifying changes may
  start model cycles subject to the cadence floor. Cycle spend is visible in the metrics.
- **Checkpoint comments grow the assignment's history.** A long mandate accumulates hundreds of
  checkpoints. The brief includes only the latest full checkpoint and four summaries, but the
  dashboard's comment view gets noisy. A collapsed rendering is a dashboard follow-up.

## Task References

- [ORB-21229] — rewrote this design and filed the slices
- [ORB-12488] — removed the epic pipeline and the earlier resident design; its epic-is-a-tag decision stands
- [ORB-21207] — designed fleet notices, which residents read and post under the existing poster classes
- [ORB-21178] — the interactive scribe v2 orchestration that is the pilot's baseline
- [ORB-21168] — `orbit attention` slice 1, which the `resident_stalled` kind joins
- [ORB-21242] — slice 1: mandate record and authority grant
- [ORB-21243] — slice 2: checkpoint contract
- [ORB-21244] — slice 3: resident cycle
- [ORB-21245] — slice 4: manager channel
- [ORB-21246] — slice 5: brief reconstruction and continuity adapter
- [ORB-21247] — slice 6: metrics
- [ORB-21248] — slice 7: cost events and evolution records
- [ORB-21249] — slice 8: evolution pass and digest
- [ORB-21250] — slice 9: skill references
- [ORB-21251] — slice 10: pilot
- [ORB-21263] — MCP roles: the manager and resident surfaces
- [ORB-21649] — the dashboard Residents view and how a dashboard widening is authorized
- [ORB-21642] — fixed `orbit resident metrics --baseline` failing on a baseline task in another workspace
- [ORB-22808] — removed decision assistance and model-answered categories; fixed evolution window and decline-suppression defaults behind deprecation warnings
- [ORB-22844] — removed the evolution pass routine, job and proposal filing; the ledger and manager digest stayed
- [ORB-33314] — removed the orbit evolution command, its tools, the evolution ledger tables and checkpoint `costs[]`; the manager digest stays
- [ORB-25095] — added one live `info` status-line notice per resident and warning notices for operator asks
- [ORB-25105] — wake only on changes the mandate acts on, honour the planned next wake, default the floor to the heartbeat
- [ORB-25254] — let live resident cycles read runtime attention for covered workspaces
- [ORB-25507] — routed resident policy escalations on machine-owned repairs through a related human-crew task
- [ORB-25960] — counted only mandates with a valid `resident/mandate.json` over their active span in `orbit resident metrics`
- [ORB-26169] — required the run's authenticated resident broker for right-gated exemptions on operator-only operations
- [ORB-26833] — let resident cycles update friction records in covered workspaces without a right and without `rehome_to`
- [ORB-27590] — stamped `orbit.workflow` and `orbit.task.recover` in the cycle's nested MCP toolset when holding delivery rights
- [ORB-27591] — excluded the resident's mandatory status-line notice key from the `max_open_per_resident` warning cap
- [ORB-34717] — added the `accept_shortfall` right to complete a landed task held on partly met criteria
- [ORB-34718] — added the `archive_superseded` right to archive a queued task the base branch already resolved
- [ORB-35421] — counted a resident's standing warn and its `escalated` incident as one ask against `max_open_per_resident`

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

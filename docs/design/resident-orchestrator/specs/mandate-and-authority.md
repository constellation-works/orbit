---
type: design
summary: "Spec: the resident mandate artifact, the operator-only authority record, grant requests through a resident_authority decision, and free narrowing"
last_validated: 2026-12-04
title: Spec — Mandate and authority
owner: claude
status: Draft
feature: resident-orchestrator
tags: [resident-orchestrator, spec, security]
related_features: [resident-orchestrator, human-decision-channel, granted-tools]
related_artifacts: [ORB-21229, ORB-21242, ORB-26832, ORB-26833, ORB-26834, ORB-30761, ORB-34717, ORB-34718]
created_date: 2026-11-01
---

# Spec: Mandate and authority

A resident works for exactly one **mandate**: an assignment task tagged `resident` that carries a
`resident/mandate.json` artifact and an **authority** record. The mandate says what to achieve; the
authority says what the resident may do to achieve it. Core computes every cycle's tool grant from
the authority. Only the human widens authority; the human and the manager narrow it, and a model cycle cannot call the grant or control tools.

## Why This Exists

A resident acts while nobody watches. Without a recorded, core-enforced authority, its limits
would be prose in a prompt, and the manager, an agent relaying the human, would be the only thing
standing between a misheard sentence and a merge. Splitting mandate (freely editable) from
authority (human-gated to widen) lets the manager do the clerical work of delegation without
being able to delegate power.

## Mandate artifact

`resident/mandate.json` can be attached with `orbit.task.artifact` action `put`,
`orbit task artifact put`, or `orbit task update --artifact 'resident/mandate.json=<JSON>'`.
Attaching a valid mandate to a resident assignment updates its task crew, including on later
edits. An active mandate moves a proposed or backlog assignment to `in-progress`. When the
workspace's cycle routine is disabled, the attachment still succeeds and the task write's
`warnings` names the routine. Dashboard creation copies the exit criteria to the task and
uses a shortened goal for a blank title. `orbit resident grant` never writes it, except to shorten its `deadline` (see
[Narrowing](#narrowing)). Schema version 1:

```json
{
  "schema": "resident.mandate/v1",
  "goal": "Deliver the remaining scribe v2 slices",
  "exit_criteria": ["Every task tagged scribe-v2 in orbit-office is done or rejected"],
  "deadline": "2026-11-20T00:00:00Z",
  "workspaces": ["orbit-office"],
  "watch": {"tasks": ["ORB-21180"], "tags": ["scribe-v2"]},
  "crew": "opus",
  "cadence": {"heartbeat_minutes": 120},
  "continuity": "prefer",
  "probe": false
}
```

| Field | Rule |
|---|---|
| `goal` | One line; the task description keeps the narrative |
| `exit_criteria` | 1–8 lines; criteria checkable from task state should be phrased that way |
| `deadline` | Optional RFC 3339; past it the resident only hands off |
| `workspaces` | Workspaces the mandate is about; must be a superset of the authority's scope. v1: all owned by the assignment's owner host |
| `watch` | Tasks and tags whose every change wakes the resident, in addition to the state changes of tasks its cycles acted on ([2_design.md §5.1](../2_design.md#51-slice-3-as-implemented)) |
| `crew` | A registered crew; any provider |
| `cadence` | Validated: `heartbeat_minutes` ≥ 5, `floor_minutes` ≥ 5, `heartbeat_minutes` ≥ `floor_minutes`. `floor_minutes` is optional, defaulting to `heartbeat_minutes` (set lower only when the operator asks for faster reaction). The host's clock cadence is not part of validation: the cycle routine's clock checks the floor at each tick, so a floor shorter than the tick interval takes effect at the next tick (a 5-minute floor on a 10-minute clock gives a 10-minute gap). `sweep_minutes` is optional and must be ≥ `floor_minutes`: with no model cycle started for that long the mandate is due with reason `sweep` and a model starts even when nothing changed, except that a sweep due with the heartbeat can record `unchanged` only when the watched baseline is unchanged and a complete qualifying attention read matches the last complete read, with all other skip guards clear. A failed, degraded, truncated or unresolved-workspace read starts a model cycle and leaves the last complete digest as the baseline until a complete read is available (unset: no sweep) |
| `continuity` | `prefer` (resume a provider conversation when the adapter can) or `off` |
| `probe` | `true` while the mandate is run interactively as a probe |

Editing the mandate is an ordinary task write and is not gated. The scope lives in the authority
record, so a mandate edit cannot widen it. An edit that drops a workspace the authority still covers
is not refused at the artifact write (slice 1): the **effective authority** is the authority's
rights over the workspaces both records cover, so the dropped workspace leaves the effective scope
at once, and `orbit resident show` reports both records beside the effective one.

A non-ended mandate is not due (`orbit resident show` state `invalid`, with the reason) when the
task is not tagged `resident`, the artifact is missing or fails validation, its `crew` is not a
configured crew, or its control history is unreadable. Adding the `resident` tag without a valid
`resident/mandate.json` warns on task writes, and `orbit.resident.list` and dashboard cards omit
those tasks [ORB-27745]. Its other states are `active`, `paused`, `taken_over`,
`handed_off` (the assignment is in `review`) and `ended` (the assignment is done, archived or
rejected, or the mandate was stopped). An ended or invalid mandate's effective authority is empty.

## Authority record

Stored in the assignment task's history: every change appends one `resident_authority_changed`
entry whose note carries the change and the resulting `rights` and `workspaces`, and only core
writes them, under the task write lock. The record is the fold of those entries; its `revision` is
their count, which the grant request binds to. No separate store or schema migration is needed, and
the history is already the task's append-only audit trail. Folded, it reads:

```json
{
  "schema": "resident.authority/v1",
  "revision": 1,
  "rights": ["dispatch", "promote"],
  "workspaces": ["orbit-office"],
  "granted": [
    {"revision": 1, "at": "2026-11-02T10:00:00Z", "by": "human:daniel", "via": "decision:DR-…", "added": ["dispatch", "promote"], "workspaces_added": ["orbit-office"], "quote": "you may dispatch and promote in orbit-office, not merge", "relay": {"by": "claude", "crew": "opus", "model": "claude", "session_id": "…"}}
  ],
  "narrowed": []
}
```

Rights include `dispatch`, `promote`, `merge`, `plugin_upgrade`, `refresh`,
`recover`, `promote_held`, `answer_triage`, `jobs`, `config`, `auto_task`, `accept_shortfall` and
`archive_superseded`. Unknown rights are refused. A right is stored by name in the authority record, so a binary older
than the right reads a mandate that holds it as an unknown right and refuses it; adding a right is
additive, not a breaking change, and a mandate without it reads the same on either binary.
Releases, tags, publishing, host changes and secrets are not rights; they are not grantable to a
resident in v1. The `config` right still parses in older authority records but grants nothing and
reaches no tool. On the live home-broker route, a direct `orbit.config.set` call with an explicit
workspace outside the mandate is refused as `resident_scope_refused`; a covered or omitted
workspace selector reaches the act route and is refused as `resident_act_route`.

### Rights → tools

| Right | Tools the cycle may call (writes in the mandate's own workspace unless specified) |
|---|---|
| none | read tools, `orbit.attention` runtime reads in covered workspaces [ORB-25254], `orbit.workflow` action `auto` with `mode: "status"` (drain readiness read [ORB-26832]); `orbit.task.add` filed `proposed` (or with no status); `orbit.task.update` without a status (edits, comments); `orbit.task.artifact` action `put`; `orbit.friction` action `add` (own workspace only) and `update` (without `rehome_to` or `move`, in any covered workspace [ORB-26833]); `orbit.decision` action `raise`; `orbit.notice.post`; `orbit.notice.close` for notices posted by the mandate's own cycles in its own workspace; and `orbit.resident.checkpoint`, including the `handoff` outcome that has finalize move the assignment to `review` |
| `dispatch` | `orbit.run.ship`, `orbit.task.recover` action `requeue`/`repilot`, drain pull and claim bind/settle, `orbit.task.update` to `in-progress` |
| `promote` | `orbit.task.update` to `backlog` for ordinary proposals and other backlog moves, `orbit.task.add` filed `backlog` |
| `promote_held` | `orbit.task.update` to `backlog` for eligible `no-auto-approve` proposals with a current clean pilot; never one with a tag `workflow.approval_hold_tags` lists |
| `merge` | `orbit.workflow` action `land`, `orbit.task.update` to `done` (refused while the task has an open pull request, and for a `review` task held on its implementer's unmet-criteria report: see `accept_shortfall`) |
| `accept_shortfall` | `orbit.task.update` to `done` with an `accept_shortfall` entry per held criterion, for a landed `review` task held on partly met criteria [ORB-34717] (see [Accepting a shortfall](#accepting-a-shortfall)); no other tool |
| `archive_superseded` | `orbit.task.update` to `archived` with `archive_superseded` naming the superseding commit on the base branch or `done` task and the reason as `note`, for a `proposed`, `backlog` or `blocked` task the base branch already resolved [ORB-34718] (see [Archiving superseded work](#archiving-superseded-work)); no other tool. A cycle without it is refused any move to `archived` |
| `plugin_upgrade` | none yet: no builtin tool installs or upgrades a plugin |
| `refresh` | `orbit.workflow` action `refresh` [ORB-26834] (conflict-free base-branch merge commit into a held or review delivery pull request head, starting its required checks; lands nothing) |
| `answer_triage` | brokered `orbit.decision.answer` for a block-triage request final recovery raised with no human action, whose request risk tier (the highest risk across offered answers) and recommended answer risk are `routine` or `reversible`, and whose recommended answer does not archive, reject or land the task; answer only with `recommended`. A non-recommended archive option is reversible and does not block `answer_triage` or `resume_delivery`; a higher-risk offered answer raises the request risk tier and still blocks both. The answer's writer is the run's agent identity and its provenance is `resident <action key>`, so it never reads as a human's or enters the decision corpus. |
| `recover` | `orbit.task.recover` action `resume_delivery` [ORB-26835] (starts a review-only recovery leaf for a preserved candidate, or continues an unchanged PR completion after a verified GitHub core quota reset); `orbit.drain.claims` (the owner's claim inspection, read in covered workspaces) and `orbit.task.recover` action `recover_claim` for an abandoned claim in the mandate's own workspace (see [Claim recovery](#claim-recovery)) [ORB-30761] |
| `jobs` | In a covered workspace on the owner host, use `orbit.pipeline.invoke` to submit a directly runnable catalog job (other than `store_gc_pipeline`), or `orbit.pipeline.cancel` with `run_id` and `confirm: true` to cancel a run. Resident cycle and drain jobs are reserved. A direct `orbit.pipeline.invoke` of `store_gc_pipeline` from a live cycle is refused (`capability_denied` without `jobs`; `resident_act_route` on the home broker once earlier checks pass); raise it as an `orbit` act instead. |
| `auto_task` | The `auto_task` right is retired: it still parses in older authority records but grants nothing and reaches no tool. A resident cycle does not call `orbit.auto_task.add` or `orbit.auto_task.update` itself. On the live home-broker route, an explicit workspace outside the mandate is refused as `resident_scope_refused`; a covered or omitted selector reaches the act route and is refused as `resident_act_route`. The cycle raises the definition write as an `orbit` act instead. Orbit runs the approved call itself, so the resident does not repeat it. Neither operation mints a task. |
| `config` | The `config` right is retired: it still parses in older authority records but grants nothing and reaches no tool. On the live home-broker route, an explicit workspace outside the mandate is refused as `resident_scope_refused`; a covered or omitted selector reaches the act route and is refused as `resident_act_route`. To request a configuration write, the cycle raises it as an `orbit` act through `orbit.decision` action `raise`; the raise needs no right, and Orbit runs the approved call itself. |

A held proposal must be a bug, refactor or chore with a current pilot
assessment free of holds and warnings. The `breaking-change`, `design` and
`no-drain` tags exclude it. A resident cannot remove the opt-out or take
the proposal directly to `in-progress`. The approval and its comment
commit together, with the pilot assessment ID and the action key that
identifies the cycle grant.

The mapping lives in core's tool host beside the dispatch table (`resident_guard`) [ORB-21244], and core's cycle
guard applies it to every builtin tool call a `resident_cycle_pipeline` run makes; the run is
identified from the trusted managed-run binding, never from input, and exercising a resident right on an operator-only operation requires the run's authenticated resident broker [ORB-26169]. Reads always pass. A write
without this run's live cycle is refused as `resident_cycle_stale`; a right-gated write without the
right as `resident_right_refused` (naming the observe-only cause when a maintenance notice or a
passed deadline emptied the rights); a `workspace` or `workspaces` input that resolves outside the
granted workspaces and the assignment's own as `resident_scope_refused`; and any other write as
`resident_tool_refused`. The current deadline is checked on every right-gated write, including for
an already admitted cycle; a checkpoint remains available for handoff. `orbit.task.lint` without `restore_pruned` is a read. With
`restore_pruned: true`, both named-task restoration and the no-id sweep are refused: no resident
right grants context maintenance. This applies to the native `orbit task lint --restore-pruned`
route too; MCP and `orbit tool run` do not expose lint. Outside a resident cycle, operator
restoration is unchanged. Other refused writes include `orbit.task.update` with `approve` or `force`, other status
targets, `orbit.friction` action `update` carrying `rehome_to` or `move` (whatever rights are granted: moving a friction between workspaces stays with the operator and the curation pass), `orbit.resident.grant`, decision answers other than brokered triage and leader-reader answers and administration,
`orbit.command.exec`, desktop writes and every write on another noun. Operator-only tools stay
operator-only, because their capability check runs before the guard, so `orbit.run.auto`/`resume`,
drain control actions (`orbit.workflow` action `auto` with `mode: "start"`/`"stop"`/`"resize"`) and recovery actions outside the rights described here are refused as `capability_denied`
even with the right. One observation half is admitted on its own read path: a live `resident_cycle_pipeline` run may call `orbit.workflow` action `auto` with `mode: "status"` (`orbit.workflow.auto` action `status`) in its covered workspaces, with or without any granted right, returning `controls_authorized: false`. Naming a workspace outside the mandate's authority is refused as `resident_scope_refused`; drain control actions from a cycle and `status` reads from any caller outside a live resident cycle keep the operator requirement (`capability_denied`). See
[Live resident cycles read drain status without operator capability](../4_decisions.md#live-resident-cycles-read-drain-status-without-operator-capability). Three `dispatch` tools are the exception: `orbit.workflow` action `ship`
(`orbit.run.ship` in the table), the tool a resident dispatches with, and `orbit.task.recover` actions
`repilot` (a `proposed` or `backlog` task) and `requeue` (a held, `blocked` delivery). A cycle's run
passes their operator row and managed-run refusal, and the guard decides the live cycle, the right and
the workspace and keys the action on the ledger, exactly as for a ship. The run is a cycle only by its
trusted managed-run binding; a caller outside a resident cycle keeps the operator requirement. See
[Residents re-pilot and requeue under `dispatch`](../4_decisions.md#residents-re-pilot-and-requeue-under-dispatch).
A sandboxed cycle's ship, re-pilot and requeue go through its run's broker, so the leaf's or pilot's
worker starts on the host beside the cycle's read-only sandbox, not inside it, and the requeue writes
the task there. A resident's requeue credits the run's trusted agent identity in the target task's
history entry and comment (`resident requeue: <reason>`), never the host's process actor, so it is
not counted as a human intervention. A sandboxed cycle's `orbit.decision` action `raise` goes through the same broker, because its lock
lies in the `.orbit` that sandbox mounts read-only.

`orbit.workflow` action `land` is how a resident lands a delivery, and passes the operator row and managed-run
refusal the same way. It merges the `review` task's one open delivery pull request at the head whose
required checks it has just read, then settles the task to `done` from that merge. Nothing bypasses the
forge's branch protection. Any refusal, by Orbit or the forge, answers `task_landing_refused` with the
reason, leaves the task in `review`, and records a `refused` row in the action ledger; a merge whose
reply was lost settles on a repeated call without merging again. `orbit.task.update` to `done` answers
`resident_done_pr_open` while a pull request recorded for the task is open, and `resident_lookup_refused`
when the forge cannot say. Both go through the run's broker, because they read the forge with the host's
credentials.

`orbit.workflow` action `refresh` is how a resident holding `refresh` brings a held (`blocked`) or `review` task's one open Orbit delivery pull request up to the tip of its base branch, and passes the operator row and managed-run refusal through the run's broker the same way `land` does. Orbit merges the base branch's tip into the pull request head as one conflict-free merge commit — never rebasing, rewriting or force-pushing, and making no code edits — which starts the required checks on the new head. Any conflict is refused as `task_refresh_refused` naming the conflicting paths and leaving the head unchanged; pull requests owned by a live run or not published by an Orbit delivery are also refused. A head that already includes the base tip is a no-op (`already_up_to_date`). Each call is keyed on the action ledger, and it lands nothing (`merge` still owns landing). A refreshed head keeps the review recorded for the head before the refresh when every commit after the reviewed head is a conflict-free refresh merge of the base branch with no conflict resolution; `land` still requires the required checks to pass on the refreshed head, and any other commit after the reviewed head invalidates the review. See [Refresh merges base into the PR head without re-review](../4_decisions.md#refresh-merges-base-into-the-pr-head-without-re-review).

`orbit.task.recover` action `resume_delivery` goes through the authenticated cycle
broker. It accepts a blocked task and the exact failed or held delivery run, in the
mandate's own workspace or another covered workspace on the same host. It also
accepts a task still in `review` when that stopped run's published pull request
conflicts with its base: the forge must report the conflict on exactly the
authenticated published head. A review task whose pull request does not conflict,
or whose head moved, stays refused. It records
the action key on the home mandate and uses that key for the source-repair
reservation. A blocked task requires a workspace with before-PR or before-landing review;
a conflicting review task is admitted under any policy, including `review.timing = off`,
within the pull request's repair budget.
Security tasks and publications requiring separate operator rework consent stay
with the operator. The recovery leaf adopts the authenticated published candidate
on the current base and makes all source changes the preserved work needs. It
submits that candidate to the normal PR pipeline with `completion: "review"` and
hands off at review. The pipeline runs fresh validation and review where their
normal gates apply; light-delivery exemptions may make either gate not applicable.
A changed head must meet its applicable landing gates and branch protection before
a separate `land` call under `merge`.

A run that already had permission to complete can stop on a host-authenticated GitHub
core quota hold while the task remains in review. After the reset, `resume_delivery`
requires fresh capacity for the same credential, the exact unchanged publication and
settled review, and no open decision. The resumed run reuses the publication and
review checkpoints and applies the usual completion and landing checks.

For source repair, an open decision permits recovery only if it is a `block_triage`
request raised by final recovery, has at least one answer, requires no human action,
and its risk tier (the highest risk across offered answers) and recommended answer
risk are routine or reversible. The recommended answer may not archive, reject or
land the task. A non-recommended archive option is reversible and does not block
`answer_triage` or `resume_delivery`; a higher-risk offered answer raises the
request risk tier and still blocks both. The source-repair action never answers
the request or applies its options. A resident granted `answer_triage` may answer
this qualifying request with its recommended answer. Claim recovery outside [Claim recovery](#claim-recovery), review reset and reconciliation,
handoff retry and revocation, other decision answers, and general source-repair submission and
reconciliation retain operator authority. There is one
attempted recovery per cycle, one resident reservation per task per rolling 24 hours
across all mandates, and a 120-minute shared deadline for the leaf's agent activities.
Ordinary source-repair and review budgets still apply.

### Claim recovery

A cycle holding `recover` reads `orbit.drain.claims` the way it reads drain status: the
capability row is lifted for a live `resident_cycle_pipeline` run in its covered workspaces,
the workspace check is the same, and a cycle without `recover` is refused as
`resident_right_refused`. Any other caller, a finished cycle included, keeps the operator
requirement (`capability_denied`).

`orbit.task.recover` action `recover_claim` is right-gated like `resume_delivery`: a cycle
reaches it only through its run's authenticated broker, which runs it on the host where the
owner's claim journal is written; the guard checks the live cycle, the right and the
workspace and keys the call on the ledger. Core then admits the recovery only when the owner
can show the claim abandoned:

- the claim is `claimed` or `running`, with no unresolved merge intent and no invalidated
  landing (a handed-off or repair-pending claim stays with the operator);
- its reservation has expired on the owner's clock;
- the claiming host reports no live run. A claim executed on this host needs its bound run
  absent from the local job store or terminal (or no bound run). The owner has no route to
  ask another host about its runs, but that host reports a leaf that outlives its
  reservation: a report of the bound run received within 15 minutes is a live run.
  Without one the host counts as unreachable, and the claim must then have recorded no
  event since its reservation expired;
- the target status is `blocked` or `backlog`.

A refusal answers `resident_claim_live` (reservation current, or evidence of a live run)
or `resident_claim_recovery_refused` and changes nothing. The verdict holds for the claim
snapshot it was drawn from: the recovery transaction refuses as `stale_claim` when the claim
recorded any event since that snapshot, even with its phase unchanged, so a remote leaf's
late update keeps the claim. An admitted recovery fences the
attempt in the same store transaction as an operator's, under the replay scope
`resident-recover`. The task's history records the run's agent identity as the actor and
a reason prefixed `resident:<mandate>:<cycle>`, so the mandate and cycle are named on the task as
well as on the mandate's ledger; the response carries the `liveness` evidence it used. The
prefix names the cycle, not the call's own action key, so an identical retry from the same
cycle sends the same reason and replays its receipt; a replay's `liveness` reports the claim's
current state, not the evidence of the first recovery. See
[Recover also frees an abandoned drain claim](../4_decisions.md#recover-also-frees-an-abandoned-drain-claim).

Friction updates and the brokered writes of `recover` (`resume_delivery`) and `jobs`
(`orbit.pipeline.invoke`, `orbit.pipeline.cancel`) may write in another catalog workspace on
the same host. Friction update needs no right and is not brokered; the other three go through
the run's authenticated broker. The `config` and `auto_task` rights are retired and do not
authorize direct `orbit.config.set`, `orbit.auto_task.add` or `orbit.auto_task.update` calls.
A direct call whose input names a workspace outside the mandate is refused as
`resident_scope_refused`; the same call with no workspace or a covered workspace is refused
as `resident_act_route`. The cycle
raises a configuration or auto-task definition write as an `orbit` act, and Orbit runs the
approved call itself. For brokered calls with a covered-workspace target, the guard verifies
the live cycle on the mandate's home workspace, refuses an uncovered target as
`resident_scope_refused` before the target is written, and records its
`resident:<mandate>:<cycle>:<n>` row on the home mandate's action ledger. Every other write
stays in the mandate's own workspace.

### Accepting a shortfall

When an implementer reports a criterion unmet or partial, completion holds the task in `review`
on that report for a person to accept the shortfall. A cycle holding `accept_shortfall` completes
such a task with `orbit.task.update`, `status: "done"` and `accept_shortfall`: one entry per held
criterion, `{"criterion": n, "reason": "…", "follow_up": "<task ID>" | "none", "follow_up_reason": "…"}`.
`follow_up_reason` is required with `none` and refused with a task ID. The right maps to this one
call and adds no tool, since every cycle already reaches `orbit.task.update`. The call goes
through the run's broker like any move to `done`, and is refused as `resident_done_pr_open`
while the task has an open pull request.

Under the task's write lock, core admits the call only when all of these hold, and otherwise
refuses it as `resident_right_refused` naming the failed condition, with nothing written:

- the cycle holds `accept_shortfall` (a cycle without it is refused before the lock);
- the task is in `review`;
- it carries none of `no-auto-approve`, `breaking-change`, `security` and `design`, nor a tag
  `workflow.approval_hold_tags` lists;
- the cycle's grant covers the task's workspace;
- a completion holds it on its implementer's current report: the report is followed by the
  automation's held event, and an unreadable report is not a hold to accept;
- every held criterion is partial: an unmet criterion stays with the operator;
- the entries name each held criterion once, and no other, each with a non-empty reason;
- each follow-up task exists and is not the task itself;
- its latest delivery has landed: a merged commit is recorded in its delivery evidence.

The same update that moves the task to `done` writes a `shortfall_accepted` history entry whose
note holds the cycle's action key (`resident:<mandate>:<cycle>:<n>`), the report's run, the
landed commit and each accepted criterion with its reason and follow-up, and a comment that
lists them. Outside a resident cycle, or with any status but `done`, `accept_shortfall` is
refused as invalid input. A call to `done` without it, under `merge`, is refused while the
task is held on its implementer's report, unmet or partial: moving it would waive those
criteria unrecorded. Waiving a partial criterion this way is the one carve-out from the
operator-only `exception` kind
([decision routing](../../human-decision-channel/specs/decision-routing.md)); see
[A resident may accept a partial shortfall on a landed task](../4_decisions.md#a-resident-may-accept-a-partial-shortfall-on-a-landed-task).

### Archiving superseded work

A queued repair can outlive its reason: another delivery fixes the break it targets while it
waits in backlog, and a drain would spend a run on it. A cycle holding `archive_superseded`
archives such a task with `orbit.task.update`, `status: "archived"`, `archive_superseded` naming
the evidence and `note` giving the reason. The evidence is one string: a revision of 7 to 40
hexadecimal characters names a commit on the workspace's base branch, and anything else names a
`done` task by its ID. The right maps to this
one call and adds no tool, since every cycle already reaches `orbit.task.update`. Rejecting a
task stays outside it: `orbit.task.reject` is refused to every cycle.

Before the lock, a cycle without the right is refused, and so is a task with an open pull request
recorded for it (a forge that cannot answer refuses as `resident_lookup_refused`). Under the
task's write lock, core admits the call only when all of these hold, and otherwise refuses it as
`resident_right_refused` naming the failed condition, with nothing written:

- the call names the evidence, and its `note` is a non-empty, one-line reason of at most 240
  characters;
- the task is `proposed`, `backlog` or `blocked`;
- it carries none of `no-auto-approve`, `breaking-change`, `security` and `design`, nor a tag
  `workflow.approval_hold_tags` lists;
- it carries no hold (a recorded hold or the `no-drain` tag);
- its crew is not a human crew;
- it was not created by a human: its recorded creator is an agent or Orbit automation, and it
  was not filed on an operator's request (`origin: operator_request`). A task with no recorded
  creator stays with the operator;
- the cycle's grant covers the task's workspace;
- no live local run's selection names it, the same ownership that refuses an ordinary status
  change as `run_still_owns_task`;
- a commit resolves in the workspace checkout to a commit that `refs/remotes/origin/<base>` or
  `refs/heads/<base>` contains, for the workspace's base branch; a named task exists, is `done`
  and is not the task itself.

The move to `archived` carries the archive note
``Superseded by commit `<full revision>` on `<base>`: <reason> (resident action <key>)``, or
``Superseded by done task `<ID>`: …``, with the cycle's action key
(`resident:<mandate>:<cycle>:<n>`), so the task's history shows what resolved it, why, and which
cycle acted. Outside a resident cycle, or with any status but `archived`, `archive_superseded` is
refused as invalid input. Archiving a task is `irreversible` and operator-only; this evidenced
archive is the one carve-out
([decision routing §2](../../human-decision-channel/specs/decision-routing.md#2-where-a-kind-comes-from));
see [A resident may archive work the base branch already resolved](../4_decisions.md#a-resident-may-archive-work-the-base-branch-already-resolved).
A binary older than this right refuses a mandate that holds it as an unknown right.

## Widening

`orbit.resident.grant` (CLI `orbit resident grant <task> --add <right>… --add-workspace <ws>… --quote
<text>`):

- **Operator caller.** Applies at once. Recorded with `by` = the human and `via: operator`.
  Operator means the human at a terminal: a native CLI caller holding operator capability with no
  agent, model or orchestrator attribution, no MCP session and no managed-run or agent context.
  Any MCP session, even one served `--operator`, is a relay and takes the next path.
- **Any other caller.** Writes nothing to the authority. It raises one decision request on the
  `resident_authority` gate, bound to the authority's current revision (the stale guard), with:
  - `question`: "Grant <newly effective scope> to the resident for <task>?", naming every newly
    right/workspace combination the stored authority can permit (added rights across all resulting
    stored workspaces, including those currently outside the mandate, plus existing rights in newly
    added workspaces)
  - the `quote`, verbatim (required, at most 2000 characters), and the relaying session (crew,
    model, session id);
  - answers `grant` and `reject`.

  Answering `grant` as the human applies exactly the requested addition with `via: decision:<id>`.
  `reject`, expiry or an intervening authority change supersedes it, and nothing changes. An open
  request for the same addition, authority revision and disclosed scope is reused, not duplicated.
  A persisted request whose question does not disclose the full stored scope cannot be granted;
  reject it and request approval again. The request rides beside other decision
  requests on the task (neither supersedes the other), and precedent and the decision model never
  answer it: both answers are authority-tier.
- Refused: a right outside the enum, a workspace the mandate does not list, a workspace that is
  neither the assignment's own nor registered in this host's workspace catalog (slice 1's stand-in
  for "owned by the assignment's owner host"), a task not tagged `resident` or without a valid
  mandate, any grant on a mandate in `ended` state, and one call that both widens and narrows.

## Narrowing

`orbit.resident.grant --remove <right>… / --drop-workspace <ws>… / --deadline <rfc3339>`,
`orbit.resident.control pause|stop` ([ORB-21245]), and a deadline shortened in the mandate are
narrowing. `--deadline` must be earlier than the current deadline (or set the first one); it
rewrites the mandate's `deadline` in the same update and records the new deadline in `narrowed[]`.
A later deadline is refused there; extend a deadline by editing the mandate. The human and
the manager narrow through these tools, and each narrowing is recorded in `narrowed[]` with its
caller. A model cycle cannot: core refuses `orbit.resident.grant`, relay and control from a
resident cycle ([manager channel](./manager-channel.md)), so a cycle cannot change its own authority or
firing through them.

Removing a right, dropping a workspace, pausing and stopping take effect for cycle execution at the
next cycle boundary. Pause and stop prevent a new cycle from starting. A live cycle keeps its frozen
grant, completes, checkpoints (or receives a synthesized checkpoint from `resident_finalize`), and
exits at the next cycle boundary, within at most one agent budget. A stop then hands the assignment to
`review`.

A shortened deadline does not wait for the boundary. A live cycle's next right-gated write reads the
mandate's current deadline, so once that deadline has passed the write is refused as
`resident_right_refused`, naming the deadline, while the cycle's checkpoint stays available for
handoff.

## Failure modes

| Situation | Behaviour |
|---|---|
| Authority record missing or unreadable | The cycle runs observe-only and the checkpoint reports `authority_unavailable` |
| Mandate artifact missing or invalid | The mandate is not due; `orbit resident show` reports why |
| Authority wider than the mandate's `workspaces` after an edit | The edit is accepted; the effective authority drops the uncovered workspaces |
| Decision channel disabled | Grant requests are still raised and answerable from the dashboard and CLI |

## Agent Signature

Designed by claude (claude-opus-5-5) for [ORB-21229]; built by [ORB-21242].

## Task References

- [ORB-21229] — designed the mandate and authority model
- [ORB-21242] — implements the mandate record, grants, grant requests and narrowing
- [ORB-21244] — the cycle that maps rights to tools
- [ORB-21245] — `orbit.resident.control` and relay
- [ORB-25254] — let live resident cycles read runtime attention for covered workspaces
- [ORB-26169] — required the run's authenticated resident broker for right-gated exemptions on operator-only operations
- [ORB-26832] — admit `orbit.workflow.auto` action `status` (drain readiness read) for live resident cycles in covered workspaces without operator capability
- [ORB-26833] — admit `orbit.friction` action `update` (without `rehome_to` or `move`) in covered workspaces without a granted right
- [ORB-26834] — add the `refresh` right and `orbit.workflow` action `refresh` to merge a base branch tip into a held or review delivery pull request head and re-run required checks without re-review
- [ORB-26835] — add the `recover` right and bounded review-only recovery of a held delivery.
- [ORB-27745] — warned on `resident`-tagged task writes without a valid `resident/mandate.json` and omitted them from `orbit.resident.list`
- [ORB-30761] — let a cycle holding `recover` read `orbit.drain.claims` and recover an expired claim with no live run
- [ORB-34717] — add the `accept_shortfall` right to complete a landed task held in review on partly met criteria
- [ORB-34718] — add the `archive_superseded` right to archive a queued task the base branch already resolved, with recorded evidence
- [ORB-38938] — removed resident consensus and routed `store_gc_pipeline`, `config` and `auto_task` writes through acts

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

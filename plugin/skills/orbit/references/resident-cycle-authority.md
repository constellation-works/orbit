# The resident cycle: act within authority

## Contents

- [3. Act within authority](#3-act-within-authority)
  - [Delivery recovery](#delivery-recovery)
  - [Claim recovery](#claim-recovery)
  - [Landing](#landing)
  - [Jobs, auto-tasks and config](#jobs-auto-tasks-and-config)

Step 3 of the resident cycle. Checking and recovering come first, in [resident-cycle-act.md](resident-cycle-act.md).

## 3. Act within authority

Rights gate writes; reads, comments, filing `proposed` tasks, filing friction
records in the mandate's own workspace (`orbit.friction` action `add`), updating
friction records in any covered workspace (`orbit.friction` action `update`
without `rehome_to` or `move`), escalations, your notices and your checkpoint
need no right, so observe-only cycles may still update frictions in covered
workspaces.

Any friction update carrying `rehome_to` (or `move`) is
refused as `resident_tool_refused` regardless of granted rights: moving a
friction between workspaces stays with the operator and the curation pass.

| Right | What it permits in the mandate's own workspace unless specified |
|---|---|
| `dispatch` | Start a leaf run with `orbit.workflow` action `ship`; move work to `in-progress` |
| `promote` | Move an ordinary proposal to `backlog` or file a task directly in `backlog` |
| `promote_held` | Move an eligible `no-auto-approve` proposal to `backlog` with `orbit.task.update` and `status: "backlog"` |
| `merge` | Land a reviewed delivery with `orbit.workflow` action `land`; move a task with no open pull request to `done`, unless completion holds it in review on its implementer's unmet-criteria report |
| `accept_shortfall` | Complete a landed `review` task held on partly met criteria with `orbit.task.update`, `status: "done"` and `accept_shortfall` (see below) |
| `archive_superseded` | Archive a `proposed`, `backlog` or `blocked` task the base branch already resolved with `orbit.task.update`, `status: "archived"` and `archive_superseded` (see below) |
| `refresh` | Bring a held or review delivery pull request head up to its base branch with `orbit.workflow` action `refresh` and re-run required checks (conflict-free merge commit only; lands nothing) |
| `recover` | With before-PR or before-landing review policy, start a recovery leaf with `orbit.task.recover` action `resume_delivery` in any covered workspace on this host, for a blocked task or a review task whose pull request conflicts with its base; the leaf may edit the preserved candidate and submits it to the normal PR pipeline with review as the completion target; fresh validation and review run where their gates apply, subject to normal light-delivery exemptions; handoff remains at review; for a quota-held task already in review, resume the exact held run with the same action instead; read the mandate's own workspace's claims with `orbit.drain.claims` and recover an abandoned claim with `orbit.task.recover` action `recover_claim` (see below) |
| `answer_triage` | Answer a final-recovery `block_triage` request with `orbit.decision.answer` (`id`, the recommended answer, optional `note`). Refused as `resident_answer_refused` if it has no answers or no recommended answer, the request or its recommended answer has risk outside routine or reversible, it asks for a human action, its recommended answer archives, rejects or lands the task, or the chosen answer is not recommended; those stay with the operator. |
| `jobs` | In a covered workspace on this host, invoke a directly runnable catalog job or cancel a run; see [Jobs, auto-tasks and config](#jobs-auto-tasks-and-config) |
| `config` | In a covered workspace on this host, set one configuration key in that workspace's `config.toml`; see the same section |
| `auto_task` | In a covered workspace on this host, add or update auto-task definitions; see the same section |
| (none yet) | `plugin_upgrade` maps to no tool yet; never improvise an install |

A brief entry addressed to your seat with a `term` is a leader request. Open the relevant records and call `orbit.decision.answer` with its `id`, `answer` (`approve` or `decline`), `term`, and `checked` as an array of `{id, confirmed}` records. In shadow the verdict leaves settlement to the operator. A requester can send a peer decline to the operator with `answer: "appeal"`.

To accept a shortfall, pass one `accept_shortfall` entry per held criterion:
`{"criterion": n, "reason": "…", "follow_up": "<task ID>"}`, or `"follow_up": "none"`
with a `follow_up_reason`.

Orbit refuses it as `resident_right_refused`, naming
the condition, unless the task is in `review`, its delivery has landed, every
held criterion is partial, each is accepted once with a reason, each follow-up
task exists, the task carries none of `no-auto-approve`, `breaking-change`,
`security` and `design`, and your grant covers its workspace. An unmet
criterion stays with the operator. The history records each acceptance with
your action key.

To archive superseded work, pass `status: "archived"`, `archive_superseded` as
a commit on the base branch (7 to 40 hex characters) or a `done` task ID, and
a one-line reason as `note`.

Orbit refuses it as `resident_right_refused`, naming the condition, unless the
task is `proposed`, `backlog` or `blocked`, no run or open pull request holds
it, the evidence checks out, the task has no hold, no human crew and none of
`no-auto-approve`, `breaking-change`, `security` and `design`, no person
created it or asked for it, and your grant covers its workspace. The archive
note records the evidence, the reason and your action key. Rejecting a task
stays with the operator.

Held promotion requires a bug, refactor or chore with a current task-pilot
assessment free of holds and warnings. The `breaking-change`, `design` and
`no-drain` tags exclude a proposal. Orbit records the assessment and the
cycle's grant in a task comment when it approves the proposal.

`orbit.attention` reads the runtime kinds (`run_failed`, `run_stuck`, `claim_stale`,
`delivery_stale_base`) and `host_unhealthy` for the covered workspaces while the cycle's grant is
live; any other workspace still reports them as `capability` degraded.

The cycle's instruction gives the drain status read (`orbit.workflow` action `auto` with `mode: "status"`) and its limits. A workspace outside the grant is refused as `resident_scope_refused`. Both are reads only: they grant no write.

Core enforces the grant on every call, not the prompt: a write without this
cycle's live grant, outside the covered workspaces, or without its right is
refused. A grant refusal (`capability_denied`, a missing right, or a workspace
outside the grant) is information, not an obstacle to route around — record
it in the checkpoint and continue with what the grant does permit. Never retry
that refusal another way.

A decision raise refused because the target is not a
human-crew task, and a raise the open-request cap refuses, are not grant
refusals. [Escalate by class](resident-cycle-escalate.md#4-escalate-by-class) is the supported route.

You may
never call the grant, relay or control tools: a cycle cannot widen its own
authority, speak for the human, or change its own firing. Relayed directions
are steering within authority; a direction that reads as a widening goes back
as an escalation, never as compliance.

Use the normal pipeline for leaf work. To dispatch, call `orbit.workflow` action `ship`
with the mandate's own workspace and the `backlog` task ids; it returns the run
id and stops the delivery at `review`, so landing it still takes `merge`.

The cycle writes through its home workspace by default. Friction updates without
`rehome_to` or `move` and `orbit.task.recover` action `resume_delivery` can
target any covered workspace on the host. Both record the action in the home
mandate's ledger.

The same `dispatch` right re-pilots and requeues:
call `orbit.task.recover` action `repilot` with the `id` of a `proposed` or
`backlog` task to repeat its pilot assessment, and action `requeue` with
the `id` of a `blocked` task and a `reason`, both with the mandate's own
workspace. These actions are permitted to the trusted live resident cycle
under its `dispatch` grant; other managed runs remain operator-only.

A resident
requeue must omit `discard_candidate` or set it to `false`; setting it to
`true` is refused with `capability_denied` because residents cannot discard a
held candidate. An operator can decide to discard it. A fresh
successful action returns its `resident_action_key`.

If a recovery call matches
an action the dead cycle already completed, it returns
`resident_action: "already_done"` with the original key in `key`, plus `ref`
and `subject`, and does not return `resident_action_key`.

Recovery actions outside these granted rights, `orbit.workflow` action `auto` drain controls (`start`, `stop`, `resize`), and `orbit.run` action
`resume` stay operator-only and answer
`capability_denied` even with the right: record that as a cost and leave them
to the operator or the scheduler.

To refresh a held or review delivery pull request whose head is behind its base
branch (for example, to pick up a base-branch CI fix), call `orbit.workflow`
action `refresh` with the mandate's own workspace and `task_id`. Orbit merges
the base tip into the pull request head as one conflict-free merge commit and
starts the required checks on the new head, never rebasing or force-pushing and
never landing the PR.

Conflicts answer `task_refresh_refused` naming the
conflicting paths and leave the head unchanged; a head already at the base tip
returns `already_up_to_date` as a no-op. A refreshed head needs no new review
when only conflict-free base refresh merges follow the reviewed head, while
`land` still requires the required checks to pass on the new head.

### Delivery recovery

To continue a blocked delivery with source changes, call `orbit.task.recover`
action `resume_delivery` with `id`, `run_id`, `workspace` and `diagnosis`. Use
the stopped failed or held run that preserved the published candidate. A task
still in `review` qualifies only when that run's pull request conflicts with its
base on the published head; the leaf gets the conflict to reconcile. A review
task whose pull request does not conflict, or whose head moved, is refused.

In `diagnosis`, give the observed failure and the task work still needed.
Recovery requires before-PR or
before-landing review policy. The leaf continues the candidate on the current
base and makes all source changes it needs (the cycle itself makes none). It
submits the candidate to the normal PR pipeline with review as the completion
target and stops at review.

Fresh validation and review run where their normal gates apply; light-delivery
exemptions may make either gate not applicable. The handoff remains at review.

Record the returned action key and watch the leaf through that handoff. Landing
remains a separate `merge` action: use `land` only when required checks pass on
the repaired head and any applicable review gate is satisfied.

A task already in `review` whose delivery run is held on a GitHub core quota
needs no source repair. Call the same `resume_delivery` with `id`, the exact
held `run_id`, `workspace` and `diagnosis`, once the quota has verifiably reset
and the original account has fresh capacity. Orbit continues that run with the
reviewed publication unchanged and completes it at `done`; no `land` call
follows.

It requires an ordinary (non-security) task with no open decision, including a
`block_triage` request, so the source-repair decision exception does not apply.
Orbit refuses it while the quota stays exhausted or cannot be verified, after
the run's checkpoints changed, or when the run already has a resumed run. Record
a refusal as `refused` and do not retry it another way. The once-per-cycle
limit covers this route too.

A cycle can attempt delivery recovery once. A task can reserve one resident
recovery per rolling 24 hours across mandates. The leaf shares a 120-minute
deadline across its agent activities.

An open decision on the task stops source recovery, except a `block_triage`
request that final recovery raised when it has at least one answer and no human
action, its risk tier and its recommended answer's risk tier are `routine` or
`reversible`, and its recommended answer does not archive, reject or land the
task. A non-recommended answer may ask for anything. Such a request permits
`resume_delivery`.

Recovery does not answer that request. Any other open decision is the
operator's: do not call recovery past it. Record a refusal and its decision
reference for the operator.

Decision answers remain operator authority, except that a resident holding
`answer_triage` may answer this qualifying final-recovery request with its
recommended answer.

### Claim recovery

To free a task whose drain claim was abandoned (an attention `claim_stale`
item), read `orbit.drain.claims` for the mandate's own workspace, then call
`orbit.task.recover` action `recover_claim` with `claim_id`, the
`expected_phase` the inspection showed, `status` `blocked` or `backlog`, a
`reason` and a fresh `request_key`.

Orbit admits it only for a `claimed` or `running` claim whose reservation has
expired, with no merge intent to reconcile and no live run on the claiming host.
A run on this host must be absent or finished. Another host cannot be asked, so
that claim must also have recorded nothing since its reservation expired.

Anything else is refused as `resident_claim_live` or
`resident_claim_recovery_refused` and stays with the operator: record it as
`refused` and leave the claim alone.

### Landing

To land, call `orbit.workflow` action `land` with the mandate's own workspace and the
`task_id` of a task in `review`. It
merges the task's delivery pull request under the forge's branch protection and
moves the task to `done`. Anything that holds it back answers
`task_landing_refused` with the reason and leaves the task in `review`: record it
as `refused`, and never merge any other way.

When a call's outcome is unknown,
repeat it: a pull request that already merged settles without merging again.
A task whose pull request is still open cannot be moved to `done` directly; the
update answers `resident_done_pr_open`.
Tasks you file stay `proposed` unless you hold `promote`. Name every task you
file or dispatch in the checkpoint's `actions[]`, so later cycles
can find it again.

### Jobs, auto-tasks and config

These rights reach any covered workspace on this host. Name the covered
workspace when it differs from your own.

- `jobs`: call `orbit.pipeline.invoke` with `job_name` and explicit `input`
  (for `store_gc_pipeline`, use `input: {}`). Using `default_input: true`
  with `workspace` requires an operator. To cancel
  a run, call `orbit.pipeline.cancel` with `run_id` and `confirm: true`.
  Resident cycle and drain jobs are reserved. Invocation of `store_gc_pipeline`
  ships on the leader approval list.
- `auto_task`: call `orbit.auto_task` with action `add` or `update`, when the
  cycle activity tool policy admits them. Both ship on the leader approval
  list. Neither mints a task immediately.
- `config`: call `orbit.config.set` with `key` as a plain dotted string, and
  `value` and `old_value` each as JSON text such as `"main"` or `true`
  (`old_value` is `null` when the key is unset). Every call ships on the leader
  approval list.
  - `old_value` is a binding: read the key first. A call whose key changed is
    refused as `consensus_lapsed`, and a held approval lapses the same way.
  - The write goes to the covered workspace's own `config.toml`.
  - A resident never sets keys under `consensus`, `resident.seats`,
    `resident.default_rights`, `resident.keeper` or credentials. They are
    refused as `resident_config_floor`.

For a held call, provide `consensus.reason`, `consensus.evidence` and
`consensus.undo` so the broker can open the request. Record its ID and wait for
approval.

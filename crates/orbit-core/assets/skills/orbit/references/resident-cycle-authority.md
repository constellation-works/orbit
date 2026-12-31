# The resident cycle: act within authority

## Contents

- [3. Act within authority](#3-act-within-authority)
  - [Delivery recovery](#delivery-recovery)
  - [Claim recovery](#claim-recovery)
  - [Landing](resident-cycle-authority-operations.md#landing)
  - [Jobs](resident-cycle-authority-operations.md#jobs)
  - [Acts](#acts)

Step 3 of the resident cycle; see [resident-cycle-act.md](resident-cycle-act.md) first.

## 3. Act within authority

Rights gate writes; reads, comments, filing `proposed` tasks, filing friction
records in the mandate's own workspace (`orbit.friction` action `add`), updating
friction records in any covered workspace (`orbit.friction` action `update`
without `rehome_to` or `move`), escalations, your notices and your checkpoint
need no right, so observe-only cycles may still update those frictions.

Any friction update carrying `rehome_to` (or `move`) is
refused as `resident_tool_refused` regardless of granted rights: moving a
friction between workspaces stays with the operator and the curation pass.

| Right | What it permits in the mandate's own workspace unless specified |
|---|---|
| `dispatch` | Start a leaf run with `orbit.workflow` action `ship`; move work to `in-progress` |
| `promote` | Move an ordinary proposal to `backlog` or file a task directly in `backlog` |
| `promote_held` | Move an eligible `no-auto-approve` proposal to `backlog` with `orbit.task.update` and `status: "backlog"`; never one with a tag `workflow.approval_hold_tags` lists (default `security`, `security-review` and `breaking-change`) |
| `merge` | Land a reviewed delivery with `orbit.workflow` action `land`; move a task with no open pull request to `done`, unless completion holds it in review on its implementer's unmet-criteria report |
| `accept_shortfall` | Complete a landed `review` task held on partly met criteria with `orbit.task.update`, `status: "done"` and `accept_shortfall` (see below) |
| `archive_superseded` | Archive a `proposed`, `backlog` or `blocked` task the base branch already resolved with `orbit.task.update`, `status: "archived"` and `archive_superseded` (see below) |
| `refresh` | Bring a held or review delivery pull request head up to its base branch with `orbit.workflow` action `refresh` and re-run required checks (conflict-free merge commit only; lands nothing) |
| `recover` | Start a recovery leaf with `orbit.task.recover` action `resume_delivery` in any covered workspace on this host, for a blocked task (with before-PR or before-landing review policy) or a review task whose pull request conflicts with its base (under any review policy, including `review.timing = off`); the leaf may edit the preserved candidate and submits it to the normal PR pipeline with review as the completion target; fresh validation and review run where their gates apply, subject to normal light-delivery exemptions; handoff remains at review; for a quota-held task already in review, resume the exact held run with the same action instead; recover an abandoned drain claim ([Claim recovery](#claim-recovery)) |
| `answer_triage` | Answer only a final-recovery `block_triage` request's recommended option with `orbit.decision.answer`. Requires no human action, request-wide and recommended-answer risk of `routine` or `reversible`, and a recommended answer that does not archive, reject or land. |
| `jobs` | In a covered workspace on this host, invoke a directly runnable catalog job (other than `store_gc_pipeline`) or cancel a run; see [Jobs](resident-cycle-authority-operations.md#jobs) |
| (none yet) | `plugin_upgrade` maps to no tool yet; never improvise an install |

The `config` and `auto_task` rights still parse but grant nothing; `orbit.decision.answer`
from a resident is only the `answer_triage` answer above.

To accept a shortfall, pass one `accept_shortfall` entry per held criterion:
`{"criterion": n, "reason": "…", "follow_up": "<task ID>"}`, or `"follow_up": "none"`
with a `follow_up_reason`.

Refused as `resident_right_refused` unless in `review`, landed, all held
criteria partial and accepted once with reasons, follow-up tasks exist, none of
`no-auto-approve`/`breaking-change`/`security`/`design` or a
`workflow.approval_hold_tags` tag set, and grant covers
workspace. Unmet criteria stay with the operator; history logs each acceptance
and action key.

When holding `accept_shortfall`, every eligible hold in `brief.shortfall_holds`
must be accepted or deferred in `checkpoint.actions[]` (`kind:
"shortfall-deferral"`, `subject` task id, `ref` reason), or checkpointing
fails as `resident_record_invalid`. Repeated deferrals warn per
[resident-cycle-checkpoint.md](resident-cycle-checkpoint.md).

To archive superseded work, pass `status: "archived"`, `archive_superseded` as
a commit on the base branch (7 to 40 hex characters) or a `done` task ID, and
a one-line reason as `note`.

Refused as `resident_right_refused` unless `proposed`/`backlog`/`blocked`, no
run or open PR holds it, evidence checks out, no hold/human crew/`no-auto-approve`/
`breaking-change`/`security`/`design` or `workflow.approval_hold_tags` tag is set, no person created or requested it,
and grant covers workspace. Note logs evidence, reason, and action key;
rejecting stays with the operator.

Held promotion requires a bug, refactor or chore with a current task-pilot
assessment free of holds and warnings. The `breaking-change`, `design` and
`no-drain` tags exclude a proposal. Orbit records the assessment and the
cycle's grant in a task comment when it approves the proposal.

`orbit.attention` reads the runtime kinds (`run_failed`, `run_stuck`, `claim_stale`,
`delivery_stale_base`) and `host_unhealthy` for the covered workspaces while the cycle's grant is
live; any other workspace still reports them as `capability` degraded.

The cycle's instruction gives the drain status read (`orbit.workflow` action `auto` with `mode: "status"`) and its limits. A workspace outside the grant is refused as `resident_scope_refused`. Both are reads only: they grant no write.

Core enforces the grant on every call: a write without this cycle's live grant,
outside covered workspaces, or without its right is refused. Record grant
refusals (`capability_denied`, missing right, out-of-scope workspace) in the
checkpoint and never retry past the grant.

When escalation is warranted and the denied tool and targets are known, raise
that call as an `orbit` or `script` act on the first `orbit.decision` action
`raise` ([Acts](tool-surface-decisions-acts.md)) rather than asking in plain
text or relaying a command.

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

A resident requeue must omit `discard_candidate` or set it to `false` (`true`
is refused `capability_denied`); raise `orbit.task.recover` (`action: "requeue"`,
`discard_candidate: true`) as an `orbit` act when discarding is warranted. A
fresh action returns `resident_action_key`; a replay of a dead cycle's completed
action returns `resident_action: "already_done"` with `key`, `ref` and `subject`.

Other recovery actions, `orbit.workflow` action `auto` controls (`start`,
`stop`, `resize`), and `orbit.run` action `resume` stay operator-only
(`capability_denied`): record the cost and raise an `orbit` act if operator
action is needed (or leave to the scheduler).

To refresh a held or review PR behind its base branch (e.g., for a base CI fix),
call `orbit.workflow` action `refresh` with the mandate's workspace and
`task_id`. Orbit merges the base tip as one conflict-free commit and starts
required checks without rebasing, force-pushing, or landing.

Conflicts answer `task_refresh_refused` naming conflicting paths; an already
current head returns `already_up_to_date`. Conflict-free base refreshes after
review need no re-review, while `land` still requires passing checks.

### Delivery recovery

To continue a blocked delivery with source changes, call `orbit.task.recover`
action `resume_delivery` with `id`, `run_id`, `workspace` and `diagnosis`. Use
the stopped failed or held run that preserved the published candidate. A task
still in `review` qualifies only when that run's pull request conflicts with its
base on the published head; the leaf gets the conflict to reconcile. A review
task whose pull request does not conflict, or whose head moved, is refused.

In `diagnosis`, give the observed failure and the task work still needed.

A blocked task needs before-PR or before-landing review.

A conflicting `review` task on the authenticated head is admitted with `review.timing = off`; exact-head, conflict, repair-budget checks apply. The leaf continues the candidate on the current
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
action, its request risk tier (the highest risk across all offered answers) and
its recommended answer's risk tier are `routine` or `reversible`, and its
recommended answer does not archive, reject or land the task.

The request risk tier is the highest across offered answers. A non-recommended
archive option is reversible, so it does not by itself block `answer_triage` or
`resume_delivery`; a higher-risk offered answer raises the request risk tier and
still blocks both paths. Such a request permits `resume_delivery`.

Recovery does not answer that request. Any other open decision is the
operator's: do not call recovery past it. Record a refusal and its decision
reference for the operator.

Decision answers remain operator authority, except that a resident holding
`answer_triage` may answer this qualifying final-recovery request with its
recommended answer.

### Claim recovery

Claim recovery needs a live cycle with `recover`; without it, ask the operator
([Escalate by class](resident-cycle-escalate.md#4-escalate-by-class)).

With it, to free a task whose drain claim was abandoned (attention
`claim_stale`), read `orbit.drain.claims` for the mandate's own workspace with
`state: "active"` (or `task_id` for one task), then call
`orbit.task.recover` action `recover_claim` with `claim_id`, the
`expected_phase` the inspection showed, `status` `blocked` or `backlog`, a
`reason` and a fresh `request_key`.

Orbit admits it only for a `claimed` or `running` claim whose reservation has
expired, with no merge intent to reconcile and no live run on the claiming host.
A run on this host must be absent or finished. Another host cannot be asked: it
must not have reported the run alive in the last 15 minutes, and the claim must
have recorded nothing since its reservation expired. A `claim_stale` item with
`detail.run_alive` wakes no cycle for `recover`; inspect the run instead.

Anything else is refused as `resident_claim_live` or
`resident_claim_recovery_refused` and stays with the operator: record it as
`refused` and leave the claim alone.

### Acts

A resident does not change configuration or define auto-tasks itself. On the
live home-broker route, an explicit workspace outside the mandate is refused as
`resident_scope_refused`; a covered or omitted workspace selector reaches the
act route and is refused as `resident_act_route`.

Store GC is separate: a direct `store_gc_pipeline` invocation from a live
cycle that lacks `jobs` is refused as `capability_denied` by the pipeline
capability, because dispatch does not forward that call to the home broker.

When the call is forwarded, it is refused as `resident_act_route` only
after the earlier live home-broker checks pass: the `default_input: true`
floor (`capability_denied`), an uncovered, unknown or ambiguous explicit
`workspace` or an uncovered `workspaces` selector
(`resident_scope_refused`), and, with `workspace` omitted, the deadline
(`resident_right_refused`). Raise the requested operation as an `orbit`
act instead.

- Call `orbit.decision` action `raise` with the call as an act in the
  recommended option's `acts`. The raise needs no right.
  - `orbit.config.set`: `key` as a plain dotted string, and `value` and
    `old_value` each as JSON text such as `"main"` or `true` (`old_value` is
    `null` when the key is unset). Read the key first: if it no longer holds
    `old_value` when the act runs, the write is refused.
  - `orbit.auto_task` action `add` or `update`, with the definition.
  - `orbit.pipeline.invoke` with `job_name` `store_gc_pipeline` and
    `input: {}`.
- Omit `task_id` and Orbit files a holder task. Record the request ID in the
  checkpoint and wait. Under `[acts] machine_approval = "on"` the act council
  releases an auto-task definition at the `acts.orbit` threshold; under `shadow`
  or `off` the operator approves it. A config change and store GC always run on
  the operator's approval. Orbit runs the approved call, so never repeat it.
- The operator also keeps every other `orbit` act, and an auto-task act carrying
  `granted_tools`, `expected_enabled` or `waive_batch`, or doing anything to a
  review Orbit ships except setting `enabled` to `true`.

See [Landing and jobs](resident-cycle-authority-operations.md) for the remaining guidance.

---
title: Resident authority
description: "The rights a resident can hold, how a human widens or narrows them, how to relay a human's words, and what stays with the operator."
reader: "an operator deciding what a resident may do"
question: "what may a resident do, and who decides?"
---

A resident acts only through the rights and workspaces its authority grants, and a human decides every widening. This page lists the rights, says who may change them and how, and covers relaying a human's words to a resident.

Authority is a record apart from the [mandate](/reference/resident-mandates/) that says what the resident works toward. To start and stop a resident, see [Run a resident](/how-to/run-a-resident/).

## Where authority starts

A mandate you file by hand starts with an empty authority: no rights. A human widens it, and anyone who can write the assignment task can narrow it.

A keeper-opened shift of a [standing seat](/reference/resident-mandates/#standing-seats) can instead inherit [`resident.default_rights`](/reference/config/#settable-keys). That key defaults to empty, so a shift opened with that default starts observe-only. Those rights are the shift's starting authority. You can still narrow or widen a keeper-opened shift the same way as any other mandate.

Changing the key affects future shifts. Grant rights on an existing mandate to widen it.

The effective authority is what the resident can act on now: the granted
rights, in the granted workspaces that the mandate also lists. It is empty for
an `ended` or `invalid` mandate.

## Rights

`config` and `auto_task` still parse so older authority records load, but they grant nothing, and `orbit resident show` warns for each. A config change, an auto-task definition and store GC go through [an act](#raise-a-config-auto-task-or-store-gc-act) instead.

Each right is one name. Add it with `--add` as [Widen the authority](#widen-the-authority) shows. Rights with a longer rule link to their own section under [What each right allows](#what-each-right-allows).

| Right | Lets the resident |
|---|---|
| `dispatch` | Start or requeue leaf runs and drains. |
| `promote` | Move an ordinary `proposed` task to `backlog` (held `no-auto-approve` proposals need `promote_held`). |
| `merge` | Land a reviewed pull request. A task held in review on partly met or unmet acceptance criteria needs `accept_shortfall` instead. |
| `plugin_upgrade` | Nothing yet. The right is recognized, but no resident cycle tool installs or upgrades a workspace plugin. |
| `refresh` | Merge the base branch tip into a held or review delivery pull request head (conflict-free) and re-run its required checks. See [Refresh a delivery pull request](#refresh-a-delivery-pull-request). |
| `recover` | Recover delivery work that stopped: a blocked task's preserved delivery, a review task's conflicting pull request, a quota-held run, an abandoned drain claim. See [Recover stopped delivery](#recover-stopped-delivery). |
| `promote_held` | Move eligible `no-auto-approve` proposals to `backlog` after a current pilot with no holds or warnings. See [Approve held proposals](#approve-held-proposals). |
| `answer_triage` | Choose the recommended answer to an eligible final-recovery block-triage request with only routine or reversible options. |
| `jobs` | Invoke a catalog job with `orbit.pipeline.invoke`, or cancel a run with `orbit.pipeline.cancel`, in a covered workspace. Resident cycle and drain jobs stay out of reach. See [Invoke or cancel a job](#invoke-or-cancel-a-job). |
| `accept_shortfall` | Complete a landed task held in review on partly met acceptance criteria, recording a reason and a follow-up for each. See [Complete a task on partly met criteria](#complete-a-task-on-partly-met-criteria). |
| `archive_superseded` | Archive a queued task the base branch already resolved, recording the superseding commit or `done` task and a reason. See [Archive a superseded task](#archive-a-superseded-task). |

## Who may widen or narrow

| Caller | Widen | Narrow |
|---|---|---|
| Operator at a terminal on this host | Applies at once | Applies at once |
| Any other caller, including an agent or MCP session | Raises a request that a human answers | Applies at once |

One call either widens or narrows. Make two calls to do both.

## Widen the authority

As the operator at a terminal on this host:

```bash
orbit resident grant <task id> --add dispatch --add promote --add-workspace orbit
```

`--add` names a right and `--add-workspace` a workspace that the mandate lists
and this host can resolve. Both repeat. Naming only what the authority already
holds gives the outcome `unchanged`.

From any other caller, the call must carry `--quote` with the human's words,
verbatim, up to 2000 characters:

```bash
orbit resident grant <task id> --add merge --quote "Merge reviewed release pull requests in orbit."
```

This changes nothing yet. Orbit raises one `resident_authority` decision
request with the rights and workspaces asked for, the quote and the relaying
session, and the outcome is `requested`. An open request for the same addition,
current authority revision, and full stored-scope disclosure is reused, not
duplicated.

Without `--quote` the call is refused. Do not set `ORBIT_OPERATOR` here: it
applies the widening at once as the operator.

The human answers the request. Agents can list and show requests but not answer
them:

```bash
orbit decision list --gate resident_authority
orbit decision show <request id>
orbit decision answer <request id> grant
```

`grant` adds exactly what was requested; `reject` changes nothing. Any authority
change, even a narrowing, supersedes an open request, which then cannot be
answered: raise a new one. A request left over from an older version may name
only part of the stored scope: answering `grant` is refused and the request
stays open, so answer `reject` and run the same grant again for a fresh request
that discloses the full scope. See [Decision channels](/how-to/decision-channels/).

The dashboard's Residents view widens only when the server runs with
`--operator`, and only with a quote: it raises the same request and answers it
`grant` in one action. Without `--operator` the dashboard cannot widen, narrow,
control or relay, and returns `authorization_denied`.

## Narrow the authority

Narrowing needs no quote and raises no request:

```bash
orbit resident grant <task id> --remove merge
orbit resident grant <task id> --drop-workspace orbit
orbit resident grant <task id> --deadline 2026-12-01T00:00:00Z
```

| Flag | Effect |
|---|---|
| `--remove <right>` | Takes a right away. Repeats. |
| `--drop-workspace <workspace>` | Drops a workspace from the scope. Repeats. |
| `--deadline <instant>` | Sets an earlier deadline, or a first one, and rewrites it in `resident/mandate.json`. To move a deadline later, edit the artifact. |

Removing a workspace from the mandate's `workspaces` drops it from the
effective authority, but the authority record keeps it until you drop it.

## Relay a human's words

```bash
orbit resident relay <task id> --quote "Ship CSV first." \
  --source '{"human":"owner","via":"chat","said_at":"2026-11-02T10:00:00Z"}'
```

`relay` writes one `resident.answer` comment on the assignment, which wakes the
resident on its next due check. The quote is kept verbatim, up to 4000
characters. The reply holds the `task_id`, the `comment` (its 1-based `index`,
`at` and `by`) and the `answer` record.

| Flag | Purpose |
|---|---|
| `--quote` | The human's words. |
| `--source` | Provenance JSON: `human`, `via` (the channel), `said_at` and an optional `session`. Orbit records the relaying session itself. |
| `--request-id` | The resident request or decision request the words answer. A decision request still needs its own answer. |
| `--reverses` | The resident decision this direction undoes. |

A relay never changes authority: input that names rights, workspaces, a status
or any other field is refused, inside `source` too. Also refused are a quote
that would need redaction, such as a secret or a home directory path, and a
relay to an ended mandate.

## Audit history

Each applied change appends a `resident_authority_changed` event to the
assignment's history. The event records its `revision`, `at`, `by`, what changed, and `via`:

- `operator`
- `decision:<request id>`, with the quote and the relaying session
- `narrowing`

`orbit resident show` reports them as `authority.granted` and
`authority.narrowed`. If that history is unreadable or inconsistent, `show`
reports `authority_error` and every change is refused.

## Over MCP

The `resident` MCP role and toolset decide which tools a session lists. They
grant no authority: an MCP session is never the operator for a widening, even
with operator capability. See [MCP integration](/how-to/mcp-integration/#toolsets).

| Tool | Arguments |
|---|---|
| `orbit.resident.grant` | `task_id`, `add`, `workspaces` (`--add-workspace`), `remove`, `drop_workspaces`, `deadline`, `quote` |
| `orbit.resident.relay` | `task_id`, `quote`, `source`, `request_id`, `reverses` |
| `orbit.resident.control` | `task_id` (a mandate task, or a seat name for `pause` and `resume`), `action`, `reason`, `status_request`, `by_session` |
| `orbit.resident.show` | `task_id` (a mandate task or a configured seat name) |
| `orbit.resident.list` | Lists mandates and the selected workspace's configured seat, if present, even when empty. `include_ended` (`--all`) includes assignments in done, archived or rejected status without changing workspace scope. |

The toolset also carries `orbit.resident.checkpoint`,
`orbit.resident.metrics` and `orbit.resident.digest`.

## What a cycle may do with no right

A live cycle may read runtime attention and drain status (`orbit.workflow`
action `auto` with `mode: "status"`) for its own workspace and the workspaces
its grant covers, with or without any granted right. Neither read widens what
it can write, and drain controls (`start`, `stop`, `resize`) remain
operator-only.

Updating friction records (`orbit.friction` action `update`) in covered
workspaces requires no granted right: observe-only cycles may record landing
evidence on or close frictions too. Each write is keyed on the cycle's
action ledger.

Updates for workspaces outside the mandate's authority are
refused as `resident_scope_refused`. Any update carrying `rehome_to` (or
`move`) is refused as `resident_tool_refused` regardless of granted rights.
Moving friction records between workspaces stays with the operator and the
curation pass.

## What each right allows

### Complete a task on partly met criteria

With `accept_shortfall`, a cycle completes a task held in review when its
delivery has landed and every criterion its implementer held it on was partly
met. It passes `status: "done"` and one `accept_shortfall` entry per held
criterion to `orbit.task.update`, each with a reason and a follow-up task or
`none` with a reason.

These stay with the operator:

- A criterion reported unmet.
- A task not landed.
- A task tagged `no-auto-approve`, `breaking-change`, `security` or `design`.
- A task with a tag listed in
  [`workflow.approval_hold_tags`](#configured-hold-tags).
- A task outside the covered workspaces.

The task's history records each acceptance with the cycle's action key. A binary older than this
right refuses a mandate that holds it as an unknown right.

### Archive a superseded task

With `archive_superseded`, a cycle archives a `proposed`, `backlog` or
`blocked` task that work on the base branch already resolved. It passes
`status: "archived"` to `orbit.task.update`, with `archive_superseded` set to a
commit on the workspace's base branch or the ID of a `done` task, and a
one-line reason as `note`.

Orbit checks the commit is on the base branch or the task is
`done`, and records the evidence, the reason and the cycle's action key in the
archive note.

These stay with the operator:

- A task a run owns, or with an open pull request.
- A task with a hold or a human crew.
- A task tagged `no-auto-approve`, `breaking-change`, `security` or `design`.
- A task with a tag listed in
  [`workflow.approval_hold_tags`](#configured-hold-tags).
- A task created by a person or on an operator's request.
- A task outside the covered workspaces.

Rejecting a task is never a resident's. A binary older than this right refuses
a mandate that holds it as an unknown right.

### Approve held proposals

With `promote_held`, a cycle can approve bug, refactor and chore proposals.
The `breaking-change`, `design` and `no-drain` tags exclude a proposal, and so
does a [configured hold tag](#configured-hold-tags). Each approval records the
pilot assessment and resident grant in a task comment.

### Configured hold tags

[`workflow.approval_hold_tags`](/reference/config/) lists tags that keep work
with a person. It defaults to `security`, `security-review` and
`breaking-change`. Whatever rights
a mandate holds, a cycle cannot:

- Approve or start a `proposed` task with a listed tag, or remove the tag.
- Accept a shortfall on a task with a listed tag.
- Archive a task with a listed tag as superseded.

To release a held proposal, a person approves it. The tag can stay.

The list adds to the fixed exclusions above and never replaces them. With `[]`,
shortfall acceptance and superseded archival still exclude `no-auto-approve`,
`breaking-change`, `security` and `design`, and held promotion still excludes
`breaking-change`, `design` and `no-drain`. A resident cannot change the list.

### Refresh a delivery pull request

Refreshing a delivery pull request (`orbit.workflow` action `refresh`, gated by
the `refresh` right) brings a held (`blocked`) or `review` task's open Orbit
delivery pull request up to the tip of its base branch as one conflict-free
merge commit and starts its required checks.

A refresh:

- Never rebases, rewrites or force-pushes, and makes no code edits.
- Refuses conflicts, naming the conflicting paths.
- Refuses pull requests owned by a live run or not published by Orbit.
- Treats a head already at the base tip as a no-op.
- Lands nothing: landing stays `merge`.

A refreshed head keeps its prior review when every commit after
the reviewed head is a conflict-free refresh merge of the base branch, while
`land` still requires the required checks to pass on the refreshed head.

### Recover stopped delivery

The `recover` right covers four cases. Each starts from `orbit.task.recover`.

- A [blocked task](#recover-a-blocked-task) with a preserved delivery.
- A [review task with a conflicting pull request](#recover-a-review-task-with-a-conflicting-pull-request).
- A review task held on a GitHub core quota: see [Resume a delivery held on a quota](/reference/resident-mandates/#resume-a-delivery-held-on-a-quota).
- An [abandoned drain claim](#recover-an-abandoned-drain-claim).

[Limits on recovery](#limits-on-recovery) applies to all of them.

#### Recover a blocked task

For a blocked task, use `orbit.task.recover` with action `resume_delivery`, the
task ID, the failed or held run ID, and a diagnosis. Orbit admits it only when
the review in effect gates merge: `review.timing` is `before_pr` or
`before_landing`, or the task carries `security-state-review`, which adds
review before landing even when `review.timing` is `off`. Orbit verifies the
preserved PR and starts a leaf in the covered workspace. The leaf continues the
candidate on the current base and submits it through the normal PR pipeline
with review as its completion target, so the task hands off at review.

Fresh validation and
review run where their gates apply. Light delivery can make either one not
applicable: `skip-validation` skips validation and `skip-review` skips review,
each only while every task the candidate delivers carries the tag and every
changed path matches [`workflow.light_delivery_paths`](/reference/config/#settable-keys).

Landing is a separate step. Use `land` with the `merge` right once the
repaired head's required checks pass.

#### Recover a review task with a conflicting pull request

A task in `review` whose failed or held delivery run left a published pull
request conflicting with its base can also be repaired, with the same
`resume_delivery` call, the failed or held run ID and a diagnosis. Orbit admits
it only when every condition below holds.

- Review policy gates only the blocked-task route. A task in `review` whose
  pull request conflicts with its base is admitted under any `review.timing`,
  including `off`, when the remaining conditions hold; the exact-head,
  conflict and pull-request repair-budget requirements still apply.
- The task is not tagged `security` or `security-review`.
- The pull request is still the one Orbit published: open, not merged, with
  automatic merge off, on the same head and base branches.
- The forge reports the conflict at exactly the head Orbit recorded for the
  delivery. A different head is refused.
- The pull request conflicts with its base. A pull request that does not
  conflict is refused, because waiting or an ordinary resume still owns it.

A refused admission writes nothing to the delivery task or its pull request. The resident broker still records the
call in the assignment's history, a started entry before the task service runs
and a closing entry after it, whatever the outcome. That entry uses up the
cycle's one recovery attempt, so the same cycle cannot retry a refused call.

Every other review-state stop stays with the operator. The recovery leaf
resolves the conflict on the current base and submits it through the normal
pull-request pipeline with review as its completion target, so the task hands
off at review.

Fresh validation and review run where their gates apply, and the
light-delivery exemptions above apply here too. Handing off at review is not
landing: `land` remains a separate step.

#### Limits on recovery

A cycle can attempt recovery once. A task can reserve one resident recovery
in 24 hours, with up to 120 minutes for the leaf's agent activities.

An open decision allows source recovery only when it is a block-triage request raised
by final recovery, has at least one answer, requires no human action, and its risk
tier (the highest risk across offered answers) and recommended answer's risk are
routine or reversible. The recommended answer may not archive, reject or land the
task. A non-recommended archive option is reversible and does not block
`answer_triage` or `resume_delivery`; a higher-risk offered answer raises the
request risk tier and still blocks both.

With `answer_triage`, a cycle may choose the recommended answer to such a
request; other decision answers stay with the operator.

#### Recover an abandoned drain claim

Claim recovery needs a live cycle with `recover`. A cycle without that right
neither reads `orbit.drain.claims` (it is refused) nor recovers a claim: it asks
the operator.

With `recover`, a cycle also frees a task whose drain claim was abandoned. It
reads `orbit.drain.claims` for the mandate's own workspace with
`state: "active"` (or `task_id` to inspect one task), then calls
`orbit.task.recover` with action `recover_claim`, `claim_id`, the
`expected_phase` it read, `status` `blocked` or `backlog`, a `reason` and a
`request_key`.

Orbit admits it only for a claimed or running attempt whose
reservation has expired, with no merge intent to reconcile and no live run on
the claiming host. A run on this host must be absent or finished. Another
host cannot be asked: it must not have reported the run alive in the last 15
minutes, and the claim must have recorded nothing since its reservation
expired. A `claim_stale` item with `detail.run_alive` wakes no resident cycle
for `recover`; inspect the run instead. Anything else is refused as
`resident_claim_live` or `resident_claim_recovery_refused` and stays with the
operator.

The recovered task's history note starts with the prefix
`resident:<mandate>:<cycle>`, which names the mandate and cycle, followed by the
caller's reason. The call's own action key, `resident:<mandate>:<cycle>:<n>`,
stays on the mandate's ledger and is not written to the task's history.

A retry in the same cycle with identical arguments replays the recorded receipt instead
of recovering again. Reusing the same `request_key` with a different reason is
refused as `mutation_mismatch`.

### Invoke or cancel a job

With `jobs`, a cycle can invoke an eligible catalog job or cancel a run, but
only in a covered workspace. A resident invocation of `orbit.pipeline.invoke`
must pass an explicit `input` object, such as `{}`. The `default_input: true`
form requires operator capability and is not available to resident cycles.
`orbit.pipeline.cancel` takes the `run_id` with `confirm: true`. Both calls are
refused in a replica checkout, where only an operator can cancel a run.

A cycle cannot invoke a resident cycle or drain job, or cancel a run of one.
Resident `orbit.pipeline.invoke` calls also refuse subroutines, disabled jobs,
task-delivery jobs, `act_council_pipeline`, and `workspace_`, `epic_` or `task_`
jobs other than the task pilot, even when the call passes explicit input.

A direct `store_gc_pipeline` invocation from a live cycle that lacks `jobs` is refused as `capability_denied` by the pipeline capability, because dispatch does not forward that call to the home broker. When the call is forwarded, it is refused as `resident_act_route` only after the earlier live home-broker checks pass: the `default_input: true` input floor (`capability_denied`), and an uncovered, unknown or ambiguous `workspace` or `workspaces` selector, refused as `resident_scope_refused`; with `workspace` omitted, the mandate deadline also refuses it as `resident_right_refused` before the act route. See [Raise a config, auto-task or store GC act](#raise-a-config-auto-task-or-store-gc-act).

### Raise a config, auto-task or store GC act

A resident cannot call `orbit.config.set` or `orbit.auto_task` actions `add` or `update` itself. On the live home-broker route, an explicit workspace outside the mandate is refused as `resident_scope_refused`; a covered or omitted workspace selector reaches the act route and is refused as `resident_act_route`. Store GC is separate: a direct `orbit.pipeline.invoke` of `store_gc_pipeline` from a live cycle that lacks `jobs` is refused as `capability_denied` by the pipeline capability, because dispatch does not forward that call to the home broker. When the call is forwarded, it is refused as `resident_act_route` only after the earlier checks pass: the `default_input: true` input floor (`capability_denied`), and an uncovered, unknown or ambiguous `workspace` or `workspaces` selector, refused as `resident_scope_refused`; with `workspace` omitted, the mandate deadline also refuses it as `resident_right_refused` before the act route. No right is needed to raise these requests as acts.

The cycle raises the call with `orbit.decision` action `raise`, as an `orbit` act in the recommended option's `acts`. For `orbit.config.set`, `key` is a plain dotted string, and `value` and `old_value` are each JSON text; `old_value` is `null` when the key is unset. If the key no longer holds `old_value` when the act runs, the write is refused. Orbit files a holder task when `task_id` is omitted.

Under `[acts] machine_approval = "on"`, the act council releases an auto-task definition at the `acts.orbit` threshold (default `single`). Under `shadow` or `off`, the operator approves it. A config change and store GC always run on the operator's approval. Orbit runs the approved call itself, as `act:council` or the operator, so the resident never repeats it.

The operator keeps every other `orbit` act, and an auto-task act that carries `granted_tools`, `expected_enabled` or `waive_batch` or that does anything to a review Orbit ships except set `enabled` to `true`, whatever `[acts]` says. `irreversible` and `spend` decisions also go to the operator.

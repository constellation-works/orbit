---
title: Resident mandates
description: "Start a resident under a mandate, grant and narrow its authority, relay a human's words to it, pause, wake or stop it, and read its digest and metrics."
---

A resident is an orchestrator agent that Orbit wakes in bounded cycles to work
toward a goal. Its mandate is an assignment task tagged `resident` with a
`resident/mandate.json` artifact. Its authority, the rights and workspaces it
may use, is a separate record. A mandate you file by hand starts with an empty
authority: a human widens it, and anyone who can write the assignment task can
narrow it. A keeper-opened shift of a [standing seat](#standing-seats) can
instead inherit [`resident.default_rights`](/reference/config/#settable-keys).
That key defaults to empty, so a shift opened with that default starts
observe-only. Changing the key affects future shifts; grant rights on an
existing mandate to widen it.

## Start a resident

```bash
orbit task add --title "Keep the release branch green" --complexity medium --tag resident
orbit task artifact put <task id> ./mandate.json --path resident/mandate.json
orbit resident grant <task id> --add dispatch --add-workspace orbit
orbit routine enable resident-cycle-<workspace>
orbit resident show <task id>
```

1. Create the assignment and attach the [mandate](#mandate-format).
2. As the operator, [grant](#widen-the-authority) the rights it needs.
3. [Enable the cycle routine](#enable-the-cycle-routine). No cycle starts while
   it is off, and it ships off.
4. Check the state, effective authority and latest checkpoint with `show`.

The dashboard's **Tasks dock > Residents** view does the same in its
[**Start** dialog](/how-to/dashboard/runs/#residents), as up to three
writes: mandate, rights, routine. A refused mandate field creates nothing. If a
later write is refused, the message names the step and what already exists.

## Mandate format

The crew must be a name from your `[crews]` table in
[Configuration](/reference/config/#crews).

```json
{
  "schema": "resident.mandate/v1",
  "goal": "Keep the release branch green and finish each release task.",
  "exit_criteria": [
    "Every task tagged release is done or rejected.",
    "The release summary task has an execution summary."
  ],
  "deadline": "2026-12-15T00:00:00Z",
  "workspaces": ["orbit"],
  "watch": {
    "tasks": [],
    "tags": ["release"]
  },
  "crew": "sol",
  "cadence": {
    "heartbeat_minutes": 60
  },
  "continuity": "prefer"
}
```

| Field | Required | Rule |
|---|---|---|
| `schema` | Yes | Exactly `resident.mandate/v1`. |
| `goal` | Yes | One line, not blank, at most 240 characters. |
| `exit_criteria` | Yes | 1 to 8 entries, each one line of at most 240 characters. |
| `workspaces` | Yes | At least one, unique. The authority's scope stays inside this list. |
| `crew` | Yes | The name of a configured crew. |
| `cadence.heartbeat_minutes` | Yes | An integer of at least 5 and at least `floor_minutes`: the most minutes between heartbeat checks. |
| `cadence.floor_minutes` | No | An integer of at least 5: the fewest minutes between two cycles. Defaults to `heartbeat_minutes`. Set it lower only when the mandate must react to a change faster than its heartbeat. |
| `cadence.sweep_minutes` | No | An integer of at least `floor_minutes`. When no model cycle has started for this long, the mandate is due with reason `sweep` and a model cycle starts even if nothing changed. It is independent of the heartbeat and of changes, and waits for the floor and for no live cycle like any other wake. When a sweep and heartbeat coincide, the model is skipped only if the watched baseline is unchanged, no other wake or skip guard applies, and a complete qualifying attention read matches the last complete read. A failed, degraded, truncated or unresolved-workspace read starts a model cycle even when its visible items appear unchanged; it keeps the last complete digest as the baseline until a complete read is available. A later complete read that matches that baseline can restore the unchanged skip. An unchanged heartbeat check starts no model and does not reset this clock. Unset means no sweep. |
| `deadline` | No | An RFC 3339 instant. When it passes, the mandate ends with reason `deadline`, whether or not the cycle routine runs. The assignment moves to review, except a routine shift of a standing seat (`resident.seats`): that assignment is archived, and its notes, open requests and planned wake carry into the next shift. Review is still required when a blocking request is open, the last checkpoint is `incomplete`, or an operator stops the mandate. |
| `watch` | No | `tasks` (task IDs) and `tags` whose changes wake the resident: any change to these tasks counts. Both default to empty. |
| `continuity` | No | `prefer` (default) resumes the provider conversation when the adapter can. `off` starts every cycle fresh. See [Continuity](#continuity) for when `prefer` rebuilds. |
| `probe` | No | Boolean, default `false`: whether the mandate runs interactively as a probe. |

Unknown keys are refused, also inside `cadence` and `watch`. A mandate that
fails these rules shows as `invalid` and cannot be widened.

### Continuity

Orbit records the provider's own conversation id when a cycle's run ends
successfully, and the mandate's next cycle resumes it: its checkpoint says
`continuity: resumed`. Under `prefer`, a cycle rebuilds its context from the
brief instead when it cannot, and its checkpoint says why in
`continuity_reason`:

| `continuity_reason` | Why the cycle rebuilt |
|---|---|
| `no_saved_conversation` | No earlier cycle left a conversation: the first cycle, or earlier runs that ended in failure, a timeout or a provider that reports no id. |
| `crew_changed` | The saved conversation belongs to another crew than the mandate's now. |
| `provider_cannot_resume` | The crew's provider adapter cannot resume a conversation. |
| `resume_failed` | The provider refused the saved conversation, such as an expired or unknown session. The cycle ran again from the brief. |

`off` never resumes and records no reason.

### When a resident wakes

Besides the tasks in `watch`, a resident watches the tasks its cycles acted
on until they are done, archived or rejected. For one already in that set, a
wake is a change of state class, a pull-request status change, or a decision
request leaving open (answered, superseded or expired). Proposed, backlog and
in-progress are one class, so moves among them, edits and retried runs do not
wake it. Joining the set wakes it only when the task is blocked or in review.
Moving to someday wakes it, and the task stays watched. Any non-info notice
(`warn`, `incident` or `maintenance`) opening or clearing, an answered request
on the assignment, a comment on the assignment and a mandate or authority
change also wake it. Info notices do not wake it.
Notices under a `resident:` key (such as status lines) and notices authored by
the mandate's own assignment task are excluded from wake evaluation so a cycle's
own reports do not trigger immediate re-wakes.

A live cycle may read runtime attention and drain status (`orbit.workflow`
action `auto` with `mode: "status"`) for its own workspace and the workspaces
its grant covers, with or without any granted right. Neither read widens what
it can write, and drain controls (`start`, `stop`, `resize`) remain
operator-only.

Each checkpoint plans the next check in `next_wake.not_before`, clamped between
the cadence floor and heartbeat after the last cycle started. A cycle that
ended `incomplete` has its planned next wake ignored, so the heartbeat is its
planned check. Ignoring that planned wake does not suppress the other wake
reasons: a change, a sweep, a deadline or a control action still wakes the
mandate, subject to the floor and to no live cycle. An unchanged heartbeat
check, alone or with a sweep due in the same check, writes an `unchanged`
checkpoint without starting a model cycle only when the watched baseline is
unchanged and every applicable skip guard passes. A coincident sweep also
requires a complete qualifying attention read whose digest matches the last
complete read. A failed, degraded, truncated or unresolved-workspace read
starts a model cycle even when no new visible item appears, and leaves the last
complete digest in place until a complete read is available. Changed wake
items, open requests, deadlines, a mandate reopened after a handoff, a sweep
due alone and other wake reasons still run a cycle.

## Inspect a mandate

```bash
orbit resident list
orbit resident list --all
orbit resident show <task id>
orbit resident show <seat name>
```

`list` prints each mandate's task ID, seat when the mandate names one, state,
effective rights and workspaces, open grant requests and goal. It also prints
the selected workspace's configured standing seat, if present, even when it is
empty. Mandates whose assignment is done, archived or rejected appear only
with `--all`; this filter affects mandate rows only, not the seat row or
workspace scope. `show` reports
one mandate in full, or one standing seat. A seat name with a live mandate is
that mandate. A seat with none is the empty-seat state below.

| State | Meaning |
|---|---|
| `active` | The mandate is valid and the assignment is open. Marked `(stalled)` when it is [stalled](#stalled-residents). |
| `handed_off` | The assignment is in review. |
| `paused` | `pause` stopped new cycles until `resume`. |
| `taken_over` | A person took the mandate over. No cycle fires until `release`. |
| `ended` | The assignment is done, archived or rejected, or the mandate was stopped. It takes no widening and no relay. |
| `invalid` | The task is not tagged `resident`, or the mandate is missing or invalid. `state_reason` says which. |

`show --json` returns `state`, `state_reason`, `control`, `stalled`,
`stalled_reason`, `mandate`, `effective_authority`, `authority`,
`open_requests`, `latest_checkpoint`, `latest_checkpoint_at` and, while a cycle
is live, `live_cycle`. `latest_checkpoint` is the latest checkpoint's complete
record, unchanged and with no time field, or null. It can be a heartbeat `unchanged` record, which a cycle's brief skips. Its `cycle` names the cycle
the record belongs to, not the time it was written. `latest_checkpoint_at` is that checkpoint comment's write time,
a top-level field, and is null when the mandate has no checkpoint.
`mandate_error` or `authority_error` appears when that record cannot be read.
`list --json` adds each mandate's `seat` when it has one, deadline, authority
revision and `stalled` flag, and a `seats` array with zero or one row for the
selected workspace's configured standing seat. The row is included even when
that seat has no live mandate. `show <seat name> --json` for a seat with no
live mandate has null
`task_id` and null `mandate`. Its `state` is the empty-seat state, and
`state_reason` says why.

## Standing seats

A standing seat is a workspace name in
[`resident.seats`](/reference/config/#settable-keys), mapped to the crew that
works that shift. `orbit resident show` takes that name in place of a mandate
task id. `orbit resident list` includes the selected workspace's seat, if
configured, whether or not a mandate is live.

| Empty-seat state | Meaning |
|---|---|
| `between_shifts` | No live mandate. The keeper is off, waiting for the next shift, or waiting for its next tick. |
| `paused` | The seat is paused. The keeper does not open the next shift. |
| `stopped` | An operator stopped the seat's mandate. The seat stays empty until `resume` names the seat. |
| `fill_failed` | The keeper could not open the shift, and no mandate is live. Attention reports this as `resident_stalled` with `seat_unfilled`, while `resident.keeper.enabled` is on. |

A seat with a live mandate is not empty. `show` returns that mandate, not the
empty-seat object, and the seat's `task_id` is the mandate's ID. Its seat status
is `filled` once the keeper's opening has finished, meaning a keeper success audit
exists for the mandate. That holds even when the seat record lacks the opening
marker, which the keeper writes on a later tick.

While the opening is unfinished, the seat is `fill_failed`, not `filled`. This
covers a shift the keeper attached with no success audit yet, and a shift whose
last keeper fill attempt recorded an error. `show` returns the mandate with a
nested `seat_status` whose `status` is `fill_failed`, whose `stalled` is true
and whose `reason` says why. `list` keeps the task ID on the seat row. With
`resident.keeper.enabled` off, the seat still reports `fill_failed` with the
same task ID, but attention does not raise it. A paused seat reports its live
mandate as `filled` with `seat_status.paused` set, even while the opening is
unfinished.

`pause` and `resume` are the controls that take a seat name. `stop`, `wake`,
`takeover` and `release` still need the mandate's task id. Pausing the seat
stops the keeper from opening the next shift and pauses an active live mandate
on that seat. Stopping the mandate (`stop` on its task id) leaves the seat
empty. Resume it with the seat name, not the ended task:

```bash
orbit resident control <seat name> resume --reason "The next shift can open"
```

That resume lifts the stop. The keeper may open the next shift. It does not
reopen the mandate you stopped.

The shift keeper grants a new shift
[`resident.default_rights`](/reference/config/#settable-keys). The default is
an empty list, so a keeper-opened shift starts observe-only unless an operator
has set rights there. Those rights are the shift's starting authority. A
mandate you file yourself does not inherit them: its authority stays empty
until a human grants rights on that assignment. You can still narrow or widen
a keeper-opened shift the same way as any other mandate.

## Authority

| Right | Lets the resident |
|---|---|
| `dispatch` | Start or requeue leaf runs and drains. |
| `promote` | Move an ordinary `proposed` task to `backlog` (held `no-auto-approve` proposals need `promote_held`). |
| `merge` | Land a reviewed pull request. A task held in review on partly met or unmet acceptance criteria needs `accept_shortfall` instead. |
| `plugin_upgrade` | Nothing yet. The right is recognized, but no resident cycle tool installs or upgrades a workspace plugin. |
| `refresh` | Merge the base branch tip into a held or review delivery pull request head (conflict-free) and re-run its required checks. |
| `recover` | Start a recovery leaf for a blocked task’s preserved delivery, or for a review task whose failed or held delivery run left a published pull request that conflicts with its base. It also resumes a quota-held review task’s original run, reads the workspace's drain claims and recovers an abandoned claim. |
| `promote_held` | Move eligible `no-auto-approve` proposals to `backlog` after a current pilot with no holds or warnings. |
| `answer_triage` | Choose the recommended answer to an eligible final-recovery block-triage request with only routine or reversible options. |
| `jobs` | Invoke a catalog job with `orbit.pipeline.invoke`, or cancel a run with `orbit.pipeline.cancel`, in a covered workspace. Resident cycle and drain jobs stay out of reach. |
| `config` | Set one configuration key in a covered workspace's `config.toml` with `orbit.config.set`: `key` is a plain dotted string, `value` and `old_value` are each JSON text (`old_value` is `null` when the key is unset). Keys under `consensus`, `resident.seats`, `resident.default_rights`, `resident.keeper` and credentials are refused as `resident_config_floor`. |
| `accept_shortfall` | Complete a landed task held in review on partly met acceptance criteria, recording a reason and a follow-up for each. |
| `archive_superseded` | Archive a queued task the base branch already resolved, recording the superseding commit or `done` task and a reason. |
| `auto_task` | Authorize the `orbit.auto_task` actions `add` to create an auto-task definition or `update` to update one in a covered workspace. The cycle activity's tool policy must also admit the call. Both operations default to leader approval. Approval only records the authorization: the resident must then repeat the same call with the same input while the approval is valid (six hours, or less if the requesting shift ends), and that repeat writes the definition. Neither operation mints a task. |

The effective authority is what the resident can act on now: the granted
rights, in the granted workspaces that the mandate also lists. It is empty for
an `ended` or `invalid` mandate. A mandate filed by hand also starts with no
rights. A keeper-opened standing-seat shift starts from
[`resident.default_rights`](/reference/config/#settable-keys), which defaults
to an empty list. Changes to the key apply to future shifts; grant rights on
an existing mandate to widen it.
See [Standing seats](#standing-seats).

With `accept_shortfall`, a cycle completes a task held in review when its
delivery has landed and every criterion its implementer held it on was partly
met. It passes `status: "done"` and one `accept_shortfall` entry per held
criterion to `orbit.task.update`, each with a reason and a follow-up task or
`none` with a reason. A criterion reported unmet, a task not landed, a task
tagged `no-auto-approve`, `breaking-change`, `security` or `design`, and a task
outside the covered workspaces stay with the operator. The task's history
records each acceptance with the cycle's action key. A binary older than this
right refuses a mandate that holds it as an unknown right.

With `archive_superseded`, a cycle archives a `proposed`, `backlog` or
`blocked` task that work on the base branch already resolved. It passes
`status: "archived"` to `orbit.task.update`, with `archive_superseded` set to a
commit on the workspace's base branch or the ID of a `done` task, and a
one-line reason as `note`. Orbit checks the commit is on the base branch or the task is
`done`, and records the evidence, the reason and the cycle's action key in the
archive note. A task a run owns or with an open pull request, a task with a
hold or a human crew, a task tagged `no-auto-approve`, `breaking-change`,
`security` or `design`, a task created by a person or on an operator's
request, and a task outside the covered workspaces stay with the operator.
Rejecting a task is never a resident's. A binary older than this right refuses
a mandate that holds it as an unknown right.

With `promote_held`, a cycle can approve bug, refactor and chore proposals.
The `breaking-change`, `design` and `no-drain` tags exclude a proposal. Each
approval records the pilot assessment and resident grant in a task comment.

Refreshing a delivery pull request (`orbit.workflow` action `refresh`, gated by
the `refresh` right) brings a held (`blocked`) or `review` task's open Orbit
delivery pull request up to the tip of its base branch as one conflict-free
merge commit and starts its required checks. It never rebases, rewrites or
force-pushes, makes no code edits, refuses conflicts (naming the conflicting
paths) as well as pull requests owned by a live run or not published by Orbit,
treats a head already at the base tip as a no-op, and lands nothing (landing
stays `merge`). A refreshed head keeps its prior review when every commit after
the reviewed head is a conflict-free refresh merge of the base branch, while
`land` still requires the required checks to pass on the refreshed head.

For a blocked task, use `orbit.task.recover` with action `resume_delivery`, the
task ID, the failed or held run ID, and a diagnosis. Orbit verifies the
preserved PR and starts a leaf in the covered workspace. The leaf continues the
candidate on the current base and submits it through the normal PR pipeline
with review as its completion target, so the task hands off at review. Fresh
validation and
review run where their gates apply. Light delivery can make either one not
applicable: `skip-validation` skips validation and `skip-review` skips review,
each only while every task the candidate delivers carries the tag and every
changed path matches [`workflow.light_delivery_paths`](/reference/config/#settable-keys).

Landing is a separate step. Use `land` with the `merge` right once the
repaired head's required checks pass.

A task already in `review` whose delivery run is held on a GitHub core quota
needs no source repair. Call `orbit.task.recover` with the same
`resume_delivery` action, the task ID, the exact held run ID and a diagnosis,
once the quota has verifiably reset and the original account has fresh
capacity. Orbit continues that run with the reviewed publication unchanged and
completes it at `done`, so no `land` follows. The task must be ordinary
(not `security`) and have no open decision at all, including a block-triage
request, so the source-repair decision exception does not apply. Orbit refuses
the call while the quota stays exhausted or cannot be verified, after the run's
checkpoints changed, or when the run already has a resumed run. The
once-per-cycle limit covers this route too.

A task in `review` whose failed or held delivery run left a published pull
request conflicting with its base can also be repaired, with the same
`resume_delivery` call, the failed or held run ID and a diagnosis. Orbit admits
it only when every condition below holds. A refused admission writes nothing to
the delivery task or its pull request. The resident broker still records the
call in the assignment's history, a started entry before the task service runs
and a closing entry after it, whatever the outcome. That entry uses up the
cycle's one recovery attempt, so the same cycle cannot retry a refused call.

- The review in effect holds the pull request before it lands. Either
  `review.timing` is `before_pr` or `before_landing`, or the task carries
  `security-state-review`, which adds review before landing even when
  `review.timing` is `off`. Without either, the call is refused.
- The task is not tagged `security` or `security-review`.
- The pull request is still the one Orbit published: open, not merged, with
  automatic merge off, on the same head and base branches.
- The forge reports the conflict at exactly the head Orbit recorded for the
  delivery. A different head is refused.
- The pull request conflicts with its base. A pull request that does not
  conflict is refused, because waiting or an ordinary resume still owns it.

Every other review-state stop stays with the operator. The recovery leaf
resolves the conflict on the current base and submits it through the normal
pull-request pipeline with review as its completion target, so the task hands
off at review. Fresh validation and review run where their gates apply, and the
light-delivery exemptions above apply here too. Handing off at review is not
landing: `land` remains a separate step.

A cycle can attempt recovery once. A task can reserve one resident recovery
in 24 hours, with up to 120 minutes for the leaf's agent activities. An open
decision allows source recovery only when it is a block-triage request raised
by final recovery, has at least one answer, requires no human action, and both
the request and every answer have routine or reversible risk. No answer may
have an archive, reject or land action, even if its risk is reversible.
With `answer_triage`, a cycle may choose the recommended answer to such a
request; other decision answers stay with the operator.

`recover` also frees a task whose drain claim was abandoned. The cycle reads
`orbit.drain.claims` for the mandate's own workspace, then calls
`orbit.task.recover` with action `recover_claim`, `claim_id`, the
`expected_phase` it read, `status` `blocked` or `backlog`, a `reason` and a
`request_key`. Orbit admits it only for a claimed or running attempt whose
reservation has expired, with no merge intent to reconcile and no live run on
the claiming host. A run on this host must be absent or finished. Another
host cannot be asked, so its claim must also have recorded nothing since the
reservation expired. Anything else is refused as `resident_claim_live` or
`resident_claim_recovery_refused` and stays with the operator.

The recovered task's history note starts with the prefix
`resident:<mandate>:<cycle>`, which names the mandate and cycle, followed by the
caller's reason. The call's own action key, `resident:<mandate>:<cycle>:<n>`,
stays on the mandate's ledger and is not written to the task's history. A retry
in the same cycle with identical arguments replays the recorded receipt instead
of recovering again. Reusing the same `request_key` with a different reason is
refused as `mutation_mismatch`.

Updating friction records (`orbit.friction` action `update`) in covered
workspaces requires no granted right — observe-only cycles may record landing
evidence on or close frictions too — and each write is keyed on the cycle's
action ledger. Updates for workspaces outside the mandate's authority are
refused as `resident_scope_refused`, and any update carrying `rehome_to` (or
`move`) is refused as `resident_tool_refused` regardless of granted rights;
moving friction records between workspaces stays with the operator and the
curation pass.

With `jobs`, a cycle can invoke a catalog job or cancel a run, but only in a
covered workspace. `orbit.pipeline.invoke` takes an `input` object, or
`default_input: true` to run the job with its defaults. `orbit.pipeline.cancel`
takes the `run_id` with `confirm: true`. A cycle cannot invoke a resident cycle
or drain job, or cancel a run of one. The default-input form also refuses a
subroutine, a disabled job, a task-delivery job and a `workspace_`, `epic_` or
`task_` job other than the task pilot; those need their ordinary route. Under
the shipped consensus, a `store_gc_pipeline` invocation needs approval first;
see [Decision channels](/how-to/decision-channels/).

| Caller | Widen | Narrow |
|---|---|---|
| Operator at a terminal on this host | Applies at once | Applies at once |
| Any other caller, including an agent or MCP session | Raises a request that a human answers | Applies at once |

One call either widens or narrows. Make two calls to do both.

### Widen the authority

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
session, and the outcome is `requested`. An identical open request is reused.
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
answered: raise a new one. See [Decision channels](/how-to/decision-channels/).

The dashboard's Residents view widens only when the server runs with
`--operator`, and only with a quote: it raises the same request and answers it
`grant` in one action. Without `--operator` the dashboard cannot widen, narrow,
control or relay, and returns `authorization_denied`.

### Narrow the authority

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

### Audit history

Each applied change appends a `resident_authority_changed` event to the
assignment's history, with its `revision`, `at`, `by`, what changed, and `via`:
`operator`, `decision:<request id>` (with the quote and the relaying session)
or `narrowing`. `orbit resident show` reports them as `authority.granted` and
`authority.narrowed`. If that history is unreadable or inconsistent, `show`
reports `authority_error` and every change is refused.

### Over MCP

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

## Enable the cycle routine

Each workspace is seeded with a disabled `resident-cycle-<workspace>` routine.
Until an operator enables it, no mandate in that workspace starts a cycle.

```bash
orbit routine list
orbit routine enable resident-cycle-<workspace>
```

Run it from that workspace's checkout or add `--workspace <workspace>`.
`orbit routine disable` turns it off again. Both are operator-only and audited,
so an agent or MCP session cannot start a resident by itself. In the dashboard,
press **Enable** on the routine under **Automation**; the server must run with
`--operator`.

If cycles still do not start, `orbit routine show resident-cycle-<workspace>`
reports the effective state:

- A host-local pause holds the routine until `orbit routine resume <name>`.
- A replica checkout does not schedule it. Enable it on the machine that owns
  the workspace.

## Relay a human's words

```bash
orbit resident relay <task id> --quote "Ship CSV first." \
  --source '{"human":"daniel","via":"chat","said_at":"2026-11-02T10:00:00Z"}'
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

## Control a resident

```bash
orbit resident control <task id> pause --reason "Holding while the release is cut"
orbit resident control <task id> resume --reason "Release is out"
orbit resident control <seat name> pause --reason "Hold the night shift"
orbit resident control <seat name> resume --reason "The next shift can open"
orbit resident control <task id> wake --status-request --reason "Where does slice 3 stand?"
orbit resident control <task id> takeover --by-session <session> --reason "I'll drive this one"
orbit resident control <task id> release --reason "Back to you"
orbit resident control <task id> stop --reason "Goal dropped"
```

| Action | From | To | Effect |
|---|---|---|---|
| `pause` | `active` | `paused` | No new cycle starts. |
| `resume` | `paused` | `active` | Due on the next tick. |
| `stop` | anything but ended | `ended` | No new cycle starts. Once no cycle is live, the assignment moves to review with a synthesized handoff summary. |
| `wake` | `active` | `active` | Due on the next tick despite the heartbeat, never before the cadence floor. `--status-request` makes the cycle report where the mandate stands even when it is idle. |
| `takeover` | `active`, `paused` | `taken_over` | No cycle fires. Records who took over. |
| `release` | `taken_over` | `active` | Due on the next tick. The cycle reads comments written during the takeover as new. |

`--reason` is required. `pause` and `resume` accept a configured seat name in
place of the task id. `stop`, `wake`, `takeover` and `release` need the
mandate's task id. Writing the assignment does not allow `control`: the caller
needs a capability, as [Who may call control](#who-may-call-control) explains.
An action that does not fit the current state is refused. A live cycle is never
interrupted: it writes its checkpoint and ends at its boundary.

On a mandate task id, the action appends a `resident_control` event to that
assignment's history. The reply is the task id, the action, the state it left,
when it took effect and who called it. `stop` of a seat's mandate leaves the
seat empty until `resume` names the seat. If `stop` cannot hand the assignment
off, the reply says why, and you move the assignment yourself.

On a seat name, pausing stops the keeper from opening the next shift and
pauses an active live mandate on that seat. When that pause or a resume moves
a live mandate, the reason is in that mandate's history and the reply includes
the seat and that task id. When no live mandate is moved, the reason is stored
on the seat, not in a task history. The reply includes the seat and the live
mandate task id if one exists, or a null task id if the seat is empty. Resume of a stopped seat is that empty-seat path: it lifts the
stop so the keeper may open the next shift.

### Who may call control

`control` needs a capability on the calling session: `agent`, `operator` or
`runner`. A caller that holds none is refused with a capability denial that
names no grants; the refused call leaves the mandate unchanged but records a
`denied` row with no capabilities in the audit log. The capability decides
only admission. A control action does not change the resident's authority, so
an agent-class caller may use every action.

Each route resolves its caller as follows:

| Route | Capability it resolves to | Admitted |
|---|---|---|
| Terminal CLI: standard input and standard error are both terminals, the process declares no agent, and `ORBIT_OPERATOR` is unset or not truthy | `operator` | Yes |
| CLI process that declares an agent: an agent name or model in its environment, a managed run, or an agent actor kind | `agent` | Yes |
| CLI process with no agent declaration and `ORBIT_OPERATOR` set to a truthy value (see below), whatever its terminal | `operator` | Yes, audited |
| Any other CLI process: no agent declaration, `ORBIT_OPERATOR` unset or not truthy, and not both standard streams on a terminal | None | No |
| MCP session: the session's own grants, whatever terminal or environment hosts the server. `agent` for a server started without `--operator`, `agent` and `operator` for one started with it | As granted | Yes, while the session holds `agent` or `operator` |

`runner` is never granted to an MCP session. It is an in-process grant the
workflow engine stamps only on deterministic workflow steps; an agent session
hosted inside a workflow run does not inherit it.

A CLI process resolves its capability in this order: asserted session grants,
then an agent declaration (an agent name or model in its environment, a managed
run, or an agent actor kind), then `ORBIT_OPERATOR`, then an interactive
terminal. Asserted session grants take precedence over `ORBIT_OPERATOR`, and an
agent or managed-run declaration outranks it.

Setting `ORBIT_OPERATOR` to a truthy value (`1`, `true`, `yes`, or `on`,
case-insensitive — for example `ORBIT_OPERATOR=1`) resolves a CLI process that
declares no agent to `operator`, whatever its terminal. A process that declares
an agent stays `agent`, and the override has no effect there. Each use is
logged.

Any other value, including `0`, `false`, `no`, `off` or an empty string, is not
truthy and resolves a headless CLI process exactly as an unset variable does:
to no capability, so `control` is refused.

On a terminal with a truthy override, the override is the provenance of the
`operator` capability and the audit records it as an override, not as an
ordinary terminal operator. Asserted session grants and an agent or
managed-run declaration still take precedence over it, as above.

## Stalled residents

An `active` mandate is stalled when any of these holds:

- It has written no checkpoint for twice its heartbeat, counted from the task's
  creation when it has never written one.
- Its last three checkpoints are all `incomplete`.
- Its workspace's cycle routine is disabled.

`orbit attention` lists each one as a `resident_stalled` item, and
`orbit resident show`, `list` and `digest` report the same flag. Next, run
`orbit resident control <task id> wake --status-request`. With the routine
disabled, `wake` cannot start a cycle: enable the routine or stop the mandate.

A standing seat the keeper could not fill, including an attached shift whose
opening is unfinished, is the same attention kind, with `seat_unfilled`, and it
is not a stalled mandate. Attention raises it only while
`resident.keeper.enabled` is on. It names the seat, not a task. Inspect it with
`orbit resident show <seat name>`. To hold it until the configuration is fixed,
pause the seat:
`orbit resident control <seat name> pause --reason "..."`. Waking a mandate
does not fill the seat, and the seat pause is not the action for a stalled
mandate.

## Record a checkpoint

```bash
orbit resident checkpoint <task id> --record '<json>'
```

This appends one `resident.checkpoint` v1 record to the assignment as a
comment, for a cycle that is already live. It does not start a cycle.

- The record's `mandate`, `cycle` and `run_id` must match the live cycle, which
  only Orbit publishes. A malformed record, a stale cycle or a second
  checkpoint for the same cycle is refused.
- The record's `authority` field reports what the cycle observed. It grants
  nothing.
- A record holds at most 64 KiB, 50 actions, 20 decisions, 20 costs and 600
  characters of notes. Notes describe only what changed this cycle and what is
  next. Keep standing state in `requests[]` and `decisions[]`, and operator asks
  in `requests[]`/notices. Action keys have the form
  `resident:<mandate>:<cycle>:<n>`, with `<n>` a positive integer.

Each cycle reads the latest checkpoint in full and up to four earlier summaries
(cycle, outcome and at most 600 characters of notes), with no older-notes tail.
Both skip heartbeat checks that ended `unchanged`. Those record scheduling state, not
an observation, so after a skipped heartbeat the full checkpoint is the last real one.
`show` reports the latest record, which can be an `unchanged` one.
Historical checkpoints with longer notes remain readable.

## Digest and metrics

Both commands report on the workspace's resident mandates and write nothing.

### Digest

```bash
orbit resident digest
orbit resident digest --since 7d
```

The digest shows what a person needs to act on:

| Part | Shows |
|---|---|
| Residents | Each mandate that has not ended: title, state, last checkpoint outcome and open request count, marked `(stalled)` when it applies. |
| Open escalations | Open decision requests that residents raised, and open grant requests, oldest first. |
| Decisions awaiting veto | Reversible decisions from checkpoints in the window that no answer has reversed. `--json` gives each ID. To veto one, [relay](#relay-a-humans-words) the human's words with `--reverses`. |
| Metrics | Workspace totals of interventions and escalations over the window. |

| Flag | Effect |
|---|---|
| `--since <window>` | The window for decisions and metrics, in the forms `metrics --since` takes. Default 14 days. The other parts show current state. |

### Metrics

```bash
orbit resident metrics
orbit resident metrics --mandate <task id> --since 2w
orbit resident metrics --baseline <task id>
```

| Flag | Effect |
|---|---|
| `--mandate <task id>` | Reports one mandate: the named task, tagged or not, if it carries the mandate artifact. Without it, the report covers the workspace's `resident`-tagged mandates whose active span overlaps the window. |
| `--since <window>` | The window start: a span such as `7d`, `24h` or `2w` (units `m`, `h`, `d`, `w`), an RFC 3339 instant or a `YYYY-MM-DD` date. Default 30 days. |
| `--baseline <task id>` | Adds the same measures for an assignment a person worked interactively, for comparison. Alone, it reports only the baseline. |

Each mandate and `totals` include the measures below. An interactive baseline reports usage as `not_derivable` when it has no resident checkpoints:

| Measure | What it counts in the window |
|---|---|
| Interventions | Times a person changed the course of the work: unprompted relays, plus comments, status changes and requeue, cancel, stop or takeover events a person wrote, on the assignment and the tasks it watches. Answers to escalations and grants do not count. |
| Escalation load | Decision requests the resident raised, with the median seconds to an answer, the share answered with the recommended option, and the count in each state: answered, open, expired unanswered, or superseded (the binding stopped matching before an answer arrived). The four counts sum to the total. |
| Reversal rate | The share of the resident's decisions and successful actions, from checkpoints in the window, that a person undid within 7 days: by a relay with `--reverses`, by moving the action's subject to `proposed` or `rejected`, or by recording a revert. |
| Provider usage | Input, output and cache tokens and table-derived USD cost per cycle, in total across checkpoint outcomes and split by `progress` and `idle` outcome. Each cycle uses its recorded model invocations. Missing usage or a missing model price is `null` (`n/a` in text); totals remain unavailable if any included cycle is missing that measurement. Provider input and cache counters retain their native semantics, so cached tokens can be included in input. |
| Recovery cost | For cycles that ended without a complete checkpoint: the crashed cycles, the actions that ran a second time, and the slot minutes of the recovery cycles. `--json` adds the median and maximum time to the next complete checkpoint. |

Reading the numbers:

- An author is a person when it is `human` or `operator`, or starts with
  `human:` or `human-`. A `stop` or `takeover` control also counts when Orbit
  recorded it from a human actor, whatever the actor's label. Other writes
  under a label that is not a person label do not count, and agent, system and
  automation writers never count.
- Active days are the mandate's active span inside the window, rounded up, at
  least one. The span starts at the later of the window start and the
  mandate's activation, its earliest resident event (such as attaching the
  mandate, its first cycle or its first checkpoint). It ends at the earliest of
  a stop, a passed deadline, the assignment closing (done, archived or
  rejected) or moving to `review`, and now. An unfiltered report omits a
  mandate whose span does not overlap the window; `--mandate` always reports
  its mandate.
- Interventions show a rate per active mandate-day, and totals divide by the
  sum of the mandates' active days. Escalations also show a rate per human-day.
  That rate divides by the calendar days of the window, from `--since` to now,
  rounded up, at least one, because one person handles escalations across the
  whole window.
- A rate is blank when there is nothing to judge. A baseline with no
  checkpoints reports `not_derivable` for reversal rate and recovery cost.
- A watched task in another registered workspace on this machine contributes
  its history and decision requests, not its comments. A reference no
  registered workspace holds is listed under `references.unreachable`.

`--json` returns `window` and `mandates`, plus `totals` (except for a
`--baseline` run alone) and `baseline` when they apply. Each measure appears under two keys: `interventions` and
`manual_interventions`, `escalations` and `escalation_load`, `reversals` and
`reversal_rate`, `recovery` and `recovery_cost`.

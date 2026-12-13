---
title: Resident mandates
description: "The fields a resident mandate accepts, how to inspect one, how standing seats work and who may call control."
reader: "an operator or author who writes or reads a resident's mandate"
question: "what can a mandate say?"
---

A mandate says what goal a resident works toward, in which workspaces, with which crew and how often it checks in. A resident is an orchestrator agent that Orbit wakes in bounded cycles to work toward that goal.

Its mandate is an assignment task tagged `resident` with a `resident/mandate.json` artifact. Its authority, the rights and workspaces it may use, is a separate record: see [Resident authority](/reference/resident-authority/). To start, watch and stop a resident, see [Run a resident](/how-to/run-a-resident/).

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
| `cadence.sweep_minutes` | No | An integer of at least `floor_minutes`. Starts a model cycle after that long without one. Unset means no sweep. See [Force a cycle with a sweep](#force-a-cycle-with-a-sweep). |
| `deadline` | No | An RFC 3339 instant. When it passes, the mandate ends with reason `deadline`. See [End a mandate at a deadline](#end-a-mandate-at-a-deadline). |
| `watch` | No | `tasks` (task IDs) and `tags` whose changes wake the resident: any change to these tasks counts. Both default to empty. |
| `continuity` | No | `prefer` (default) resumes the provider conversation when the adapter can. `off` starts every cycle fresh. See [Continuity](#continuity) for when `prefer` rebuilds. |
| `probe` | No | Boolean, default `false`: whether the mandate runs interactively as a probe. |
| `seat` | No | The workspace name of the [standing seat](#standing-seats) this shift fills. The shift keeper sets it. When present, `workspaces` must list only that workspace. |

Unknown keys are refused, also inside `cadence` and `watch`. A mandate that
fails these rules shows as `invalid` and cannot be widened.

### Force a cycle with a sweep

When no model cycle has started for `cadence.sweep_minutes`, the mandate is due with reason `sweep`. A model cycle then starts even if nothing changed.

A sweep is independent of the heartbeat and of changes. Like any other wake, it waits for the floor and for no live cycle. An unchanged heartbeat check starts no model and does not reset the sweep clock.

When a sweep and a heartbeat coincide, the model is skipped only if all of these hold:

- The watched baseline is unchanged.
- No other wake or skip guard applies.
- A complete qualifying attention read matches the last complete read.

[When a resident wakes](#when-a-resident-wakes) says what happens to an incomplete read.

### End a mandate at a deadline

`deadline` is an RFC 3339 instant. When it passes, the mandate ends with reason `deadline`, whether or not the cycle routine runs. The assignment moves to review.

A routine shift of a standing seat (`resident.seats`) is different: its assignment is archived, and its notes, open requests and planned wake carry into the next shift.

That shift's assignment still moves to review when any of these holds:

- A blocking request is open.
- The last checkpoint is `incomplete`.
- An operator stops the mandate.

To set an earlier deadline on a running mandate, see [Narrow the authority](/reference/resident-authority/#narrow-the-authority).

### Continuity

Orbit records the provider's own conversation id when a cycle's run ends
successfully, and the mandate's next cycle resumes it: its checkpoint says
`continuity: resumed`. Under `prefer`, a cycle rebuilds its context from the
brief instead when it cannot, and its checkpoint says why in
`continuity_reason`:

| `continuity_reason` | Why the cycle rebuilt |
|---|---|
| `no_saved_conversation` | The crew can resume conversations, but none is saved: the first cycle, or earlier runs that ended in failure, a timeout or a provider that reports no id. |
| `crew_changed` | The saved conversation belongs to another crew than the mandate's now. |
| `provider_cannot_resume` | The crew's provider adapter cannot resume a conversation, even on its first cycle when no saved conversation exists. |
| `resume_failed` | The provider refused the saved conversation, such as an expired or unknown session. The cycle ran again from the brief. |

`off` never resumes and records no reason.

### When a resident wakes

Besides the tasks in `watch`, a resident watches the tasks its cycles acted
on until they are done, archived or rejected. A task already in that set wakes the resident when:

- Its state class changes.
- Its pull-request status changes.
- A decision request on it leaves open: answered, superseded or expired.
- It moves to someday. The task stays watched.

Proposed, backlog and in-progress are one class, so moves among them, edits and retried runs do not wake it. A task joining the set wakes it only when the task is blocked or in review.

These also wake the resident:

- A non-info notice (`warn`, `incident` or `maintenance`) opening or clearing.
- An answered request on the assignment.
- A comment on the assignment.
- A mandate or authority change.

Info notices do not wake it. Notices under a `resident:` key (such as status lines) and notices authored by the mandate's own assignment task are excluded from wake evaluation, so a cycle's own reports do not trigger immediate re-wakes.

Each checkpoint plans the next check in `next_wake.not_before`, clamped between
the cadence floor and heartbeat after the last cycle started. A cycle that
ended `incomplete` has its planned next wake ignored, so the heartbeat is its
planned check.

Ignoring that planned wake does not suppress the other wake
reasons: a change, a sweep, a deadline or a control action still wakes the
mandate, subject to the floor and to no live cycle.

#### Heartbeat checks that skip the model

An unchanged heartbeat check, alone or with a sweep due in the same check, writes an `unchanged`
checkpoint without starting a model cycle only when the watched baseline is
unchanged and every applicable skip guard passes. A coincident sweep also
requires a complete qualifying attention read whose digest matches the last
complete read.

A failed, degraded, truncated or unresolved-workspace read
starts a model cycle even when no new visible item appears, and leaves the last
complete digest in place until a complete read is available. A later complete read that matches that baseline can restore the unchanged skip.

Changed wake items, open requests, deadlines, a mandate reopened after a handoff, a sweep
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
empty.

Mandates whose assignment is done, archived or rejected appear only
with `--all`. This filter affects mandate rows only, not the seat row or
workspace scope.

`show` reports one mandate in full, or one standing seat. A seat name with a live mandate is
that mandate. A seat with none is the [empty-seat state](#standing-seats).

| State | Meaning |
|---|---|
| `active` | The mandate is valid and the assignment is open. Marked `(stalled)` when it is [stalled](/how-to/run-a-resident/#stalled-residents). |
| `handed_off` | The assignment is in review. |
| `paused` | `pause` stopped new cycles until `resume`. |
| `taken_over` | A person took the mandate over. No cycle fires until `release`. |
| `ended` | The assignment is done, archived or rejected, or the mandate was stopped. It takes no widening and no relay. |
| `invalid` | The task is not tagged `resident`, or the mandate is missing or invalid. `state_reason` says which. |

### Read the JSON output

`show --json` returns `state`, `state_reason`, `control`, `stalled`, `stalled_reason`, `mandate`, `effective_authority`, `authority`, `open_requests`, `latest_checkpoint` and `latest_checkpoint_at`. While a cycle is live it also returns `live_cycle`. `mandate_error` or `authority_error` appears when that record cannot be read.

| Field | Holds |
|---|---|
| `latest_checkpoint` | The latest checkpoint's complete record, or null. |
| `latest_checkpoint_at` | That checkpoint comment's write time, a top-level field. Null when the mandate has no checkpoint. |

The `latest_checkpoint` record is unchanged and has no time field. It can be a heartbeat `unchanged` record, which a cycle's brief skips. Its `cycle` names the cycle the record belongs to, not the time it was written.

`list --json` adds each mandate's `seat` when it has one, deadline, authority
revision and `stalled` flag. It also adds a `seats` array with zero or one row for the
selected workspace's configured standing seat. The row is included even when
that seat has no live mandate.

`show <seat name> --json` for a seat with no live mandate has null
`task_id` and null `mandate`. Its `state` is the empty-seat state, and
`state_reason` says why.

## Resident consensus

Consensus controls whether a resident's write or tagged decision proceeds
without a peer, waits for a leader or quorum, or goes to the operator. Orbit
checks the mandate's rights first; consensus does not grant authority.

### Configure and inspect

An operator edits `[consensus]` directly in `config.toml`; `orbit config set`
does not write these keys. For example:

```toml
[consensus]
quorum = "majority" # or "all"
leader = []         # preferred seat names, in order
shadow = true

[consensus.tools]
quorum_approval = ["orbit.task.update status=done"]

[consensus.decisions]
quorum_approval = ["irreversible", "spend"]
operator_only = ["authority"]
```

`quorum` defaults to `majority` (more than half); `all` requires every
voter. The choice is recorded when a panel opens. `shadow` defaults to
`true`: peers record verdicts or ballots, but the operator decides. With
`shadow = false`, the leader verdict or quorum settles the request. The
shadow setting is recorded when the request opens, so changing it affects
new requests. `leader` defaults to an empty list. At cycle start a preferred
seat may take the lease from a lower-ranked holder, but not an elected holder.

```bash
orbit consensus show
orbit consensus explain orbit.task.update status=done
orbit consensus stats
orbit resident digest
```

`show` prints the effective lists, defaults, overrides and floor warnings;
`explain` reports the list and deciding selector for a call. Reads are never
classified. `stats` reports agreement with operator answers in shadow mode.
Each shadow verdict and ballot is grouped as `Same` when the peer's model
family matches the requester's, `Different` when it does not, and `Unknown`
when either family cannot be determined. The resident digest includes
consensus settlements and disputes.

### Approval lists

Both tool selectors and decision tags use these lists, in increasing order of
strictness:

| List | Effect |
|---|---|
| `no_approval` | Proceeds without a consensus hold. Checkpoints always proceed without one. |
| `leader_approval` | Holds the call and requests a peer leader verdict for a seated resident. |
| `quorum_approval` | Holds the call and requests ballots from every other seat in a group of at least three seats. |
| `operator_only` | Holds the call and sends the request directly to the operator. |

Held writes return `consensus_held` and open a decision request. Unseated
requests go directly to the operator. Some sensitive actions, including
widening resident rights and changing consensus settings, always require the
operator regardless of the configured list. A resident cannot write protected
configuration keys, including consensus and resident seat settings.

A tool selector names a catalogued write and optionally its named inputs as
`name=value`; `*` matches any value that the call sets. `show` lists the
catalogue. The most specific matching selector wins: more input pairs take
precedence, then exact values over `*`, then the stricter list. Uncatalogued
writes require leader approval. Each selector or tag may appear in only one
list per file. Global and workspace lists combine by entry, with the workspace
entry winning when both specify the same selector or tag. Invalid operations,
input names and duplicate entries are refused when configuration loads.

Decision tags use the same lists. Unknown tags are refused, an empty tag list
uses leader approval, and multiple tags use the strictest list. The `election`
tag is built in and cannot be put in a consensus list.

### Disputes and elections

A leader has one hour to record a verdict; a quorum panel has two hours. A
split vote, dissent under `all`, or a panel with no result after two hours goes
to the operator with its tally. A seat can dispute a peer settlement. Before
the call runs, a dispute moves the request up one list and extends its expiry
to at least 72 hours after the latest dispute; moving to leader approval also
starts a new hour. After the call runs, the dispute appears in the resident
digest instead.

A seat can call a leader election on a disputed request with `answer = "elect"`.
The winner holds the lease through the end of its shift, including against a
preferred seat. An operator can instead name the leader for an active shift:

```bash
orbit consensus lead <seat>
```

This ends any open election. A stopped, paused, taken-over or expired shift is
refused without changing the election or lease.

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

### A seat with a live mandate

A seat with a live mandate is not empty. `show` returns that mandate, not the
empty-seat object, and the seat's `task_id` is the mandate's ID. Its seat status
is `filled` once the keeper's opening has finished, meaning a keeper success audit
exists for the mandate. That holds even when the seat record lacks the opening
marker, which the keeper writes on a later tick.

While the opening is unfinished, the seat is `fill_failed`, not `filled`. This
covers a shift the keeper attached with no success audit yet, and a shift whose
last keeper fill attempt recorded an error.

In that case `show` returns the mandate with a
nested `seat_status` whose `status` is `fill_failed`, whose `stalled` is true
and whose `reason` says why. `list` keeps the task ID on the seat row.

With `resident.keeper.enabled` off, the seat still reports `fill_failed` with the
same task ID, but attention does not raise it. A paused seat reports its live
mandate as `filled` with `seat_status.paused` set, even while the opening is
unfinished.

### Pause, stop and resume a seat

`pause` and `resume` are the controls that take a seat name. `stop`, `wake`,
`takeover` and `release` still need the mandate's task id. Pausing the seat
stops the keeper from opening the next shift and pauses an active live mandate
on that seat.

Stopping the mandate (`stop` on its task id) leaves the seat
empty. Resume it with the seat name, not the ended task:

```bash
orbit resident control <seat name> resume --reason "The next shift can open"
```

That resume lifts the stop. The keeper may open the next shift. It does not
reopen the mandate you stopped.

### Rights of a keeper-opened shift

The shift keeper grants a new shift
[`resident.default_rights`](/reference/config/#settable-keys). The default is
an empty list, so a keeper-opened shift starts observe-only unless an operator
has set rights there.

Those rights are the shift's starting authority. A
mandate you file yourself does not inherit them: its authority stays empty
until a human grants rights on that assignment. You can still narrow or widen
a keeper-opened shift the same way as any other mandate. See
[Where authority starts](/reference/resident-authority/#where-authority-starts).

## Who may call control

`control` needs a capability on the calling session: `agent`, `operator` or
`runner`. A caller that holds none is refused with a capability denial that
names no grants; the refused call leaves the mandate unchanged but records a
`denied` row with no capabilities in the audit log. The capability decides
only admission. A control action does not change the resident's authority, so
an agent-class caller may use every action. [Control a resident](/how-to/run-a-resident/#control-a-resident) lists the actions.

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

## Resume a delivery held on a quota

This is the recovery route for a review task whose delivery run stopped on a GitHub core quota. It needs the `recover` right: see [Resident authority](/reference/resident-authority/#what-each-right-allows).

A task already in `review` whose delivery run is held on a GitHub core quota
needs no source repair. Call `orbit.task.recover` with the same
`resume_delivery` action, the task ID, the exact held run ID and a diagnosis,
once the quota has verifiably reset and the original account has fresh
capacity.

Orbit continues that run with the reviewed publication unchanged and
completes it at `done`, so no `land` follows. The task must be ordinary
(not `security`) and have no open decision at all, including a block-triage
request, so the source-repair decision exception does not apply.

Orbit refuses
the call while the quota stays exhausted or cannot be verified, after the run's
checkpoints changed, or when the run already has a resumed run. The
once-per-cycle limit covers this route too.

## Source repair past an open triage request

Source repair through `resume_delivery` may proceed past a final-recovery
`block_triage` request only when it has an answer, asks for no human action, its
risk tier (the highest risk across offered answers) and recommended answer's
risk are `routine` or `reversible`, and the recommended answer does not archive,
reject or land the task. A non-recommended archive option is reversible and
does not block `answer_triage` or `resume_delivery`; a higher-risk offered answer
raises the request risk tier and still blocks both. A resident with
`answer_triage` may answer only with the recommended answer. Source repair does
not answer the request. See [Recover stopped delivery](/reference/resident-authority/#recover-stopped-delivery).

## Find a moved topic

These topics lived on this page. Each old address still reaches its text.

- <a id="start-a-resident"></a>Start a resident: [Run a resident](/how-to/run-a-resident/#start-a-resident).
- <a id="enable-the-cycle-routine"></a>Enable the cycle routine: [Run a resident](/how-to/run-a-resident/#enable-the-cycle-routine).
- <a id="control-a-resident"></a>Control a resident: [Run a resident](/how-to/run-a-resident/#control-a-resident). Who may call it stays [here](#who-may-call-control).
- <a id="stalled-residents"></a>Stalled residents: [Run a resident](/how-to/run-a-resident/#stalled-residents).
- <a id="record-a-checkpoint"></a>Record a checkpoint: [Run a resident](/how-to/run-a-resident/#record-a-checkpoint).
- <a id="digest-and-metrics"></a><a id="digest"></a><a id="metrics"></a>Digest and metrics: [Run a resident](/how-to/run-a-resident/#digest-and-metrics).
- <a id="authority"></a>Authority and rights: [Resident authority](/reference/resident-authority/#rights).
- <a id="widen-the-authority"></a>Widen the authority: [Resident authority](/reference/resident-authority/#widen-the-authority).
- <a id="narrow-the-authority"></a>Narrow the authority: [Resident authority](/reference/resident-authority/#narrow-the-authority).
- <a id="audit-history"></a>Audit history: [Resident authority](/reference/resident-authority/#audit-history).
- <a id="over-mcp"></a>Resident tools over MCP: [Resident authority](/reference/resident-authority/#over-mcp).
- <a id="relay-a-humans-words"></a>Relay a human's words: [Resident authority](/reference/resident-authority/#relay-a-humans-words).

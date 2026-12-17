---
title: Run a resident
description: "Start a resident under a mandate, enable its cycle routine, pause, wake or stop it, spot a stalled one, record a checkpoint, and read its digest and metrics."
reader: "an operator who runs a resident orchestrator"
question: "how do I start, watch and stop a resident?"
---

Start a resident by filing its mandate task, granting the rights it needs and enabling the cycle routine. Then watch it with `orbit resident show` and stop it with `orbit resident control <task id> stop`.

A resident is an orchestrator agent that Orbit wakes in bounded cycles to work toward a goal. The [mandate](/reference/resident-mandates/) sets the goal. Its [authority](/reference/resident-authority/) sets what it may do.

## Start a resident

```bash
orbit task add --title "Keep the release branch green" --complexity medium --tag resident
orbit task artifact put <task id> ./mandate.json --path resident/mandate.json
orbit resident grant <task id> --add dispatch --add-workspace orbit
orbit routine enable resident-cycle-<workspace>
orbit resident show <task id>
```

1. Create the assignment and attach the [mandate](/reference/resident-mandates/#mandate-format).
2. As the operator, [grant](/reference/resident-authority/#widen-the-authority) the rights it needs.
3. [Enable the cycle routine](#enable-the-cycle-routine). No cycle starts while
   it is off, and it ships off.
4. Check the state, effective authority and latest checkpoint with `show`.

The dashboard's **Tasks dock > Residents** view does the same in its
[**Start** dialog](/how-to/dashboard/runs/#residents), as up to three
writes: mandate, rights, routine. A refused mandate field creates nothing. If a
later write is refused, the message names the step and what already exists.

## Enable the cycle routine

Each workspace is seeded with a disabled `resident-cycle-<workspace>` routine.
Until an operator enables it, no mandate in that workspace starts a cycle.

```bash
orbit routine list
orbit routine enable resident-cycle-<workspace>
```

Run it from that workspace's checkout or add `--workspace <workspace>`.
`orbit routine disable` turns it off again. Both are operator-only and audited,
so an agent or MCP session cannot start a resident by itself.

In the dashboard,
press **Enable** on the routine under **Automation**; the server must run with
`--operator`.

If cycles still do not start, `orbit routine show resident-cycle-<workspace>`
reports the effective state:

- A host-local pause holds the routine until `orbit routine resume <name>`.
- A replica checkout does not schedule it. Enable it on the machine that owns
  the workspace.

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
mandate's task id.

Writing the assignment does not allow `control`: the caller
needs a capability, as [Who may call control](/reference/resident-mandates/#who-may-call-control) explains.
An action that does not fit the current state is refused. A live cycle is never
interrupted: it writes its checkpoint and ends at its boundary.

### Control a mandate by task id

On a mandate task id, the action appends a `resident_control` event to that
assignment's history. The reply is the task id, the action, the state it left,
when it took effect and who called it.

`stop` of a seat's mandate leaves the
seat empty until `resume` names the seat. If `stop` cannot hand the assignment
off, the reply says why, and you move the assignment yourself.

### Control a standing seat

On a seat name, pausing stops the keeper from opening the next shift and
pauses an active live mandate on that seat. Resume of a stopped seat is the empty-seat path: it lifts the
stop so the keeper may open the next shift. See [Standing seats](/reference/resident-mandates/#standing-seats).

When that pause or a resume moves
a live mandate, the reason is in that mandate's history and the reply includes
the seat and that task id.

When no live mandate is moved, the reason is stored
on the seat, not in a task history. The reply includes the seat and the live
mandate task id if one exists, or a null task id if the seat is empty.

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

### A standing seat the keeper could not fill

A standing seat the keeper could not fill, including an attached shift whose
opening is unfinished, is the same attention kind, with `seat_unfilled`, and it
is not a stalled mandate. Attention raises it only while
`resident.keeper.enabled` is on. It names the seat, not a task.

Inspect it with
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
- A newly written record holds at most 64 KiB, 50 actions, 20 decisions and
  600 characters of notes.
- Notes describe only what changed this cycle and what is next. Keep standing
  state in `requests[]` and `decisions[]`, and operator asks in
  `requests[]`/notices.
- Action keys have the form `resident:<mandate>:<cycle>:<n>`, with `<n>` a
  positive integer.

### What the next cycle reads

Each cycle reads the latest checkpoint in full and up to four earlier summaries
(cycle, outcome and at most 600 characters of notes), with no older-notes tail.
Both skip heartbeat checks that ended `unchanged`.

Those record scheduling state, not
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
| Decisions awaiting veto | Reversible decisions from checkpoints in the window that no answer has reversed. `--json` gives each ID. To veto one, [relay](/reference/resident-authority/#relay-a-humans-words) the human's words with `--reverses`. |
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

Each mandate and `totals` include the five measures below. An interactive baseline reports usage as `not_derivable` when it has no resident checkpoints.

#### Interventions

Distinct times a person changed the course of the work on the assignment or its watched tasks. The count includes recorded human dashboard writes, explicit human stop and takeover controls, and typed unprompted relays, including direction relayed through an agent session. Escalation answers and grants are tracked separately. A watched task in another workspace registered on this machine contributes only its history.

#### Escalation load

Decision requests the resident raised, with the median seconds to an answer, the share answered with the recommended option, and the count in each state:

- Answered.
- Open.
- Expired unanswered.
- Superseded: the binding stopped matching before an answer arrived.

The four counts sum to the total.

#### Reversal rate

The share of the resident's decisions and successful actions, from checkpoints in the window, that a person undid within 7 days: by a relay with `--reverses`, by moving the action's subject to `proposed` or `rejected`, or by recording a revert.

#### Provider usage

Input, output and cache tokens and table-derived USD cost per cycle, in total across checkpoint outcomes and split by `progress` and `idle` outcome. Each cycle uses its recorded model invocations.

Missing usage or a missing model price is `null` (`n/a` in text); totals remain unavailable if any included cycle is missing that measurement. Provider input and cache counters retain their native semantics, so cached tokens can be included in input.

#### Recovery cost

For cycles that ended without a complete checkpoint: the crashed cycles, the actions that ran a second time, and the slot minutes of the recovery cycles. `--json` adds the median and maximum time to the next complete checkpoint.

### Reading the numbers

- Orbit uses the recorded actor and write surface for attribution. The owner
  CLI channel identifies the account that made the write. It may have been used
  by a person or an agent. With insufficient provenance, the author remains
  uncertain. A writer label alone cannot establish human attribution.
- Active days are the mandate's active span inside the window, rounded up, at
  least one. The span starts at the later of the window start and the
  mandate's activation, its earliest resident event (such as attaching the
  mandate, its first cycle or its first checkpoint).
- The span ends at the earliest of a stop, a passed deadline, the assignment
  closing (done, archived or rejected) or moving to `review`, and now.
- An unfiltered report omits a mandate whose span does not overlap the window;
  `--mandate` always reports its mandate.
- Interventions show a rate per active mandate-day, and totals divide by the
  sum of the mandates' active days.
- Escalations also show a rate per human-day. That rate divides by the
  calendar days of the window, from `--since` to now, rounded up, at least
  one, because one person handles escalations across the whole window.
- A rate is blank when there is nothing to judge. A baseline with no
  checkpoints reports `not_derivable` for reversal rate and recovery cost.
- A watched task in another registered workspace on this machine contributes
  its history and decision requests, not its comments. A reference no
  registered workspace holds is listed under `references.unreachable`.

### Read the JSON output

`--json` returns `window` and `mandates`, plus `totals` (except for a
`--baseline` run alone) and `baseline` when they apply.

Each measure appears under two keys: `interventions` and
`manual_interventions`, `escalations` and `escalation_load`, `reversals` and
`reversal_rate`, `recovery` and `recovery_cost`.

`interventions.count` and `items` report distinct human interventions.
`raw_events` and `raw_event_count` include candidate records from the owner
CLI, agents, automation and uncertain authors, alongside human writes and
relays. The raw rows preserve the actor, write surface and caller when Orbit
recorded them. A paired comment's zero-based `related_event` index points to
the action in the same `raw_events` array. A shared operation ID can link the
records. Orbit can also link a generated requeue comment to its action when
one pair shares the same task, writer and exact reason within five seconds.

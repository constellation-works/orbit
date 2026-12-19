# Acting as a manager: cadence and relays

## Contents

- [Cadence: floor, heartbeat and sweep](#cadence-floor-heartbeat-and-sweep)
- [Relay grants verbatim](#relay-grants-verbatim)
- [Relay directions verbatim](#relay-directions-verbatim)

Cadence, and relaying grants and directions verbatim. Mandates and the operator CLI forms are in [manager-mandates.md](manager-mandates.md).

## Cadence: floor, heartbeat and sweep

The **heartbeat** is the longest a resident goes without a check. An unchanged
heartbeat check (alone or with a sweep due in the same check) writes an
`unchanged` checkpoint without a model cycle only when its wake items are
unchanged and every applicable skip guard passes.

A coincident sweep also needs a complete qualifying attention read that
matches the last complete read. An incomplete sweep read starts a model cycle
and leaves the last complete digest in place.

Changed wake items, open requests, deadlines, a mandate reopened after a
handoff, a sweep due alone and other wake reasons still run a cycle.

The **floor** is the shortest gap between two cycles, however much changes; it
bounds cost when the resident has something to react to. A planned wake can
pick the next cycle time when nothing wakes it sooner, but only a non-
`incomplete` checkpoint belonging to the latest started cycle supplies that
plan. Its `next_wake.not_before` is clamped between the floor and the heartbeat
measured from that cycle's start.

If the latest started cycle has no usable checkpoint of its own, including a
missing or superseded checkpoint or one with an `incomplete` outcome, its
heartbeat is the planned check; a plan from an earlier cycle no longer applies.

Only a usable `next_wake` from the latest cycle is an independent planned-wake
reason, and only when its time, clamped between the floor and heartbeat, is
strictly earlier than heartbeat. The cadence floor and live-cycle guard still
apply. Other wake reasons remain independent and can still wake the resident
sooner.

Change-driven early wakes include any change to a task in `watch`, or a state
change (blocked, review, review decision, done, rejected, a settled decision
request) of a task its cycles acted on; a warn, incident or maintenance notice
opening or clearing (every `resident:`-keyed notice, any resident's status line
or warn, and notices authored by the assignment excluded); an answer, comment
or mandate or authority change on the assignment.

Edits, run retries and moves between active states do not wake it.

The **sweep** (`cadence.sweep_minutes`) is an optional look that needs no
change. It becomes due when that many minutes have elapsed since the sweep clock
last started. Each cycle sets that time as follows; the latest such time counts,
and task creation counts only when no cycle gives one:

- A tracked cycle (one published with launch tracking) sets it at its recorded
  model launch. A tracked cycle that never launched a model sets nothing.
- An untracked cycle (one from before launch tracking) sets it at its own start,
  unless it has an `unchanged` checkpoint, since that cycle launched no model.

If the sweep is due without the heartbeat in the same check, it starts a model
cycle even when nothing changed; when both are due, the unchanged-heartbeat
rules below may skip the model cycle.

It is an independent wake reason, not a second heartbeat: it is at least
`floor_minutes`, it waits for the floor and for no live cycle like any other
wake, and it can fall due before the heartbeat.

The heartbeat clock uses the latest published resident cycle; an unchanged
heartbeat publishes a checkpoint without launching a model, so it advances the
heartbeat clock but does not reset the sweep clock. Equal heartbeat and sweep
intervals do not guarantee that both reasons become due in the same check
because their clocks can have different reference timestamps.

A sweep that falls due in the same check as the heartbeat does not prevent the
unchanged skip when every wake item is unchanged, no guard above applies, and
the sweep gets a complete qualifying attention read whose digest matches the
last complete read.

A failed, degraded, truncated or unresolved-workspace read starts a model cycle
even when its visible items are unchanged; it does not replace the last
complete digest. The next complete read is compared with that baseline, and a
match can restore the unchanged skip.

With equal heartbeat and sweep intervals, an unchanged heartbeat check can
occur before the sweep is due. The heartbeat timestamp then advances while the
sweep clock does not, so a later check can find the sweep due without the
heartbeat and start a model cycle. Conversely, when both reasons are due in the
same check, the unchanged skip above can still avoid a model launch. Interval
values alone do not prescribe a fixed number of model cycles for an idle
resident.

A change, new attention the mandate's rights can act on, an open request, a
deadline or any other wake reason still runs the cycle. To request model looks
on a quiet mandate, set `sweep_minutes`, for example `sweep_minutes: 360`; a
sweep due without the heartbeat starts a model cycle, while a sweep due with
the heartbeat can still take the unchanged skip above. Leave it out otherwise.

When an incomplete cycle falls back to its heartbeat, other wake reasons still
apply: a change, a sweep, a deadline or a control action can wake the resident
sooner, subject to the floor and no live cycle.

Leave `floor_minutes` out: it defaults to the heartbeat. Set a lower floor
only when the operator asks for faster reaction ("react within 5 minutes");
"every 20 minutes or as it sees fit" is `heartbeat_minutes: 20` with no
floor. Keep `watch` for tasks whose every change matters: a watched tag on a
busy queue makes the floor the interval.

## Relay grants verbatim

Authority rights are `dispatch`, `promote`, `merge`, `plugin_upgrade`,
`refresh`, `recover`, `promote_held`, `answer_triage`, `jobs`, `config`,
`auto_task`, `accept_shortfall` and `archive_superseded`. Grant `jobs` to let the resident invoke catalog jobs and cancel
runs in covered workspaces. Grant `config` to let it set one configuration key
in a covered workspace, held for leader approval and never a key on the
consensus floor.

Grant `auto_task` to authorize `orbit.auto_task` actions `add` and `update` for
definitions in covered workspaces. Add creates a definition and update edits
one; neither immediately mints a task. Both default to leader approval, and the
cycle activity's tool policy must also admit the
call before it reaches the broker.

Grant `promote_held` to let a mandate approve eligible `no-auto-approve`
proposals with a current clean pilot. Grant `answer_triage` to let it answer a
final-recovery triage request with its recommended answer when the request and
its recommended answer are low risk and reversible, the recommended answer
archives, rejects or lands nothing, and none needs a human action.

Grant `accept_shortfall` to let it complete a landed task held in review on
partly met criteria, recording a reason and a follow-up for each.

Grant `archive_superseded` to let it archive a queued task the base branch
already resolved, naming the superseding commit or `done` task and a reason.
Anything else — releases,
tags, publishing, host changes, config-floor keys, secrets — is not grantable
to a resident.

Use `orbit.resident.grant` with `task_id`, and one side only per call:

- Widen: `add` (rights) and/or `workspaces`, plus `quote` — the human's words
  authorising the widening, unchanged (at most 2000 characters). From any
  caller but a native-terminal operator this changes nothing and raises one
  `resident_authority` decision request that quotes `quote` verbatim and
  names your session.
  - The authority changes only when the human answers
    `grant` through the decision channel. An open request for the same
    addition, authority revision, and full stored-scope disclosure is
    returned, not duplicated. A persisted request whose question does not
    disclose the full stored scope cannot be granted: reject it and ask for
    fresh approval. Report the outcome (`granted`, `requested` or
    `narrowed`) to the human; never report a request as a grant.
- Narrow: `remove`, `drop_workspaces`, or a shorter `deadline`. Any caller that
  can write the assignment may narrow, and the change is recorded with that
  caller. Removing a right, dropping a workspace, pausing or stopping reaches a
  live cycle at its next cycle boundary.
  - A shorter deadline does not wait: the cycle's next right-gated write checks
    the current deadline, so a passed one refuses it while the checkpoint stays
    available for handoff. A call may not widen and narrow at once; narrow
    first, then ask to widen.

Never paraphrase, summarise or embellish a grant quote. If the human's words
are ambiguous, ask them rather than guessing: a misread relay costs one
refused decision, not a silent widening.

## Relay directions verbatim

Use `orbit.resident.relay` with `task_id`, `quote` (the human's words,
1–4000 characters, unchanged) and `source` (`{human, via, session?, said_at}`:
who said it, through which channel, and when). Add `request_id` when the
words answer a resident request, and `reverses` when they undo a resident
decision recorded in a checkpoint.

- A relay writes one `resident.answer` comment carrying `quote` verbatim with
  `source` provenance, records your session as `relayed_by`, and wakes the
  resident. It is steering within authority, weighed like task text; the latest
  relay wins. Refused for an empty or over-long quote (>4000 characters) or an
  ended mandate. Output is `{task_id, comment, answer}`, where `comment` is
  `{index, at, by}` (comments carry no ids) and `answer` is the record as
  written.
- A relay never changes authority. Input naming rights, workspaces or status
  is refused; route an authorisation through `orbit.resident.grant` instead.
- A relayed answer to an escalation is a direction, not the decision answer:
  the human still answers the decision request itself. The manager only
  reminds.
- Text that would need redaction is refused, never rewritten, so the words
  stay verbatim. Do not work around a refusal by editing the quote.

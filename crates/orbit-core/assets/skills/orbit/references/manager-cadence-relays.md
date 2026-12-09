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
bounds cost when the resident has something to react to. Between them, each
checkpoint's `next_wake.not_before` picks the next cycle time when nothing wakes
it sooner.

A resident wakes early only on a change it acts on (or on a sweep, below): any
change to a task in `watch`, or a state change (blocked, review, review
decision, done, rejected, a settled decision request) of a task its cycles
acted on; a warn, incident or maintenance notice opening or clearing (every
`resident:`-keyed notice, any resident's status line or warn, and notices
authored by the assignment excluded); an answer, comment or mandate or
authority change on the assignment.

Edits, run retries and moves between active states do not wake it.

The **sweep** (`cadence.sweep_minutes`) is an optional look that needs no
change. When no model cycle has started for that many minutes, the resident is
due with reason `sweep` and a model cycle starts even if nothing changed,
unless the heartbeat is due in the same check (see below).

It is an independent wake reason, not a second heartbeat: it is at least
`floor_minutes`, it waits for the floor and for no live cycle like any other
wake, and it can fall due before the heartbeat. Its clock runs from the start of
the last cycle that started a model (from task creation before the first), so an
unchanged heartbeat check does not reset it.

A sweep that falls due in the same check as the heartbeat does not prevent the
unchanged skip when every wake item is unchanged, no guard above applies, and
the sweep gets a complete qualifying attention read whose digest matches the
last complete read.

A failed, degraded, truncated or unresolved-workspace read starts a model cycle
even when its visible items are unchanged; it does not replace the last
complete digest. The next complete read is compared with that baseline, and a
match can restore the unchanged skip.

A `sweep_minutes` equal to `heartbeat_minutes` therefore adds no model cycles
on an idle resident while complete attention reads keep matching.

A change, new attention the mandate's rights can act on, an open request, a deadline or any other wake reason still runs the
cycle. For a model look on a quiet mandate, set the sweep shorter than the
heartbeat (a sweep due alone always starts one), for example
`sweep_minutes: 360`; leave it out otherwise.

A cycle that ended `incomplete` has its planned next wake ignored, so the
heartbeat is its planned check. Ignoring that planned wake does not suppress the
other wake reasons: a change, a sweep, a deadline or a control action still
wakes the resident, subject to the floor and no live cycle.

Leave `floor_minutes` out: it defaults to the heartbeat. Set a lower floor
only when the operator asks for faster reaction ("react within 5 minutes");
"every 20 minutes or as it sees fit" is `heartbeat_minutes: 20` with no
floor. Keep `watch` for tasks whose every change matters: a watched tag on a
busy queue makes the floor the interval.

## Relay grants verbatim

Authority rights are `dispatch`, `promote`, `merge`, `plugin_upgrade`,
`refresh`, `recover`, `promote_held`, `answer_triage`, `jobs`, `config` and
`auto_task`. Grant `jobs` to let the resident invoke catalog jobs and cancel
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
final-recovery triage request with its recommended answer when every answer is
low risk and reversible and none needs a human action. Anything else — releases,
tags, publishing, host changes, config edits, secrets — is not grantable to a
resident.

Use `orbit.resident.grant` with `task_id`, and one side only per call:

- Widen: `add` (rights) and/or `workspaces`, plus `quote` — the human's words
  authorising the widening, unchanged (at most 2000 characters). From any
  caller but a native-terminal operator this changes nothing and raises one
  `resident_authority` decision request that quotes `quote` verbatim and
  names your session.
  - The authority changes only when the human answers
    `grant` through the decision channel. An open request for the same addition
    is returned, not duplicated. Report the outcome (`granted`, `requested` or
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

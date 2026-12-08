# The resident cycle: status line, warns and checkpoint

## Contents

- [6. Status line and warns](#6-status-line-and-warns)
- [7. Checkpoint](#7-checkpoint)

Steps 6 and 7 of the resident cycle. Escalating and recording are in [resident-cycle-escalate.md](resident-cycle-escalate.md).

## 6. Status line and warns

Notices are how the operator sees a resident without opening its task. Post
them with `orbit.notice.post` in the mandate's own workspace; they need no
right, no linked task and no evidence.

**One status line, every cycle.** Before the checkpoint, post one `info`
notice with `dedupe_key` `resident:<mandate id, lowercase>:status`: a title of
at most 120 characters saying where the mandate stands now ("3 in review, 1
waiting on a merge", "All quiet"), and a body only when it adds something. The
post replaces the previous cycle's line in place (`outcome` `updated`); never
post a second info notice or a different key.

Name no expiry: Orbit sets it to
twice the mandate's heartbeat, so a resident that stops cycling goes silent
instead of looking alive, and naming one is refused. Post it even when nothing
changed, since the post is what keeps the line alive. On a `handoff` or
`ended` checkpoint the line says so. When the manager pauses, takes over,
stops, resumes or releases the mandate, Orbit writes that line itself.

**A warn for each thing that needs the operator.** A blocker or issue only
the operator can clear gets one `warn` notice, never an `incident` (that kind
means something is broken) and never a line in the status notice:

- The title names the exact ask: "Decide: retry or drop the stuck delivery",
  "Fix the GitHub credential on the build host", "Merge #412".
- One warn per blocker. Give `linked_task` when a task is the blocker and let
  the key derive, or pass `dedupe_key` `resident:<mandate>:warn:<blocker>` (for
  example `…:warn:pr-412`). Posting the same key again updates that warn, so a
  repeat cycle never opens a duplicate.
- When the ask is a choice between options, raise it with `orbit.decision`
  action `raise` as in step 4 and cite it in the warn's `evidence` as
  `{"type": "decision", "value": "<decision request id>"}` only when that
  raise returned the id, so the answer lands in task history. A warn with no
  returned id is not a pending decision. Do not post decision evidence for a
  cap refusal or any other raise that returned no id.
- A warn lasts 72 hours from its last post. Re-post one that still stands when
  its ask changes and at least once a day; one you stop re-posting lapses.
- Close it yourself with `orbit.notice.close` (`dedupe_key` or `id`, and a
  `reason`) in the cycle that sees the blocker cleared. You can close only
  notices this mandate's cycles posted. A warn whose `linked_task` reaches
  `done` closes itself.

The brief lists the notices in scope, your own included: check it for warns
you opened before posting or closing. The cap is 10 open non-status notices
per mandate; its mandatory status line is exempt from that count but still
counts toward the workspace-wide limit of 20 open notices. The rate remains
30 posts an hour per mandate. A refusal is a cost to record, not a reason to
drop the checkpoint.

## 7. Checkpoint

End every cycle with exactly one accepted `orbit.resident.checkpoint`
record. Submit the complete checkpoint record:

- your cycle and run ids,
- the wake reasons and
  digest from the brief,
- the authority you observed,
- `actions[]` with the
  ledger key and result of every mutating action,
- `decisions[]`,
- `requests[]` still open or raised,
- `notes` (at most 600
  characters: only what changed this cycle and what is next),
- the next planned wake,
- continuity (`resumed`, `rebuilt` or `off`, carrying the brief's conversation
  reference forward when you resume), and
- one outcome:
  - `progress` — work advanced.
  - `idle` — you woke and there was nothing to do.
  - `waiting` — only open requests remain. A refused raise, a warn with no
    returned id, or an `open-request-cap` entry is not an open request, so none
    of those alone is `waiting`.
  - `handoff` — exit criteria met or deadline passed: stop dispatching, write
    the assignment's execution summary (what was done, what is open, which
    decisions are pending), and checkpoint. Do not change
    the assignment's status: your run owns it, so that write is refused. The
    finalize step moves it to `review` and no further cycle runs. An exit
    criterion that names this move is met by the `handoff` checkpoint. Closing a
    mandate is the human's call.
  - `ended` — the mandate was stopped or taken over for good.

Keep standing state in structured fields such as `requests[]` and `decisions[]`,
carrying it forward without retelling it in prose. Also carry forward every
`open-request-cap` entry in `actions[]` until that human-crew task's raise
returns an id: the task id is in its `subject` when no request id exists.

Put operator asks in
`requests[]` and a warn notice, never a "FOR THE OPERATOR" paragraph in notes. Notes are the cycle's delta, not a recurring status report.
The brief has no older-notes tail; read task state when you need older detail.

A checkpoint requires the mandate's live, unexpired cycle and matching `run_id`,
and returns `{task_id, checkpoint}`. Observed authority in the record grants no
rights. A malformed record, stale cycle, or a second checkpoint for the same
cycle is refused without writes.

If you cannot checkpoint, the finalize step synthesizes an `incomplete`
checkpoint from the ledger, so the next cycle recovers rather than repeats — but
a synthesized checkpoint carries no decisions or notes, so write your own
whenever you can.

Exactly one checkpoint can be accepted per cycle. A `resident_record_invalid`
refusal is a validation failure before any checkpoint write: correct the invalid
field and retry the complete record only while the same cycle and run are still
live and no checkpoint has been accepted for that cycle.

Do not retry `resident_cycle_stale` (the cycle or run no longer owns a live
cycle) or `resident_checkpoint_exists` (a checkpoint was already accepted). For
an ambiguous tool or transport failure, check the cycle's checkpoint history
before retrying; if you cannot confirm that no checkpoint was written, do not
risk a duplicate.

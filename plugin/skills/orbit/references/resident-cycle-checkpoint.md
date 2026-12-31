# The resident cycle: status line, warns and checkpoint

## Contents

- [6. Status line and warns](#6-status-line-and-warns)
  - [Re-check each open warn](#re-check-each-open-warn)
  - [Automatic closure for task evidence](#automatic-closure-for-task-evidence)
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
means something is broken; the one exception is the escalation of a warn that
stood three checkpoints) and never a line in the status notice. A `warn` is
for an act that needs a right this cycle lacks:

- The title names the exact ask: "Decide: retry or drop the stuck delivery",
  "Fix the GitHub credential on the build host", "Merge #412".
- One warn per blocker. Give `linked_task` when a task is the blocker and let
  the key derive, or pass `dedupe_key`
  `resident:<mandate id, lowercase>:warn:<blocker>` (for
  example `…:warn:pr-412`). Posting the same key again updates that warn, so a
  repeat cycle never opens a duplicate.
- A warn about a pull request names it so core can see an open landing-stop
  request covers it: end the key in `pr-<number>`, or cite
  `{"type": "pull_request", "value": "#412"}` in `evidence` (or `owner/repo#412`
  or a `…/pull/412` URL). Evidence wins over the key; one naming another
  repository than the workspace's own is never covered. Only an open `warn` of
  the mandate's own workspace counts.
- When the ask is a choice between options, raise it with `orbit.decision`
  action `raise` as in step 4 and cite it in the warn's `evidence` as
  `{"type": "decision", "value": "<decision request id>"}` only when that
  raise returned the id, so the answer lands in task history. A warn with no
  returned id is not a pending decision. Do not post decision evidence for a
  cap refusal or any other raise that returned no id. A warn never carries a
  choice alone.
- A warn lasts 72 hours from its last post. Re-post one that still stands when
  its ask or evidence changes, or as a daily reminder once 24 hours have
  elapsed since `updated_at`. Skip all other unchanged posts.
- Record each warn that still stands in every checkpoint you write, re-posted
  this cycle or not, as an `actions[]` entry of kind `warn` (`subject` its
  dedupe key, `ref` its title), and each blocked reason you carry as kind
  `blocked` (`subject` the task id, `ref` the reason). Carry the unchanged ask
  every cycle: skipping the entry between daily re-posts hides the repeat.
- When holding `accept_shortfall`, every unaccepted landed partial hold in
  `brief.shortfall_holds` needs a `shortfall-deferral` entry in `actions[]`
  (`subject` task id, `ref` non-empty reason). Mandates without
  `accept_shortfall` are unaffected.
- After `resident.shortfall_deferral_warn_cycles` consecutive deferrals (default
  3) with no settlement, Core posts one warn on the task
  (`resident:<mandate, lowercase>:warn:shortfall-<task, lowercase>`) once;
  `open_warns` and standing-warn escalation then cover it.
- Core counts the consecutive observed checkpoints that repeat the entry with
  the same wording and lists it in `standing_warns`; three with no change
  escalate it once, per [A warn that
  keeps standing](resident-cycle-escalate.md#a-warn-that-keeps-standing).
  - Only an ordinary observed gap restarts the count: a checkpoint you wrote
    with neither the `warn`/`blocked` entry nor a `warn-escalation` entry for
    the same subject.
  - A synthesized `incomplete` checkpoint says nothing about any ask, so Core
    skips it: it neither counts nor ends the streak. A checkpoint that records
    only `warn-escalation` for the same subject (the escalation cycle)
    likewise neither counts nor ends the streak. Its result decides the ask's
    state: `ok` or `already_done` marks it escalated; `failed` or `refused`
    leaves it `escalate`.
  - Because `standing_warns` lists warns restated by the newest observed
    checkpoint, an escalation-only checkpoint leaves the immediate next brief
    without that entry. After a failed or refused attempt, restate the warn
    with the same wording in that cycle's checkpoint; the following brief
    lists it again as `escalate`.
- Close it yourself with `orbit.notice.close` (`dedupe_key` or `id`, and a
  `reason`) in the cycle that sees the blocker cleared. You can close only
  notices this mandate's cycles posted. A warn whose `linked_task` reaches
  `done` closes itself, unless it carries `pull_request` or decision evidence,
  or `close_on_linked_done: false`.
- A workspace warn with `pull_request` evidence that matches the linked task's
  recorded PR closes on the owner's next sweep once that task is `done`,
  `archived` or `rejected`, even with `close_on_linked_done: false`. That rule
  replaces the ordinary `linked_task_done` close for such a warn. The sweep
  compares the evidence with the task's record and does not query GitHub, so
  your own proof of the live PR still applies. It leaves a warn that expires
  within two hours open.

### Automatic closure for task evidence

When one warn clears only after several local tasks finish, put one structured
`task` evidence item in the notice for each task. Leave `linked_task` unset; it
can name only one task and prevents this multi-task route from reconciling the
warn. Keep the resident key stable across cycles by naming the mandate and the
same blocker:

```json
{
  "dedupe_key": "resident:mandate-id:warn:release-work",
  "evidence": [
    {"type": "task", "value": "task-id-1"},
    {"type": "task", "value": "task-id-2"}
  ]
}
```

Replace `mandate-id` with the mandate task ID in lowercase, and replace the
task placeholders with actual local task IDs. The task-only sweep reads the
structured `evidence` list; task IDs mentioned only in the title or body are
prose, not evidence, so they cannot trigger automatic closure.

The sweep closes this kind of warn only when the evidence list is nonempty, has
no `linked_task`, contains only `task` items, and every cited task is readable
with status `done`. An empty list, an unreadable task, or any task that is still
open or otherwise not `done` leaves the warn open.

Keep this recipe for blockers proved by task completion alone. External
conditions such as a pull request, tag or URL need their own current proof; the
task-only sweep does not inspect them. Decision evidence follows a separate
reconciliation path and must be proved by the stored decision outcome (and,
for an executable decision, its applied-action record).

When a warn mixes decision evidence with task evidence, the decision path does
not check those task items. Do not rely on the multi-task recipe for a mixed
warn; verify each part of a mixed blocker before closing it.

The closure sweep runs independently of resident cycle admission. It can
reconcile an open, unexpired warn after its mandate is paused, disabled or
ended, once the relevant evidence is resolved; ending the mandate by itself
does not close its warn. This system closure does not change manual close
rights: a resident may still close only notices posted by its own mandate, so
a successor gains no new manual close authority.

Today a `warn` is read on the dashboard, in `orbit attention`, and in the
decision digest's `notices` list. The operator reads that list with
`orbit decision digest --channel <name>` on an enabled decision channel, and it
holds only warns that have stood `notice_after`. None of these is a delivery: a
person has to open one.

Automatic delivery needs a standing-notice transport, which is not built, so a
registered decision channel does not send one. Once a transport exists, a
channel sends a `warn` to the human after it has stood `notice_after`;
`notice_after = "off"` selects none, so none is sent and the digest lists none.

The brief lists the notices in scope, your own included, open ones first,
at most 20, each body cut to 600 characters. While `notices_omitted` is above
0, a missing warn may only be outside the quote: check the quote for warns you
opened before posting or closing, then confirm with `orbit.notice.list`
(`linked_task` or `author_class`, and `status` `all` to include ended rows)
and read a cut body with `orbit.notice.show`.

The cap is 10 open non-status asks
per mandate, a warn and the incident it escalated into counting as one; its mandatory status line is exempt from that count but still
counts toward the workspace-wide limit of 20 open notices. The rate remains
30 posts an hour per mandate. A refusal is a cost to record, not a reason to
drop the checkpoint.

### Re-check each open warn

A warn states a condition: a tag not yet cut, a pull request still a draft,
checks still red, a task or decision still open. Every cycle, before you
restate a warn, read that condition again; the brief's `open_warns` lists each
open warn this mandate posted, so none is missed.

1. Read the condition now, with the tool that sees it: the tag with
   `github.tag.list`, a pull request with `github.pr.state`, a branch's
   required checks with `github.ref.checks`, a task with `orbit.task.show`
   (a `task` evidence's `task_status` in the brief is already current), a
   decision with `orbit.decision`.
2. The condition no longer holds (the tag exists, the pull request merged or
   left draft, the checks pass, the task is done): close the warn with
   `orbit.notice.close` and a `reason` naming what you read, then act on what
   it unblocked. Record no `warn` action for it.
3. The condition changed but still needs the operator: re-post the same key
   with the new ask. The new wording restarts the restatement count.
4. If it still stands, carry the same checkpoint entry. Skip the notice write
   until the daily reminder. An answer alone does not prove an action ran.
   Check `resolution.act_apply.rows` or `resolution.apply` for success. Keep
   failed or uncertain actions visible with a next step, verify the target
   and never retry them automatically.
5. The read failed or was refused: the condition is unknown. Keep the warn,
   say in its body that you could not confirm it, and never restate an
   unconfirmed ask as if you had checked it.

Give a warn the evidence that names its condition (`pull_request`, `task`,
`decision`, `commit` or a `url` such as the release or tag page), so the next
cycle knows what to read.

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

Core, not you, writes an `unchanged` checkpoint when the wake is the
heartbeat alone, or the heartbeat with a sweep due in the same check, and every
skip guard holds: the wake baseline is unchanged, no deadline passed, no
maintenance notice is open, no request is open (including an open decision the
baseline still carries), and the previous checkpoint allows a skip (not
`incomplete` or `handoff`).

For a coincident sweep the sweep's attention read must also be complete —
neither degraded, truncated, nor missing a covered workspace — and its
qualifying-item digest must match the last complete digest. A failed or
incomplete sweep read starts a model cycle even when the visible items are
identical, and leaves the last complete digest in place for the next complete
read to compare against.

No model cycle starts on a skip, so you never write that outcome. A sweep due
alone still starts a cycle.

The cycle's instruction says how to carry standing state, `open-request-cap`
entries and operator asks. Notes are the cycle's delta, not a recurring status
report. The brief has no older-notes tail; read task state when you need older
detail.

A checkpoint requires the mandate's live, unexpired cycle and matching `run_id`,
and returns `{task_id, checkpoint}`. Observed authority in the record grants no
rights. A malformed record, stale cycle, or a second checkpoint for the same
cycle is refused without writes.

If you cannot checkpoint, the finalize step synthesizes an `incomplete`
checkpoint from the ledger, so the next cycle recovers rather than repeats — but
a synthesized checkpoint carries no decisions or notes, so write your own
whenever you can.

Exactly one checkpoint can be accepted per cycle. The cycle's instruction says
which refusal permits a retry (`resident_record_invalid`) and which never do
(`resident_cycle_stale`, `resident_checkpoint_exists`).

# The resident cycle: escalate and record

Contents:

- [4. Escalate by class](#4-escalate-by-class)
- [A warn that keeps standing](#a-warn-that-keeps-standing)
- [Request comment shape](#request-comment-shape)
- [5. Record refusals and capability failures](#5-record-refusals-and-capability-failures)

## 4. Escalate by class

Always escalate, without deciding:

- product scope (adding, dropping or
  reshaping a deliverable, or changing human-written acceptance criteria);
- architecture (a new dependency, persisted record, public contract or
  ADR-level choice);
- security (auth, sandboxing, secrets, security policy, or
  the disposition of a security finding);
- material cost (raising concurrency or crew tier
  beyond the mandate, or a spend the workspace treats as material);
- irreversible actions (force pushes, deleting branches or records, releases,
  tags, publishing);
- anything outside the grant, including what a relay seems
  to authorise;
- conflicts between mandates over the same files; and
- any merge
  or approval the workspace reserves for the human.

For the rest, weigh how likely the choice is wrong against the rework that
would follow before anyone noticed: a reversible choice with small rework —
decide, and record it in the checkpoint's `decisions[]` as `reversible` so
the digest lists it for veto. A choice likely wrong, or one whose rework is
large with no precedent — escalate, and keep working on whatever the question
does not block. Otherwise decide, record, and leave it awaiting veto.

Security policy and the disposition of a security finding stay with the
operator. For a decision covered by consensus policy, a seated cycle raises
on its own mandate using `gate: "consensus_decision"` and the configured
tags. A seated cycle may answer its addressed peer requests. See
[Resident consensus requests](tool-surface-decisions.md#resident-consensus-requests).

Use a separate human-crew task for an ordinary operator escalation outside
consensus policy, including a security choice on a machine-owned repair (leave
that repair on its assigned crew; raising on it is refused).

When the denied tool and targets are already known at first escalation (e.g.,
disposing of `pilot_already_landed` proposals with `orbit.task.update`, or
discarding a candidate), attach concrete `acts` (`orbit` or `script`) on the
**first** `orbit.decision` action `raise` (omit `task_id` for an `act-request`
holder; [Acts](tool-surface-decisions-acts.md)).

Do not open a plain question first only to raise a second act request after the
operator answers, and do not relay a raw `orbit` command an act can carry; the
human approval gate stays intact.

A warning posted afterwards with no returned id is not an open decision: do not
store it in `requests[]`, cite it as decision evidence, or set outcome `waiting`.
On the next wake, use the route below or record a capability failure; do not
repeat the refused repair target.

To escalate, in this order:

1. Reuse an open choice before filing. The same question (ignoring case and
   spacing), topic and option count on the same holder is one request. Raise
   `orbit.decision` action `raise` on that holder. A replay returns
   `deduplicated: true` and the same `id`, including while the open-request cap
   would refuse a new request. A different option count on that holder is
   refused until answered. Do not file another human-crew task for that question.
2. If this question has no recorded request id, read the latest checkpoint's
   `actions[]` for an entry of kind `open-request-cap` whose `subject` names a
   human-crew task id for this question. Retry the raise on that same task. The
   entry covers a refusal by any cap.
   - Do not file another human-crew task. If the cap still refuses,
     carry that same entry on this cycle's one checkpoint. One retry of that raise per
     wake. An answer frees a slot. Until then the same question still dedupes,
     and a new question stays refused.
3. Otherwise file one human-crew task related to the assignment with
   `orbit.task.add`. Discover the
   crew with `orbit config show` (a human crew has provider `human`) and
   confirm with `orbit config get crews.<name>.kind`, which answers `human`.
   Use the only human crew, or the crew the mandate names when more than one
   exists and that name's kind is `human`.
   - When none is configured, or more
     than one exists and the mandate names none of them, do not guess, do not
     read a `human_crew` field from task show, and do not assign an agent crew.
     Record that capability failure as in [Record refusals and capability failures](#5-record-refusals-and-capability-failures) and
     continue the cycle; the one checkpoint still comes at the end. The next wake retries this discovery or records the same
     failure.
4. Leave the machine-owned repair on its own crew. The human-crew task is a
   separate related task (`related_to`). Work that must not start until the
   answer lists that task in `dependencies`. `dependencies` and a `blocked_by`
   entry in `relations` represent the same admission-holding prerequisite
   edge: supply each prerequisite once, in one of the two fields, not both.
   Link anything else that does not gate admission with `related_to`.
5. Raise on that human-crew task (or omit `task_id` for concrete `acts`): a
   1–2 sentence question and 2–4 options (or one option with `acts`, which gains
   `"Leave it"`). Each option has `{label, consequence, recommended, risk_tier}`
   (one-line label/consequence, one `recommended: true` listed first; `acts`
   options are `authority`-tiered). Keep `topic` stable on retries; the filer and
   session caps apply.
6. Only an `id` the raise returns is an answerable decision. Cite it even
   when `deduplicated` is true. Write a `resident.request` comment on the
   assignment (an `orbit.task.update` comment carrying that JSON record, shaped
   as in [Request comment shape](#request-comment-shape)) with
   `decision_request` set to that id and `task` set to the human-crew task, so
   the assignment's thread shows the question without opening the human task.
   - List it in checkpoint `requests[]` too: `decision_request` is the id,
     `task` is the human-crew task, and `blocking` says whether it blocks.
     `decision_request` must be non-empty, so an entry without a returned id is
     refused. Escalations are non-blocking by default: an unanswered question
     stops only the work that depends on its answer.
     - Every escalation that needs the operator also gets a warn notice ([Status
       line and warns](resident-cycle-checkpoint.md#6-status-line-and-warns)) whose decision evidence is
       that same id.
7. When an open-request cap refuses the raise after the human task was filed
   (20 open agent-raised requests per workspace, 5 per filer, or 5 per MCP
   session; the message says nothing was raised), no new request was created
   and no request id exists. Keep the filed task.
   - Record an `actions[]` entry with kind `open-request-cap`, result
     `refused` and `subject` set to the human-crew task id (no decision
     request id exists).
   - Copy that entry forward, with the same task id in `subject` and a new key,
     on every later checkpoint until a raise on that task returns an id. The next wake uses step 2, including when no request id was recorded.
     Do not file a second human-crew task for the same question, and do not fold
     this question into a different open request.
8. A raise whose message says the target is not assigned to a human crew
   names the supported call: file a human-crew task and raise there. Do not
   retry the refused target. That call is the route the refusal names, not a
   second way around a grant refusal.

A refused raise, a warn that cites no returned id, or prose that a decision
is pending is not an answerable decision.

### A warn that keeps standing

The brief's `standing_warns` lists each warn or blocked reason the newest
observed checkpoint restated: `kind`, `subject`, `reason`,
`restated_checkpoints` and a `state`.

- `restated_checkpoints` counts the consecutive observed checkpoints carrying
  the same wording, skipping a synthesized `incomplete` checkpoint and an
  escalation-only `warn-escalation` checkpoint for the same subject: neither
  counts nor ends the streak.
- Three observed restatements with no change escalate once; never write
  "still stands" a fourth time.
- Only an ordinary observed gap restarts the count: a checkpoint you wrote
  with neither the `warn`/`blocked` entry nor a `warn-escalation` entry for
  the same subject. A reworded ask is a new ask and counts from one.

- `restated`: fewer than three. Carry on.
- `escalate`: do this cycle's one escalation, below. A `failed` or `refused`
  escalation leaves the ask here.
- `escalated`: an earlier checkpoint escalated it with result `ok` or
  `already_done`. Do not repeat it; wait for the answer.
- `covered`: an open landing-stop request already asks for the pull request
  an open warn names by a key ending in `pr-<number>` or by `pull_request`
  evidence (`detail.landing_stop_request`; see [step 6](resident-cycle-checkpoint.md#6-status-line-and-warns)). Do not raise another request or post a
  higher notice. Cite that request id in an `actions[]` entry of kind
  `warn-covered` with `subject` the warn's key and `ref` the request id. Core
  raises and closes those requests.

On `escalate`, in this order:

1. Check the act first. If it is within your own grant (`authority.rights`;
   for example a requeue under `dispatch`, see
   [resident-cycle-authority.md](resident-cycle-authority.md)), do it rather
   than escalate, record it in `actions[]` and close the warn.
2. Otherwise raise one `orbit.decision` above; for a known Orbit write or script
   outside your grant, attach concrete `acts` on that first raise instead of
   relaying a command or opening a plain ask, and cite its id in warn `evidence`.
   Where no decision or act fits, re-post the notice at `incident` under
   `resident:<mandate id, lowercase>:escalated:<blocker>`. For a blocked reason
   with nobody to ask yet, raise to whoever can clear it or comment on the blocker.
3. Record it in this cycle's checkpoint as an `actions[]` entry of kind
   `warn-escalation`, `subject` the same key (or task id) as the `warn` or
   `blocked` entry, `ref` the decision id or the escalated notice's key. Keep
   the `warn` or `blocked` entry in that checkpoint too, as in every cycle the
   ask stands.
   - Only `ok` or `already_done` entries keep the next cycles from escalating
     again, under the counting rules above: only an ordinary observed gap
     restarts the count, and a reworded ask counts from one.

### Request comment shape

Step 6 writes this record as an `orbit.task.update` comment on the assignment.
Copy it and replace each value with one from your brief or from the raise. All
twelve keys are required, and an unknown key is refused.

```json
{
  "kind": "resident.request",
  "schema": 1,
  "mandate": "TASK-1",
  "cycle": "rcy-example",
  "id": "export-column",
  "decision_request": "DR-example",
  "task": "TASK-2",
  "class": "product_scope",
  "question": "Drop the export column from this release, or keep it and move the date?",
  "recommended": "Drop",
  "blocking": false,
  "blocks": []
}
```

- `kind` is `resident.request` and `schema` is `1`.
- `mandate` is this assignment's own task id, the task the comment is written
  on. Any other id is refused.
- `cycle` is the live cycle id from the brief. A stale cycle is refused.
- `id` is the stable resident request ID for the question: unique within the
  assignment, not the cycle, and chosen when the question is first raised (for
  example `export-column`). Repeat the same value in each later cycle while the
  question stays open, and on the checkpoint entry below.
  - Never reuse a bare cycle label such as `q1` for another question: answers
    are matched to requests by this `id` across the assignment's history, so a
    reused `id` attaches a prior human quote to the new question.
- Build the comment from the returned decision object, including when
  `deduplicated` is true: set `decision_request` to `id`, `question` to
  `summary`, and `recommended` to the `label` matching `recommended` in
  `answers[]` (never the retry's submitted text or an invented id). A relay
  answering it should pass `decision_request` as `request_id`.
- `task` is the human-crew task that holds the decision, not the repair.
- `class` is one of the eight values below.
- `blocking` is `true` only when the question must stop work the checkpoint
  lists. Escalations are non-blocking by default.
- `blocks` lists the task ids that wait on the answer, or `[]` when none do.

For example, the first raise returns these decision fields:

```json
{
  "id": "DR-example",
  "summary": "Drop the export column?",
  "answers": [
    {"id": "drop", "label": "Drop"},
    {"id": "keep", "label": "Keep"}
  ],
  "recommended": "drop"
}
```

A retry with the same normalized question and topic submits `Keep` as
recommended, but returns the original decision with `deduplicated: true`. The
comment still uses `decision_request: "DR-example"`,
`question: "Drop the export column?"`, and `recommended: "Drop"`, taken from
that returned decision.

Accepted `class` values, one per escalation class in section 4:

- `product_scope`: a deliverable is added, dropped or reshaped, or
  human-written acceptance criteria change.
- `architecture`: a new dependency, persisted record, public contract or
  ADR-level choice.
- `security`: auth, sandboxing, secrets, security policy, or the disposition
  of a security finding.
- `material_cost`: concurrency or crew tier goes beyond the mandate, or a
  spend is material.
- `irreversible`: force pushes, deleting branches or records, releases, tags,
  publishing.
- `authority`: anything outside the grant, including what a relay seems to
  authorise.
- `cross_mandate_conflict`: mandates conflict over the same files.
- `human_reserved`: a merge or approval the workspace reserves for the human.

Write the spelling exactly as shown. `product-scope` and any other spelling
are refused. `routine` and `reversible` are valid only for a checkpoint's
`decisions[].class`, not for a request.

Add the same question to the checkpoint's `requests[]` with the same `id`,
`decision_request` and `task`:

```json
{"id": "export-column", "decision_request": "DR-example", "task": "TASK-2", "blocking": false}
```

Across cycles, the same open question keeps `export-column` in each cycle's
`requests[]`. A different question raised in a later cycle, such as which export
format to ship, takes a new `id` that no earlier request on this assignment used
(`export-format`), not `export-column` or a bare cycle label such as `q1`.

The answer surface is the decision request, not this comment. The comment and
checkpoint entry only index its id, so do not raise a second decision for the
same question.

## 5. Record refusals and capability failures

Record a capability failure as an `actions[]` entry with kind
`capability-failure` and result `failed`. `subject` is one line naming the
failure and, for a named refusal, its code and message:
`capability failure: no human crew configured`,
`capability failure: ambiguous human crew`, or
`capability failure: capability_denied; <message>`.

The open-request cap is an `actions[]` entry with kind `open-request-cap`,
result `refused` and the human-crew task id as `subject`, as in
[Escalate by class](#4-escalate-by-class). Carry that entry forward until the
raise on that task returns an id. Dropping it on a later checkpoint leaves the
next wake with no request id and no task id. Something that broke or
contradicted an assumption is also friction (`orbit.friction` action `add`).

Steps 6 and 7, the status line, warns and the checkpoint, are in [resident-cycle-checkpoint.md](resident-cycle-checkpoint.md).

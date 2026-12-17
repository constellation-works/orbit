# Request comment shape and refusal records

Contents:

- [Request comment shape](#request-comment-shape)
- [Record refusals and capability failures](#5-record-refusals-and-capability-failures)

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
[Escalate by class](resident-cycle-escalate.md#4-escalate-by-class). Carry that entry forward until the
raise on that task returns an id. Dropping it on a later checkpoint leaves the
next wake with no request id and no task id. Something that broke or
contradicted an assumption is also friction (`orbit.friction` action `add`).

Steps 6 and 7, the status line, warns and the checkpoint, are in [resident-cycle-checkpoint.md](resident-cycle-checkpoint.md).

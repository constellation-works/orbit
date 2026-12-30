---
title: Task Closure — Decisions
owner: claude
created_date: 2026-12-23
updated_date: 2026-12-24
last_validated: 2026-12-23
status: Accepted
feature: task-closure
doc_role: decisions
type: design
summary: "A merge closes a task when what landed is the approved head, and a criterion never holds the close"
tags: [task-closure, delivery, review-gate]
paths: ["crates/orbit-core/src/app/task/external_merge/**"]
related_features: [review-gate, activity-job, human-decision-channel, distributed-drain, operator-act]
related_artifacts: [ORB-39798, ORB-37981, ORB-41497, ORB-41498]
---

# Task Closure — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions).

The entry below was approved with the design on 2026-12-24 ([ORB-39798]), before anything was
built. The five choices and their answers are in the
[design](2_design.md#10-choices-for-the-operator).

## A merge closes a task on the approved head, and a criterion never holds the close

**Recorded:** 2026-12-24 · [ORB-39798]
**Principles:** CP-1 over CP-4: a doubtful head stays open with one typed reason, at the cost of one more operator act after a hand repair. CP-3 and CP-6: the merged head and the owed criteria are settled apart, and every route that closes from a merge keeps that split. CP-4 over CP-5: a merged task is not held open on an owed criterion, which a follow-up task keeps, at the cost of a close that no longer proves every criterion met.

### Context

A merged pull request often left its task open: Orbit knew no pull request for it, the merged
head was not the reviewed one, or a criterion was partly met. A person then closed the task by
hand, with a sentence as the only proof that what landed was what was approved.

The alternative was to keep the hold and make the close by hand quicker. It would have kept two
questions in one act: whether the approved head landed, and whether everything asked for is met.

### Decision

Orbit closes a task when its pull request merged and what landed is the approved head, refreshed
from the base at most. Any doubt about that leaves the task open with one typed reason. What a
criterion still owes never decides the close; it is settled afterwards. A new route that closes
a task from a merge, and a new kind of owed evidence, follow the same split.

### Consequences

- Every close from a merge carries its comparison, so it can be read later.
- An unmet criterion becomes a follow-up task and is not forgotten with the close.
- Cost: a closed task no longer means that every criterion is met. Whoever needs that must also
  read what the task still owes.
- Cost: a pull request the operator repairs by hand and merges closes its task only after the
  operator approves the merged head, which is one more act.

## December 30, 2026 — An existing merge closes the delivered version

The operator decided:

> I approved ORB-43704 and retried the landing but still failing. I think this is a pointless ceremony. if the PR is already merged, then the task should just close automatically. security tagged tasks are already excluded from auto merge. so merged PR indicates it was approved and landed.

The owner closes on proof of the delivered version and target. An open operator decision and an unverified merged version each keep the task open. A merge past a standing hold is recorded in task history. The merge is the reason for releasing a leftover claim or handoff, and outstanding criteria go to an idempotent follow-up.

## Task References

- [ORB-39798] — asks for a governed way to close a task whose merged head was repaired by hand
- [ORB-41497], [ORB-41498] — build steps 1 and 2
- [ORB-37981] — records the operator's decision that an unmet criterion becomes a follow-up task

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

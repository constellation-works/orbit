---
title: Task Closure — Decisions
owner: claude
created_date: 2026-12-23
updated_date: 2026-12-23
last_validated: 2026-12-23
status: Draft
feature: task-closure
doc_role: decisions
type: design
summary: "Decisions of the task-closure design; none is recorded until the operator has decided the rule and its first steps"
tags: [task-closure, delivery, review-gate]
paths: ["crates/orbit-core/src/app/task/external_merge/**"]
related_features: [review-gate, activity-job, human-decision-channel, distributed-drain, operator-act]
related_artifacts: [ORB-39798, ORB-37981]
---

# Task Closure — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions).

No decision is recorded yet. The choices this design leaves to the operator are listed in the
[design](2_design.md#10-choices-for-the-operator).

## Task References

- [ORB-39798] — asks for a governed way to close a task whose merged head was repaired by hand
- [ORB-37981] — records the operator's decision that an unmet criterion becomes a follow-up task

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

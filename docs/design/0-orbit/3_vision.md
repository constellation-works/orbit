---
title: Orbit — Vision
owner: claude
created_date: 2026-12-06
updated_date: 2026-12-07
last_validated: 2026-12-07
status: Draft
feature: 0-orbit
doc_role: vision
type: design
summary: "The outcome Orbit is building towards, as a proposal for the owner: a backlog handed over comes back as landed, reviewed, traceable changes without being watched, and Orbit gets better and cheaper at it from its own record as models change, by changes it proves and the operator can inspect."
tags: [orbit, project-design, vision]
related_artifacts: [ORB-33383, ORB-33455, ORB-33832]
---

# Orbit — Vision

A direction, not a commitment. This is the compass for the project: feature designs may change shape, and they should keep moving this way. It is a proposal written for the owner's review, and nothing here is approved to build. What is built today is in [`2_design.md`](./2_design.md).

The owner asked to keep the vision at the level of a high-level picture [ORB-33455], and then to widen it from delivery without supervision to a system that improves on its own results [ORB-33832]. The second and third parts of the outcome below are that widening, and they are a proposal.

## 1. The outcome

**Agents write. Orbit delivers.** Taken to its end: an engineer hands Orbit a backlog and gets back landed, reviewed, traceable changes, at the pace the agents can write and within the cost and risk the engineer set, without watching it happen. The operator decides what is worth doing and whether it may start. Orbit does the rest and can show its work for every step.

**Models change. Orbit learns.** A model is rented, and a better one arrives every month. What an engineer owns is the experience of their own work: what was asked, what was tried, what it cost and how it turned out. Orbit keeps that record for every task, and taken to its end the record is what the system runs on. The operator says what good work is and what it may cost. Orbit finds the way to produce it with whatever models exist that month: which agent gets which work, what each one is told, how much checking a change needs. A new model is absorbed and not migrated to. Orbit finds out what it does well, gives it that work and rewrites its own instructions to fit, and it is better at delivering next month than this month without being tuned by hand.

**Orbit improves itself the way it delivers.** Every change Orbit makes to how it works is held to the loop its agents' changes are held to: proposed, tested against what happened, admitted by the operator or within bounds the operator set, recorded, and undone when the result does not hold. A failure that repeats becomes a check that cannot be skipped, and a rule that no longer changes a result is removed. Nothing learned leaves the operator's machine, and none of it is a black box: for anything Orbit does differently today, the record shows what it learned and from which work.

The end of it is an engineering practice that compounds. Models will keep being replaced. What was learned about the work stays, and it is the part that grows in value.

## 2. Open Questions

1. How far can review move after landing before the follow-up work it creates costs more than the queue time it saved?
2. What is the unit of unattended coordination: a resident per workspace, a resident per mandate, or something created per incident?
3. Where is the line between the core and a plugin? The task record and friction are core because every feature links to them. Which measurement and interpretation features belong outside?
4. One owner host holds the store. What does Orbit promise while that host is down ([`owner-failover`](../_archived/owner-failover/1_overview.md))?
5. Which contracts freeze at 1.0: the task record, the tool surface, the state on disk ([`state-compatibility`](../state-compatibility/1_overview.md))?
6. What stands for good work? Each measure Orbit has is partial: a regression found later, a repair, a review finding. Several are an agent's own label, and an agent's report is a claim.
7. Can learning pay for itself? A trial spends tokens that deliver nothing, a result arrives days after a change lands, one kind of work yields few cases a month, and a model may be replaced before a trial on it ends.
8. What carries over when a model is replaced: the instruction, the choice of work it is given, or only the measurements?
9. What may Orbit change about itself on its own, and what waits for the operator? A change to an instruction is a change to every later result ([operator admission](../../principles/05-operator-admission.md)).
10. What stops a system that optimizes a measure from trading away what the measure does not see: the record, an independent review, code a person can still read?

## 3. References

- [Positioning](../../principles/01-positioning.md) and the other [principles](../../principles/CONVENTIONS.md).
- [`resident-orchestrator`](../resident-orchestrator/1_overview.md), [`standing-residents`](../standing-residents/1_overview.md) and [`standing-drain`](../standing-drain/1_overview.md): the current work on running without a person.
- [`operator-attention`](../operator-attention/1_overview.md) and [`human-decision-channel`](../human-decision-channel/1_overview.md): how the operator is called back.
- [`experiments`](../experiments/1_overview.md) and [`model-ranking`](../model-ranking/1_overview.md): how Orbit measures itself.
- [`agent-scorecards`](../agent-scorecards/1_overview.md), [`task-risk`](../_archived/task-risk/1_overview.md), [`eval-harness`](../_archived/eval-harness/1_overview.md) and [`friction`](../friction/1_overview.md): the records and measures that learning would stand on.
- [L12. Measure what seems obviously helpful](./references/lessons/L12-measure-what-seems-obviously-helpful.md) and [L09. A rule that keeps being broken needs a gate](./references/lessons/L09-a-rule-that-keeps-being-broken-needs-a-gate.md): what the project has already learned about tuning itself.

## Task References

- [ORB-33383] — wrote the project design.
- [ORB-33455] — narrowed the vision to the high-level picture at the owner's request.
- [ORB-33832] — widened the outcome to a system that learns from its own record, at the owner's request.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

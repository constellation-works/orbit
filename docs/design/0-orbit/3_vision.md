---
title: Orbit — Vision
owner: claude
created_date: 2026-12-06
updated_date: 2026-12-06
last_validated: 2026-12-06
status: Draft
feature: 0-orbit
doc_role: vision
type: design
summary: "The outcome Orbit is building towards, as a proposal for the owner: a backlog handed over comes back as landed, reviewed, traceable changes without being watched, with the operator asked only for the decisions that are theirs."
tags: [orbit, project-design, vision]
related_artifacts: [ORB-33383]
---

# Orbit — Vision

A direction, not a commitment. This is the compass for the project: feature designs may change shape, and they should keep moving this way. It is a proposal written for the owner's review, and nothing here is approved to build. What is built today is in [`2_design.md`](./2_design.md).

## 1. The outcome

**Agents write. Orbit delivers.** Taken to its end: an engineer hands Orbit a backlog and gets back landed, reviewed, traceable changes, at the pace the agents can write and within the cost and risk the engineer set, without watching it happen. The operator decides what is worth doing and whether it may start. Orbit does the rest and can show its work for every step.

## 2. Who it is for

One engineer driving many agents against real code, who will not trade engineering rigor for throughput. [Positioning](../../principles/01-positioning.md#who-orbit-is-for) holds the full answer and this vision does not widen it.

## 3. What it is not

- **Not autonomy without admission.** Running unattended means the operator is not watching, not that the operator has stopped deciding. Agents still propose and the operator still admits ([operator admission](../../principles/05-operator-admission.md)).
- **Not a team product.** No cross-engineer aggregation, tenancy or access roles.
- **Not a cloud.** No hosted service, no telemetry, no provider keys held by Orbit.
- **Not an agent framework or a general workflow engine.** Orbit governs what coding agents do for the operator.

The complete list is in [Positioning](../../principles/01-positioning.md#what-orbit-is-not-for).

## 4. What done looks like

Each line is something an operator could observe.

1. **A ready backlog drains by itself.** Nobody restarts a drain after a deploy, a window end or a failed run. Work that cannot proceed says why and who it waits on.
2. **Every landed change answers what, why and who from the record alone.** No one has to be asked, and no step relies on a session that has ended.
3. **The operator is asked only for what is theirs.** One view lists every decision waiting on a person, with a recommendation, and it is empty when nothing is.
4. **Scale does not change the loop.** Adding a host, a provider or a plugin adds capacity or a capability. It adds no second way for a change to land.
5. **Orbit knows how well it works.** Its own numbers (acceptance, rework, escaped regressions, cost per landed task) say which crew to give a task to and whether a change to Orbit helped.

## 5. The smallest version that proves it

Orbit's own repository, run this way for a week: residents keep the backlog draining across the hosts, the operator reads one attention view each morning and answers what is there, and at the end of the week the record alone explains every change that landed and every task that did not. If that week needs a person to restart, untangle or reconstruct anything, the gap it shows is the next thing to build.

## 6. What would change the direction

- Unattended delivery lands changes that are accepted less often, or regress more often, than supervised delivery, measured as an experiment and not argued.
- Provider CLIs stop allowing supervised subprocess execution, which is what Orbit runs on.
- Keeping the record complete costs more than the work it records.

## 7. Open Questions

1. How far can review move after landing before the follow-up work it creates costs more than the queue time it saved?
2. What is the unit of unattended coordination: a resident per workspace, a resident per mandate, or something created per incident?
3. Where is the line between the core and a plugin? The task record and friction are core because every feature links to them. Which measurement and interpretation features belong outside?
4. One owner host holds the store. What does Orbit promise while that host is down ([`owner-failover`](../owner-failover/1_overview.md))?
5. Which contracts freeze at 1.0: the task record, the tool surface, the state on disk ([`state-compatibility`](../state-compatibility/1_overview.md))?

## 8. References

- [Positioning](../../principles/01-positioning.md) and the other [principles](../../principles/CONVENTIONS.md).
- [`resident-orchestrator`](../resident-orchestrator/1_overview.md), [`standing-residents`](../standing-residents/1_overview.md) and [`standing-drain`](../standing-drain/1_overview.md): the current work on running without a person.
- [`operator-attention`](../operator-attention/1_overview.md) and [`human-decision-channel`](../human-decision-channel/1_overview.md): how the operator is called back.
- [`experiments`](../experiments/1_overview.md) and [`model-ranking`](../model-ranking/1_overview.md): how Orbit measures itself.

## Task References

- [ORB-33383] — wrote the project design.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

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
summary: "The outcome Orbit is building towards, as a proposal for the owner: a backlog handed over comes back as landed, reviewed, traceable changes without being watched, with the operator asked only for the decisions that are theirs."
tags: [orbit, project-design, vision]
related_artifacts: [ORB-33383, ORB-33455]
---

# Orbit — Vision

A direction, not a commitment. This is the compass for the project: feature designs may change shape, and they should keep moving this way. It is a proposal written for the owner's review, and nothing here is approved to build. What is built today is in [`2_design.md`](./2_design.md).

The owner asked to keep the vision at the level of a high-level picture [ORB-33455].

## 1. The outcome

**Agents write. Orbit delivers.** Taken to its end: an engineer hands Orbit a backlog and gets back landed, reviewed, traceable changes, at the pace the agents can write and within the cost and risk the engineer set, without watching it happen. The operator decides what is worth doing and whether it may start. Orbit does the rest and can show its work for every step.

## 2. Open Questions

1. How far can review move after landing before the follow-up work it creates costs more than the queue time it saved?
2. What is the unit of unattended coordination: a resident per workspace, a resident per mandate, or something created per incident?
3. Where is the line between the core and a plugin? The task record and friction are core because every feature links to them. Which measurement and interpretation features belong outside?
4. One owner host holds the store. What does Orbit promise while that host is down ([`owner-failover`](../owner-failover/1_overview.md))?
5. Which contracts freeze at 1.0: the task record, the tool surface, the state on disk ([`state-compatibility`](../state-compatibility/1_overview.md))?

## 3. References

- [Positioning](../../principles/01-positioning.md) and the other [principles](../../principles/CONVENTIONS.md).
- [`resident-orchestrator`](../resident-orchestrator/1_overview.md), [`standing-residents`](../standing-residents/1_overview.md) and [`standing-drain`](../standing-drain/1_overview.md): the current work on running without a person.
- [`operator-attention`](../operator-attention/1_overview.md) and [`human-decision-channel`](../human-decision-channel/1_overview.md): how the operator is called back.
- [`experiments`](../experiments/1_overview.md) and [`model-ranking`](../model-ranking/1_overview.md): how Orbit measures itself.

## Task References

- [ORB-33383] — wrote the project design.
- [ORB-33455] — narrowed the vision to the high-level picture at the owner's request.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
title: Performance admission — Overview
owner: codex
created_date: 2026-12-04
updated_date: 2026-12-05
status: Accepted
stage: parked
next: "Not pursued 2026-12-05. STD-15 governs; each repository sets its own budget."
feature: performance-admission
doc_role: overview
type: design
summary: Why performance findings need a certified design and a bounded measurement lane.
tags: [performance-admission]
related_artifacts: [ORB-32041]
---

# Performance admission — Overview

**Not pursued · 2026-12-05.** The operator certified the design, then declined the Orbit runtime enforcement. [STD-15@1](https://github.com/constellation-works/constellation/blob/d6a18724e17bdacf3c6124b6dfd7aa95850a7f26/docs/standards/STD-15-performance-work/STD-15.md) governs performance work. Each repository sets its own measurement budget. The design is retained as a record of the proposal.

## 1. Motivation

The fixture leaf for ORB-31442 occupied a worker for 3 h 20 min. Doctor output parity passed, but sampling had produced no timing result when the operator stopped the run. The readiness leaf for ORB-31416 took 5 h 11 min overall. One measured restore of its 40 GB fixture took 69 min 6 s. That leaf also implemented and profiled a change across 19 files. Wall time spent in the worker and time spent measuring the candidate answer different questions.

## 2. Core Concepts

- A **finding** describes the affected user operation, observed cost, measurement conditions and uncertainty. Discussion can conclude that the cost is acceptable.
- A **certified design** identifies the accepted document revision and the operator decision covering the solution, scope and evidence plan.
- A **measurement** evaluates a pinned implementation against the approved baseline and control. Its time allowance covers preparation through cleanup. A timed-out or incomparable run returns an inconclusive result.

## 3. At a Glance

| Concern | Design or existing procedure | Task |
| --- | --- | --- |
| Approval and execution entry points | [Design §§1–2](2_design.md#1-from-observation-to-implementation) | ORB-32041 |
| Measuring a candidate | [Design §3](2_design.md#3-bounded-measurement) and [RB-13](../../runbooks/RB-13-perf-timing-protocol.md) | ORB-32041 |
| Why choose a workspace rule | [Decisions](4_decisions.md) | ORB-32041 |

## Task References

- ORB-32041 — designed and obtained operator certification for the proposal.
- ORB-31442 — acquired the fixture and checked parity; sampling remained incomplete.
- ORB-31416 — implemented and profiled readiness changes and measured restore time.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

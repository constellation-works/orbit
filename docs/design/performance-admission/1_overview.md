---
title: Performance admission — Overview
owner: codex
created_date: 2026-12-04
updated_date: 2026-12-05
status: Accepted
stage: designing
next: "Captain reviews the proposed approval-binding implementation (ORB-32052)."
feature: performance-admission
doc_role: overview
type: design
summary: Why performance findings need a certified design and a bounded measurement lane.
tags: [performance-admission]
related_artifacts: [ORB-32041]
---

# Performance admission — Overview

Orbit's performance sweep finds slow operations. This proposal keeps those observations available for discussion, requires approval of the solution before execution, and measures the finished candidate in a separately budgeted lane.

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

- ORB-32041 — design and operator certification.
- ORB-31442 — fixture acquisition, strict parity and incomplete sampling.
- ORB-31416 — readiness implementation, profile and restore timing.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

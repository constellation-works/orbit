---
title: Performance admission — Decisions
owner: codex
created_date: 2026-12-04
updated_date: 2026-12-19
status: Deprecated
feature: performance-admission
doc_role: decisions
type: design
summary: Why the workspace should enforce certified scope and meter the complete measurement.
tags: [performance-admission]
related_artifacts: [ORB-32041]
---

# Performance admission — Decisions

**Not pursued · 2026-12-05.** After certifying the design, the operator chose [STD-15@1](https://github.com/constellation-works/constellation/blob/d6a18724e17bdacf3c6124b6dfd7aa95850a7f26/docs/standards/STD-15-performance-work/STD-15.md) with repository-specific budgets. The entry below records the earlier choice that led to the [design](2_design.md).

## Workspace enforcement for optimization and measurement

**Recorded:** 2026-12 · ORB-32041

### Context

A manual hold prevented further admissions after implementation shifts spent hours preparing performance fixtures. The operator considered retaining manual review as the sole control (option A), or enforcing the accepted design and measurement budget at workspace admission (option B). The operator selected B for design.

### Decision

When performance work can occupy a worker, discuss the solution and evidence plan first. Bind execution to the certified scope on every admission route. Charge the complete measurement to one budget even if multiple commands, claims or attempts perform it. Keep larger studies available through a separate capacity decision.

### Consequences

- A sweep can surface a slow operation immediately while the operator decides whether fixing it warrants implementation and measurement.
- Cost: even a small optimization needs a reviewable design reference. A decision within an existing feature design can keep that review short.
- Cost: a realistic fixture may exceed the normal budget before producing samples. An exceptional study consumes explicitly scheduled capacity.

## Task References

- ORB-32041 — recorded the workspace policy direction and drafted the design.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

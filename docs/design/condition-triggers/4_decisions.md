---
title: Condition Triggers — Decisions
owner: claude
created_date: 2026-11-28
updated_date: 2026-11-29
status: Draft
feature: condition-triggers
doc_role: decisions
type: design
summary: "Decisions: the per-evaluation cost limit is an Orbit-owned estimate, not a cel evaluator budget"
tags: [condition-triggers, automation-triggers, routines, auto-tasks, scheduling, cel]
---

# Condition Triggers — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

## Per-evaluation cost limit is an Orbit-owned estimate

**Recorded:** 2026-11 · [ORB-30462]
**Code anchors:** `crates/orbit-automation/src/condition/cost.rs::estimate`, `crates/orbit-automation/src/condition/evaluate.rs::resolve`

### Context

[2_design.md §4](./2_design.md) commits to a per-evaluation cost limit as the backstop behind the load-time size, node and nesting caps. The `cel` 0.15 evaluator has no budget, step counter or deadline: `Value::resolve` runs an expression to completion. The load-time caps bound the expression's shape, not the facts it reads, so a task with a very long `task.tags` or `task.dependencies` list under two nested comprehensions costs the square of that length.

### Decision

Price each expression against its facts before evaluating it, and evaluate only within the limit. Cost counts AST nodes, with a comprehension's body charged once per element of the list it ranges over (real length for a fact path, element count for a literal, source length for a `map` or `filter`, the sum for a `+`). Over `MAX_EVALUATION_COST` the expression is not evaluated and reads `unknown`, which neither fires, re-arms nor opens a guard. Every route evaluates through `resolve`: truth, closest-miss clauses, the explain tree, guards and job waits.

Rejected: a load-time-only bound (it cannot see list lengths, so it either refuses real tasks or bounds nothing), a wall-clock timeout (it makes the verdict depend on host load, so a replay differs), and a fork of `cel` with a step counter (a standing maintenance cost for a bound the estimate already gives).

### Consequences

- The same facts give the same verdict on every host and replay, and explain names the limit that was exceeded.
- Cost: the estimate is a worst case that ignores short-circuiting, so an expression that would have stopped early over a long list is still `unknown`. It also prices only what Orbit's checked subset can express; admitting a new function or macro requires pricing it in `cost.rs`.

## Task References

- [ORB-30462] — bounded each evaluation with an estimated cost limit that fails closed

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

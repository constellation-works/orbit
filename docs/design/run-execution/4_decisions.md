---
title: "Run execution boundaries — Decisions"
type: design
owner: codex
created_date: 2026-12-20
updated_date: 2026-12-21
status: Accepted
feature: run-execution
doc_role: decisions
summary: "Standing rules for run execution: a boundary is rebuilt for a shown defect and never for a layout, and ordinary step progress carries no version check."
tags: [run-execution]
---

# Run execution boundaries — Decisions

Record non-obvious decisions here by title. Superseded decisions stay in place. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule. The owner approved both entries with the design on 2026-12-21 ([ORB-39838]).

## A boundary is rebuilt for a shown defect, never for a layout

**Recorded:** 2026-12-21 · [ORB-39838]
**Principles:** CP-4 over CP-3: a uniform layout is worth less than the conflicts and review it costs when nothing is wrong.

### Context

The first draft moved the job engine, the run application and the host adapter into new trees. The first 14 tasks showed where the value was. Tying a write to a live, authorized run exposed real defects: a host bound to no run could move the landing branch, and a cancelled run could still commit. Moving files exposed none.

### Decision

Rebuild a boundary when someone can name what crosses it wrongly today. Look for the defect first, with a read-only probe if needed. Do not move working code to match a diagram. This applies to every later proposal to restructure the engine or the run application.

The alternative was to finish the full layout, so that folder names show the boundaries.

### Consequences

- Eleven of the twenty open tasks were dropped, and two were folded into others.
- A guard protects a rule that already holds.
- Cost: the job executor and the action dispatcher still receive the whole host, so only review can catch a new misuse there.
- Cost: a reader cannot infer the boundaries from the folders and has to read the design.

## Ordinary step progress carries no version check

**Recorded:** 2026-12-21 · [ORB-39838]
**Principles:** CP-1 over CP-3: an operator's stop must never make a healthy step fail, so the check is not uniform.
**Code anchors:** `crates/orbit-runtime/src/stored/job_runs/state.rs::update_run_state`, `crates/orbit-core/src/adapter/engine_host/runtime_host/checkpoints.rs::checkpoint_step`

### Context

`checkpoint_step` writes without comparing the version it last read, which looks like a missing guard. Run state is one document that operators, steering, child dispatches and the engine all write to while the run is going.

### Decision

A step rereads the document and changes it in one transaction, and is refused only when the run has finished. A version check belongs only in seeding a new run or settling a recovery, and it compares only the fields that decision used.

The alternative was an expected version on every write.

### Consequences

- A stop, a limit change or a steering note never fails the next step.
- Code that writes the whole document from an earlier read is a defect.
- Cost: two engine workers wrongly running the same run would not be caught here. The start lock and the finished-run check have to prevent that.

## Task References

- [ORB-39838] — tracks the migration and records the approved scope.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

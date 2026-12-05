---
title: Process Inventory — Decisions
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-05
last_validated: 2026-12-05
status: Draft
feature: process-inventory
doc_role: decisions
type: design
summary: "Decision log for the process inventory: liveness is read from the participant registry lock, not a second process table"
tags: [process-inventory]
paths: ["crates/orbit-common/src/fs/generation/registry.rs", "crates/orbit-common/src/process/identity.rs"]
related_features: [process-inventory]
related_artifacts: [ORB-32340]
---

# Process Inventory — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

## Process liveness is read from the participant registry lock

**Recorded:** 2026-12 · [ORB-32340]

### Context

A feature that shows which Orbit processes are alive can keep its own rows, each a pid
with a start-identity token probed on every read, or read the generation participant
registry, where each process holds a lock on its own record. The first revision of this
proposal chose its own rows.

### Decision

A feature that needs to know which Orbit processes are alive reads the participant
registry and keeps no process table of its own. It never writes or collects registry
records. A pid with a start-identity token is recorded only for a process that cannot be
a participant, such as a child that is not an Orbit binary. The operator settled this
for the process inventory, and it applies to any later reader of process liveness.

### Consequences

- There is one list of live Orbit processes. The inventory stores only endpoints
  ([2_design.md §3](./2_design.md#3-records)).
- Cost: the reader inherits the registry's coverage and its owner. A process that cannot
  write under its authority root is unlisted, and a change made for upgrade admission
  changes what the inventory can see.

## Task References

- [ORB-32340] — the advisor record in which the operator asked for this proposal

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

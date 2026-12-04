---
title: "SQLite task store — Decisions"
owner: codex
created_date: 2026-12-03
updated_date: 2026-12-03
status: Draft
feature: task-store-sqlite
doc_role: decisions
type: design
summary: "Proposed rule for changing authority during each phase of the task-store migration."
related_features: [task-artifacts, mid-run-steering, task-publication, state-compatibility]
---

# SQLite task store — Decisions

This proposal records the constraint future migration phases inherit.

## Give each migrated field one authoritative store at a time

**Recorded:** December 2026, proposed for ORB-28173.

### Context

An incremental move could keep live file and SQL writers indefinitely and repair discrepancies later. For an append, repair would need to decide which ordering a client already saw and which operator comments a running task has consumed.

### Decision

For each new phase, copy and verify under an explicit maintenance boundary, then switch authority with a durable epoch. Generate interchange records from the active store. A reader encountering an unsupported or inconsistent epoch stops before it can choose the wrong source.

### Consequences

A watermark or receipt has one interpretation across an upgrade. Cost: an operator must schedule a maintenance window, retain a matched backup and fence long-lived clients that predate the epoch protocol.

## Task References

- ORB-28173 applies this rule to event and comment streams.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

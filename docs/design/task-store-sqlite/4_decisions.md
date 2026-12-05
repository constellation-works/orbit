---
title: "SQLite task store — Decisions"
owner: codex
created_date: 2026-12-03
updated_date: 2026-12-05
status: Accepted
feature: task-store-sqlite
doc_role: decisions
type: design
summary: "Rules for changing storage authority and verifying imported steering guidance."
related_features: [task-artifacts, mid-run-steering, task-publication, state-compatibility]
---

# SQLite task store — Decisions

This records the constraint future migration phases inherit.

## Give each migrated field one authoritative store at a time

**Recorded:** December 2026 · [ORB-28173]

### Context

An incremental move could keep live file and SQL writers indefinitely and repair discrepancies later. For an append, repair would need to decide which ordering a client already saw and which operator comments a running task has consumed.

### Decision

For each new phase, copy and verify under an explicit maintenance boundary, then switch authority with a durable epoch. Generate interchange records from the active store. A reader encountering an unsupported or inconsistent epoch stops before it can choose the wrong source.

### Consequences

A watermark or receipt has one interpretation across an upgrade. Cost: an operator must schedule a maintenance window, retain a matched backup and fence long-lived clients that predate the epoch protocol.

## Require authenticated confirmation for unverifiable imported guidance

**Recorded:** 2026-12-05 · [ORB-28173]

### Context

The original pending-set requirement assumed legacy author labels could be traced to authenticated writes. The owner considered attesting a sealed legacy snapshot and its pending set before cutover, or deferring the migration until a separate provenance design could resolve the ambiguity.

### Decision

Retain every legacy row and watermark. A human-labelled legacy comment row has verified provenance when the store can show an authenticated owner write for that specific row. Withhold human-labelled legacy comment rows without verified provenance from operator steering, including any human-labelled legacy comment row the store cannot classify. Surface every withheld row that was pending before migration for owner review. Verified pending guidance stays eligible under the existing rules. The authenticated owner confirms specific guidance by appending a new comment at a new log position. Ordinary steering delivers that new comment at most once under existing rules. The original withheld row stays in history and out of the pending set, and existing watermarks are never moved backward.

### Consequences

The streams can migrate with all history intact. Cost: The owner may need to confirm guidance that could previously be selected. Cutover verification must account for each withheld pending row.

## Task References

- [ORB-28173] applies this rule to event and comment streams.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

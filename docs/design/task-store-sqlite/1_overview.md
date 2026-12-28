---
title: "SQLite task store — Overview"
id: DS-76
owner: codex
created_date: 2026-12-03
updated_date: 2026-12-23
status: Accepted
stage: building
next: "ORB-28173: resolve access, confirmation and restore gaps; verify managed access"
feature: task-store-sqlite
doc_role: overview
type: design
summary: "Move task events and comments into the owner task registry, one storage phase at a time."
related_features: [task-artifacts, mid-run-steering, task-publication, state-compatibility]
---

# SQLite task store — Overview

Orbit currently appends history and comments to files and updates task indexes separately. This proposal gives those two ordered streams and their task-index changes one commit point. A task detail read, an export and a steering checkpoint should all agree on the same committed prefix.

## 1. Motivation

An event can explain the status shown on a board. A comment can steer a running agent. Losing either after reporting a successful change is more consequential than losing a rebuildable projection. The owner already has an SQLite registry where it allocates IDs, binds tasks to workspaces and maintains listing fields.

## 2. Core concepts

- The **owner partition** is the task store's workspace binding. It is resolved by the owner, including for claimed work on a follower.
- A **stream position** is the existing position of a row within one task's events or comments. It survives migration and export.
- The **cutover** switches authority once on an owner host, after verifying an offline copy against the source. Task clients keep using the store API.

## 3. At a glance

| Question | Reference | Task |
|---|---|---|
| Where do the rows go and what commits together? | [Migration design](./2_design.md) | ORB-28173 (blocked); scope accepted in ORB-31621 |
| What evidence supports the placement? | [Capacity evidence](./2_design.md#4-capacity-and-contention) | ORB-28160, ORB-28173 |
| What is on disk today? | [Task Bundle V2](../task-artifacts/specs/task-bundle-v2.md) | ORB-28173 |
| What stays portable? | [Task publication](../task-publication/2_design.md) | ORB-28173 |

Later phases may move the envelope, prose and artifact manifest, in that order. Artifact payloads remain files. Each later phase needs its own design and cutover decision.

## Task References

- ORB-28173 is the approved implementation task for the first migration; it is blocked
  on remaining access, confirmation and restore work.
- ORB-28160 recorded the partial read-path investigation.
- ORB-31621 recorded the owner's acceptance of the migration scope.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

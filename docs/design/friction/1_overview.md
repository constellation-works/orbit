---
title: Friction — Overview
owner: codex
created_date: 2026-12-03
updated_date: 2026-12-03
last_validated: 2026-12-03
status: Draft
stage: building
next: "Finish ORB-31589 (canonical references), then approve ORB-31590 (shared listing and rates)."
feature: friction
doc_role: overview
type: design
summary: "How Orbit records, finds, and resolves obstacles encountered during work."
tags: [friction]
---

# Friction — Overview

A friction report captures an obstacle someone encountered while doing work. A confusing command, a stale skill instruction, or a recurring workaround can all earn a report. The ledger gives the next person searchable evidence and gives maintainers a way to track whether the cause was fixed.

## 1. Motivation

A report can be useful before anyone knows what to change. For example, an agent can record the misleading CLI error and its workaround during a task. A maintainer can later classify it, link the fix, and resolve it. Each occurrence contributes to the reporting rate.

## 2. Core Concepts

| Concept | Meaning today |
|---|---|
| Report | A workspace-local record with a monthly ID, Markdown body, reporter model, timestamps and status. |
| Task reference | The task during which the obstacle occurred, or the task associated with its resolution. |
| Tag | A classification from the workspace’s friction vocabulary. |
| Triage | Reviewing evidence, assigning tags and deciding whether follow-up work is needed. |

## 3. At a Glance

| Concern | Reference | Task |
|---|---|---|
| Storage, identity and lifecycle | [Feature design](./2_design.md) | [ORB-10680] (storage); [ORB-31588] (hub-wide identifiers) |
| Filing and triage examples | [User guide](../../../website/src/content/docs/how-to/friction.md) | — |
| Agent workflow and response contract | [Skill reference](../../../plugin/skills/orbit/references/friction.md) | — |
| CLI and MCP operation definitions | [Operations as Data](../operations-as-data/2_design.md) | — |
| Proposed shared ledger and migration | [Shared reporting spec](./specs/shared-reporting.md) | [ORB-31589] (in progress); [ORB-31590] (proposed) |

## Task References

- [ORB-10680] introduced the SQLite friction ledger.
- [ORB-31588] allocated hub-wide `FR-` identifiers and backfilled permanent workspace aliases.
- [ORB-31589] resolves canonical and workspace-qualified Friction references across clients (in progress).
- [ORB-31590] implements shared Friction listing, search, applicability tags and rates (proposed).

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

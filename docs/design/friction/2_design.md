---
title: Friction — Design
owner: codex
created_date: 2026-12-03
updated_date: 2026-12-03
last_validated: 2026-12-03
status: Draft
feature: friction
doc_role: design
type: design
summary: "Current workspace ledger, landed hub-wide Friction IDs and the proposed shared reporting surfaces."
tags: [friction]
---

# Friction — Design

Sections 1–3 describe the workspace-scoped feature in use today. Section 4 describes the stored hub identity and the proposed shared surfaces for the CLI, agent tools, search and the Knowledge dashboard.

## 1. Current identity and persistence

The host SQLite store, which [ORB-10680] moved friction records into, keys each report by workspace ID and friction ID. The monthly sequence is unique inside the workspace. A report created as `F2026-12-001` in one workspace can have the same display ID as a different report in another. The record carries its body, optional title, tags, reporter, status, timestamps and optional task references. An indexed tag table supports filtering. Legacy Markdown can supply import evidence. Subsequent edits go through the store. [Schema](../../../crates/orbit-store/src/driver/sqlite/host/schema/friction_records.rs) · [Repository](../../../crates/orbit-store/src/repository/friction/)

## 2. Filing, triage and rehome

Creation records an open report in the selected workspace. A supplied task context is validated on filing. Triage can change the title, body, classifications or status, while reporter attribution stays with the record. Resolution can accompany a fixing task. Completing a linked task alone leaves the report open until someone resolves it.

Rehome to a registered local workspace creates a destination record with its own ID, resolves the source and records the destination pointer. Destination taxonomy controls which tags carry over. A pending destination can also be recorded without moving the report. These source records, destination records and their links are all addressable history. [Rehome contract](../../../website/src/content/docs/how-to/friction.md#rehome-a-record-filed-in-the-wrong-workspace)

## 3. Finding reports and reading rates

The CLI lists reports, search can span local workspaces, and the dashboard lists and opens reports in a workspace context. The HTTP detail and mutation routes take a friction ID interpreted in that context. Stats include counts by status and reporter family, with rates per ten completed tasks. The tag breakdown uses the same task denominator for a family. A report with several tags can contribute to several tag counts. [Web routes](../../../crates/orbit-web/src/api/frictions.rs) · [User guide](../../../website/src/content/docs/how-to/friction.md#read-the-rates)

## 4. Shared report identity

The owner store, as [ORB-31588] implemented it, gives each new or migrated report an immutable ID such as `FR-0001`. One sequence per owner hub starts at 1 and continues across workspaces and months. Four digits are the minimum display width, so the sequence continues from `FR-9999` to `FR-10000`. The proposed shared links use this ID and include the owner context when crossing hubs. [ORB-31589] resolves canonical and workspace-qualified references across clients, and [ORB-31590] implements shared listing, search and rates on this contract.

Schema v99 stores each legacy pair of workspace ID and monthly friction ID alongside its canonical ID. A database trigger assigns that mapping in the same write as the report, including imports and writes from connections open during the schema change. Older binaries reopening the upgraded store can read scoped records. The current writer still assigns legacy monthly IDs for scoped clients.

Run `orbit migrate --confirm` on the owner host to backfill all stored workspace partitions, including retired and pre-rename workspace IDs. It commits up to 256 mappings per transaction. Each committed mapping is a resume point. Rerun the same command after an interruption. Backfill leaves report rows and indexed tags intact, including task references and both ends of a rehome. A copy of the owner store carries the mapping and sequence with it.

Reports with the same monthly ID in different workspaces get distinct canonical IDs. The [shared reporting spec](./specs/shared-reporting.md) defines how the proposed shared surfaces resolve aliases, apply existing permissions and reconcile the store before cutover. [ORB-31619] decided the read authority: explicit workspace authorization, with CLI, MCP and dashboard reads defaulting to their current workspace.

## 5. Concerns & Honest Limitations

A bare legacy ID can name several reports. A workspace with a custom tag vocabulary can classify an observation differently from its neighbor. A rehome can leave two records describing the same occurrence. These properties matter whenever links or counts cross workspace boundaries.

## Task References

- [ORB-10680] introduced the SQLite friction ledger.
- [ORB-31588] allocated hub-wide `FR-` identifiers and backfilled permanent workspace aliases.
- [ORB-31589] resolves canonical and workspace-qualified Friction references across clients (in progress).
- [ORB-31590] implements shared Friction listing, search, applicability tags and rates (proposed).
- [ORB-31619] decided explicit workspace authorization for shared Friction reads.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

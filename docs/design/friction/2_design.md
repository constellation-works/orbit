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
summary: "Current workspace ledger and proposed hub-wide Friction IDs with permanent legacy aliases."
tags: [friction]
---

# Friction — Design

Sections 1–3 describe the workspace-scoped feature in use today. Section 4 defines the proposed shared identity. Its public surfaces include the CLI, agent tools, search and the Knowledge dashboard.

## 1. Current identity and persistence

The host SQLite store keys each report by workspace ID and friction ID. The monthly sequence is unique inside the workspace. A report created as `F2026-12-001` in one workspace can have the same display ID as a different report in another. The record carries its body, optional title, tags, reporter, status, timestamps and optional task references. An indexed tag table supports filtering. Legacy Markdown can supply import evidence. Subsequent edits go through the store. [Schema](../../../crates/orbit-store/src/driver/sqlite/host/schema/friction_records.rs) · [Repository](../../../crates/orbit-store/src/repository/friction/)

## 2. Filing, triage and rehome

Creation records an open report in the selected workspace. A supplied task context is validated on filing. Triage can change the title, body, classifications or status, while reporter attribution stays with the record. Resolution can accompany a fixing task. Completing a linked task alone leaves the report open until someone resolves it.

Rehome to a registered local workspace creates a destination record with its own ID, resolves the source and records the destination pointer. Destination taxonomy controls which tags carry over. A pending destination can also be recorded without moving the report. These source records, destination records and their links are all addressable history. [Rehome contract](../../../website/src/content/docs/how-to/friction.md#rehome-a-record-filed-in-the-wrong-workspace)

## 3. Finding reports and reading rates

The CLI lists reports, search can span local workspaces, and the dashboard lists and opens reports in a workspace context. The HTTP detail and mutation routes take a friction ID interpreted in that context. Stats include counts by status and reporter family, with rates per ten completed tasks. The tag breakdown uses the same task denominator for a family. A report with several tags can contribute to several tag counts. [Web routes](../../../crates/orbit-web/src/api/frictions.rs) · [User guide](../../../website/src/content/docs/how-to/friction.md#read-the-rates)

## 4. Proposed shared report identity

The shared ledger gives each new or migrated report an immutable ID such as `FR-0001`. One sequence per owner hub starts at 1 and continues across workspaces and months. Four digits are the minimum display width, so the sequence continues from `FR-9999` to `FR-10000`. New links use the canonical ID and include the owner context when crossing hubs.

Each historical (workspace ID, monthly friction ID) pair stays valid as a permanent alias. Reading, updating or resolving a report through that alias acts on the same record as its canonical ID, subject to the same permissions. Reports with the same monthly ID in different workspaces get distinct canonical IDs. Migration preserves each occurrence and both ends of a rehome. Deduplication is deferred. The [shared reporting spec](./specs/shared-reporting.md) defines allocation, ambiguous lookups, cutover and recovery.

## 5. Concerns & Honest Limitations

A bare legacy ID can name several reports. A workspace with a custom tag vocabulary can classify an observation differently from its neighbor. A rehome can leave two records describing the same occurrence. These properties matter whenever links or counts cross workspace boundaries.

## Task References

- [ORB-10680] introduced the SQLite friction ledger.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

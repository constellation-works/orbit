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
summary: "Workspace ledger, hub-wide Friction IDs with permanent aliases, and reference resolution across clients."
tags: [friction]
---

# Friction — Design

Sections 1–3 describe the workspace-scoped feature in use today. Section 4 describes the stored hub identity, how every surface resolves canonical and workspace-qualified references, and the proposed shared views.

## 1. Current identity and persistence

The host SQLite store, which [ORB-10680] moved friction records into, keys each report by workspace ID and friction ID. The monthly sequence is unique inside the workspace. A report created as `F2026-12-001` in one workspace can have the same display ID as a different report in another. The record carries its body, optional title, tags, reporter, status, timestamps and optional task references. An indexed tag table supports filtering. Legacy Markdown can supply import evidence. Subsequent edits go through the store. [Schema](../../../crates/orbit-store/src/driver/sqlite/host/schema/friction_records.rs) · [Repository](../../../crates/orbit-store/src/repository/friction/)

## 2. Filing, triage and rehome

Creation records an open report in the selected workspace. A supplied task context is validated on filing. Triage can change the title, body, classifications or status, while reporter attribution stays with the record. Resolution can accompany a fixing task. Completing a linked task alone leaves the report open until someone resolves it.

Rehome to a registered local workspace creates a destination record with its own ID, resolves the source and records the destination pointer. Destination taxonomy controls which tags carry over. A pending destination can also be recorded without moving the report. These source records, destination records and their links are all addressable history. [Rehome contract](../../../website/src/content/docs/how-to/friction.md#rehome-a-record-filed-in-the-wrong-workspace)

## 3. Finding reports and reading rates

The CLI lists reports, search can span local workspaces, and the dashboard lists and opens reports in a workspace context. The HTTP detail and mutation routes take a friction ID interpreted in that context. Stats include counts by status and reporter family, with rates per ten completed tasks. The tag breakdown uses the same task denominator for a family. A report with several tags can contribute to several tag counts. [Web routes](../../../crates/orbit-web/src/api/frictions.rs) · [User guide](../../../website/src/content/docs/how-to/friction.md#read-the-rates)

## 4. Shared report identity

The owner store, as [ORB-31588] implemented it, gives each new or migrated report an immutable ID such as `FR-0001`. One sequence per owner hub starts at 1 and continues across workspaces and months. Four digits are the minimum display width, so the sequence continues from `FR-9999` to `FR-10000`. The proposed shared links use this ID and include the owner context when crossing hubs. [ORB-31589] resolves canonical and workspace-qualified references across clients; [ORB-31590] proposes shared listing, search and rates on this contract.

Schema v99 stores each legacy pair of workspace ID and monthly friction ID alongside its canonical ID. A database trigger assigns that mapping in the same write as the report, including imports and writes from connections open during the schema change. Older binaries reopening the upgraded store can read scoped records. The current writer still assigns legacy monthly IDs for scoped clients.

Run `orbit migrate --confirm` on the owner host to backfill all stored workspace partitions, including retired and pre-rename workspace IDs. It commits up to 256 mappings per transaction. Each committed mapping is a resume point. Rerun the same command after an interruption. Backfill leaves report rows and indexed tags intact, including task references and both ends of a rehome. A copy of the owner store carries the mapping and sequence with it.

Reports with the same monthly ID in different workspaces get distinct canonical IDs. The [shared reporting spec](./specs/shared-reporting.md) defines how shared surfaces resolve aliases, apply existing permissions and reconcile the store before cutover. [ORB-31619] decided the read authority: callers must be authorized for a workspace, and CLI, MCP and dashboard reads default to their current workspace.

### 4.1 Reference resolution

`show`, `update`, `resolve` and `rehome` take a reference in one of four forms, whichever surface (CLI, MCP, HTTP detail and mutation routes) carries it. The runtime resolves it to one stored partition and monthly ID before the flow reads or writes. [Resolver](../../../crates/orbit-runtime/src/stored/friction/reference.rs) · [Write authority](../../../crates/orbit-core/src/app/friction/reference.rs)

| Reference | Resolves to |
|---|---|
| `FR-NNNN` | The mapped legacy key, in any partition the caller can reach. |
| `<hub>/FR-NNNN` | As above when `<hub>` is this host's machine ID. Another hub's reference is refused as missing and never substitutes a local report with the same number. |
| `<workspace>:FYYYY-MM-NNN` | That workspace's record. The selector is the caller's own workspace, a stored workspace ID (including a renamed or retired one) or a registered selector. |
| `FYYYY-MM-NNN` | The caller's own workspace, as before. When only other reachable partitions hold it, the not-found error lists their canonical and qualified addresses; nothing is chosen. |

Resolution checks the caller's authorized reach before returning a report. A managed run or claimed worker has access only to its own partition; a host-local caller with hub authorization can reach every partition in the hub store. A reference selects a report within that reach but does not grant access by itself. CLI, MCP and dashboard views default to the current workspace, while canonical or qualified references address an authorized report directly. Outside the caller's reach, a report is reported as missing, the same as an unknown ID. A write to the caller's own partition keeps its existing checks, including the replica exception for closing local legacy records. A write to another partition requires that workspace to be registered here and to accept coordination writes. A retired workspace's records stay readable but cannot be changed. Rehome, including `update` with a moving `rehome_to`, applies only to the caller's own partition.

Every record a friction verb returns adds `canonical_id` and its partition's `workspace_id`; `id` keeps the monthly ID scoped clients use. A rehome response identifies both ends. Friction search hits carry `canonical_id`. The dashboard's workspace-only rates memo includes the hub ledger revision. Shared aggregates are read directly for the request's authorized origin set.

The [shared reporting spec](./specs/shared-reporting.md) defines the shared listing and count contract, grant sources and cutover requirements. Applicability is stored as logical registry IDs independently of origin and taxonomy. A tag edit leaves the origin partition, permanent aliases and access rights intact.

## 5. Concerns & Honest Limitations

A bare legacy ID can name several reports; outside the caller's own workspace, resolution refuses it rather than guess. A workspace with a custom tag vocabulary can classify an observation differently from its neighbor. A rehome can leave two records describing the same occurrence. These properties matter whenever links or counts cross workspace boundaries.

## Task References

- [ORB-10680] introduced the SQLite friction ledger.
- [ORB-31588] allocated hub-wide `FR-` identifiers and backfilled permanent workspace aliases.
- [ORB-31589] resolves canonical and workspace-qualified Friction references across clients (in progress).
- [ORB-31590] proposes shared Friction listing, search, applicability tags and rates.
- [ORB-31619] decided explicit workspace authorization for shared Friction reads.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

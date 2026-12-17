---
type: design
status: Draft
summary: "Proposed owner-hub Friction ledger, reference resolution and migration contract."
last_validated: 2026-12-03
created_date: 2026-12-03
---

# Shared Friction reporting

**Proposed contract.** Workspaces on an owner hub share one Frictions view. Each filing records one occurrence and the workspace where it was observed. A reporter can tag an occurrence as specific to a workspace. Every historical filing retains its own identity, content, lifecycle and working references.

## Why This Exists

An unclear skill instruction can trip people up in several repositories. Someone searching from a fourth repository should find those accounts and the workaround. The workspace that encountered the problem remains valuable evidence. Workspace-specific build instructions can additionally carry an applicability tag such as `workspace:orbit`.

## Report identity and access

Give every report, including each migrated record, an immutable canonical ID. Use the uppercase prefix `FR-` followed by a positive decimal sequence number padded to at least four digits. The first ID is `FR-0001`. After `FR-9999` comes `FR-10000`. All workspaces on an owner hub share one increasing sequence across months. Backfill and live filing use the same allocator. Once issued, an ID can never be reassigned. Return the canonical ID in new links, exports and shared search results. Qualify it with the owner hub when crossing host boundaries. Replicas retain the owner identity. A hub allocates IDs under a unique constraint inside the filing transaction.

Record the stable origin workspace ID from the authorized filing context. Use its current display name in the UI and retain the stored ID if the workspace is renamed or retired. Task references retain their original routing context. Keep the existing taxonomy, including historical custom tags. Accept a workspace applicability tag by resolving a registered name to its stable ID and render its display name on read. Applying or clearing that tag leaves origin and access rights intact.

Shared list, search, totals and breakdowns start with the bound workspace. An explicit shared request can add active owner workspaces registered on this hub when the caller already holds the hub's Operator capability. Orbit resolves each registered owner to its stored partition before querying. It first imports any legacy Markdown reports into each admitted partition, so the first shared read counts them. A read-only store cannot import: a shared read over a pending partition carries an incomplete-coverage note in search, stats and the list's notes envelope, and the bare list array refuses rather than return a partial page. Selecting a scope, origin, or applicability does not grant access. Managed runs, claimed workers, scoped application sessions and replica runtimes stay in their bound workspace.

| Surface | Existing authorization that can add an origin to a shared read |
|---|---|
| CLI | The local process Operator capability, resolved through the existing terminal or explicit `ORBIT_OPERATOR` rules. |
| MCP | Operator capability asserted by the serving session. The server process's terminal and environment cannot supply it to an agent or reader session. |
| Dashboard HTTP | Operator capability granted to the server session at startup. A standard dashboard session can read the workspace its request binds. |

Apply visibility before pagination, suggestions, ambiguity checks and counts. Native CLI reference commands retain the existing local host access for explicitly addressed historical reports. A workspace-only session cannot gain access by guessing a canonical ID or an alias. Resolve writes through the authoritative owner with the report’s existing mutation permissions.

## Filing, retrieval and triage

A client opts into the visible hub corpus with `scope=shared`. Omission keeps the existing scoped behavior. Filter separately by `origin` or `applies_to` using a registered name or stable ID. Results include canonical identity and origin. Sort by creation time with canonical ID as a stable tie-breaker. Share one pagination and filtering contract across dashboard, CLI and MCP. A second filing creates a second report, even when its text matches another report.

Keep explicitly workspace-scoped reads and existing clients’ response fields and scoped defaults compatible. Expose shared scope explicitly to old protocols or via a versioned contract before switching the first-party clients to it. Updating or resolving a report through either address changes the same record. Keep the existing rehome operation and its response for legacy clients, including source and destination records. New clients express workspace applicability by editing the tag.

The shared dashboard counts each visible report once, including each historical rehome record. For family rates, sum reports and completed tasks across the same authorized origin workspaces and period before dividing. Never average per-workspace rates. Show raw counts for applicability-only filters until a corresponding task denominator exists. Keep filtered and shared report aggregates request-local. The existing workspace dashboard memo keys on its bound runtime and the hub ledger revision. The same transaction advances the revision for canonical, alias, and local report writes. All-time denominators count completed tasks across the admitted origins. Date-filtered rates use recorded transitions into Done for the same period.

## Historical links

Keep every issued (workspace ID, monthly friction ID) pair as a permanent alias for its canonical `FR-` ID, including aliases issued during rollback compatibility. Resolve qualified HTTP paths, dashboard bookmarks, CLI/MCP selectors, exports and task citations through that map. Existing stored text can keep the original spelling. Retain the old workspace routing context for task links and dashboard visits even when the user’s current view defaults to shared.

| Input | Required result |
|---|---|
| Old ID with explicit or historically implied workspace | Same report that the old route selected, including rehome source records. |
| Canonical ID | The authorized report, independent of the current workspace selection. |
| Old ID with no recoverable workspace | Resolve a unique visible match. For collisions, show authorized choices on read and require a qualified target before mutation. |
| Qualified address with no visible match | Follow the existing missing/inaccessible response contract. Never substitute a similarly numbered report. |

For example, (A, `F2026-12-001`) could point to `FR-0001` and (B, `F2026-12-001`) to `FR-0002`. Each old link must open its original record. Resolving A’s report through its old link must leave B’s open. A bare citation that never carried enough context to distinguish those records cannot be reconstructed by guessing.

## Cutover and recovery

1. Inventory the owner store in a consistent snapshot. Record counts by exact stored workspace ID and status, tag sets, distinct compound keys, colliding monthly IDs and rehome pointers. Include retired and pre-rename workspace IDs. On December 3, 2026 Pacific, the owner snapshot contained 2,755 records under 26 workspace IDs, 4,292 tag rows and 295 monthly IDs used in multiple workspaces. Recompute these figures at cutover.
2. Extend the existing store with canonical identities and alias constraints. Keep the existing report row as the writable source during rollout. Backfill one identity per old key in restartable batches. Allocate using a transaction that checks for an existing mapping. Configure every admitted writer to create the mapping atomically with a new record. Upgrade or safely fence incompatible writers before shared reads start, including long-lived MCP processes and legacy import paths.
3. Reconcile in a consistent transaction after concurrent filings. Require one canonical ID per report, one target per old key and no missing or orphan aliases. Compare original and resolved payloads including timestamps, body, model, task references, tags and rehome pointers. Compare grouped counts and scoped API results. Enable shared reads only after the reconciliation passes.
4. Keep assigning the legacy monthly ID in the origin workspace for new filings while rollback to scoped reads is supported. To roll back the shared surfaces, route clients to scoped reads and retain both keys, aliases and all post-cutover writes. Keep canonical detail links routable. A failed batch resumes from committed mappings. Practice restoring a snapshot in isolation before enabling shared writes.

## Acceptance

- Verify that a fresh hub issues `FR-0001`, that the sequence continues across workspace and month changes, and that `FR-10000` round-trips through every canonical lookup after `FR-9999`.
- Rehearse on a restored owner snapshot. Verify every old qualified address against its original payload, two colliding IDs, both ends of a rehome and a task citation with historical workspace context.
- Exercise a legacy client and a shared client against the same record. Verify create, show, update and resolve through both forms, stable pagination and list/count parity. Validate the dashboard bookmark manually.
- Repeat the backfill after interruption and during filing. Verify stable assigned IDs, unique aliases and absence of lost or double-counted records. Exercise the rollback with a report filed after cutover.
- With an origin-restricted caller, verify shared lists, search, counts, selectors and mutations respect the same authority as scoped access.
- Preserve every historical occurrence. Matching titles, bodies, tags, legacy IDs or rehome targets never cause records to be combined during migration. Deduplication remains a separate future design.

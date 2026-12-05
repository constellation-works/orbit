---
title: "Active task snapshot — Design"
owner: codex
created_date: 2026-12-05
updated_date: 2026-12-05
status: Draft
feature: active-task-snapshot
doc_role: design
type: design
summary: "Selection, hydration, cross-process freshness and delivery evidence for the default active board."
---

# Active task snapshot — Design

## What the baseline establishes

The live server ran Orbit 0.57.0. The design source baseline is `fb994c544382222842d6af23d5f7955a24dadbfa`. On December 5 UTC, read-only loopback requests to `/api/tasks/all` used the five default active statuses, grouped by status. Normal limits were 25 rows per section and 200 for every active section except backlog. Each response completed with HTTP 200 and no unavailable workspace.

| Scope and page size, in request order | Rows returned | Wall time |
| --- | ---: | ---: |
| One workspace, normal limits | 55 | 423 ms |
| All workspaces, one row per section | 5 | 194 ms |
| All workspaces, normal limits | 106 | 10,142 ms |
| Same single workspace and normal limits again | 54 | 309 ms |

An earlier normal all-workspaces request took 12.33 seconds. Live writes changed the population between requests. Page size changes the rows, their workspace distribution, and subsequent hydration and rendering work. These observations identify a slow request shape. They cannot assign its elapsed time to one phase.

A separate warm SQLite experiment on the same host compared the current watcher SQL with the same query restricted to the five active statuses. A read-only SQLite 3.46.1 connection held one read transaction on the 53,944,320-byte owner registry. The current query reads `task_id, status, updated_at` from `task_bundle_index` for one workspace. The alternative adds `AND status IN (?,?,?,?,?)` with the persisted status spellings. Query plans used the workspace prefix of the type/creation index for the full query and `idx_task_bundle_index_workspace_status` for the restricted query. Sorting and comparing all active triples produced exact equality before timing.

| Python SQLite execute and fetch, 10 samples each | Rows | Median | Range |
| --- | ---: | ---: | ---: |
| All workspace stamps | 18,928 | 9.36 ms | 7.36–10.84 ms |
| Active stamps | 58 | 0.071 ms | 0.026–0.088 ms |

Five rounds alternated ABBA and BAAB after the parity read. The same-query repetitions show warm sampling variation. Task ORB-32116 retains the individual readings and digest. The experiment measured a watcher query. The HTTP route has its own selection and hydration path. Saving roughly nine milliseconds on that SQL read cannot by itself explain a ten-second board.

## Snapshot contents and lifecycle

Keep one immutable active snapshot per serving process and authoritative workspace binding. The store exposes an observational read for the five statuses through the existing task registry abstraction. Select ID, status, creation time, update stamp and only the other indexed columns the consumer needs. Preserve status counts and the existing creation-time-descending, ID-ascending order within a workspace. The aggregate compositor keeps its workspace order, subset selection, section limits and cursor semantics.

The registry has no task title. Hydrate visible rows with the existing listed-row reader and its bundle-freshness cache. Derive dependency status, run, lock, attention and risk fields from their existing sources. These can change while a task's update stamp stays constant. Detail, prose, artifacts and history keep their existing readers. Ordinary task writes, admission and claims continue to use the authoritative store.

Eligible requests are the default active board and equivalent active-only sections whose predicates the snapshot supports. For search, pilot warnings, cold or mixed-status requests, detail, unrecognized filters or an unsupported cursor, use the existing read. The general event stream must still notify consumers about cold-task edits and removals. Reuse its versioned reader pattern and share the active snapshot across tabs. Preserve the existing stream contract for other consumers.

On first use, validate the complete active membership against the existing observational listing, paging all five sections and preserving its handling of unsettled bundles. Establish the reader identity and sample the registry version before validation; a version change during validation makes that result ineligible for reuse until checked again. Retain a query-only connection and its SQLite data version. Compare versions on that same connection. A registry commit by CLI, MCP or a worker makes the next eligible read refresh the active keys. Batch simultaneous refreshes per workspace, read the version before the snapshot, and atomically publish only a successful snapshot for the same binding. A commit during loading must trigger a subsequent refresh. Coalesce watcher wake-ups at the existing two-second cadence. A request checks the version when it needs a fresh board. Reopen, rebind, registry replacement or restore discards the snapshot and connection. Cap retained workspaces and active keys; over-cap reads use the existing path with its complete totals.

## What a registry version can prove

A durable bundle update can succeed even when `publish_task_index_and_lease_notices` logs a failure replacing the generated registry row. A version check alone can then miss a promotion from cold to active forever. A current version also cannot certify that a task absent from the index should be omitted. An unchanged timestamp alone cannot certify an unchanged title. These are correctness requirements for the proposed read path.

Propose a maximum **30-second age since a successful authoritative membership check** for the observational board. Reconcile on demand at that deadline even under continual registry writes. Opening tabs shares the deadline. A refresh of registry keys alone never renews it. At expiry a caller waits for a fresh validated read or receives the route's existing unavailable/error result. If a reconciliation finds disagreement, serve the authoritative result and bypass the snapshot for that workspace until equality is re-established. Do the same for missing, incomplete or unreadable indexes, in-flight ambiguity, and row/status conflicts during hydration. A failed read never publishes empty membership. A process restart begins with authoritative reconciliation. Review of the proposed staleness bound is part of certification.

A new per-task journal or daemon adds a write protocol and recovery surface. The existing versioned reader plus bounded reconciliation is the first option to evaluate. If the validated reads at expiry consume the savings, or the staleness bound is unacceptable, retain the current reader and reconsider a durable per-workspace revision as a separate design.

## Evidence required before implementation and delivery

1. **Locate the expensive phase first.** Time one normal aggregate request and one small-page control by workspace open, candidate selection, row hydration, dependency/run/attention lookups and response projection. Count cold envelopes visited, selected rows hydrated and repeated work across sections. Use existing tracing or scoped diagnostics on a representative fixture. If most time falls outside work this snapshot would remove, stop and revise the design for that phase before building.
2. **Verify behavior at the HTTP boundary.** Compare the complete normalized responses for the single and aggregate routes, cold-to-active and active-to-cold transitions, reopen, edit, moved workspace binding, ties and cursors. Include external CLI and MCP writes, a write between version sampling and publication, a failed index publish followed by no more writes, a disconnected reader, and a dependency/run change without a task update. Include cold-task event subscribers. An unverifiable workspace keeps existing error behavior. Bound the supported stale interval using a controllable clock.
3. **Measure after certification.** Pin the implementation, comparator build and fixture digest. Use a disposable, small two-workspace fixture with realistic hot/cold skew and enough visible rows to exercise several sections. Record size, free space, reset count and scratch use before starting. Check parity and deterministic counts first. Target zero cold envelope visits on warm eligible reads between reconciliations, a single refresh shared across concurrent tabs, and accurate change visibility. Include startup, expiry and registry churn in the workload, then compare paired normal-board latency with an unchanged-build control. Report CPU time, disk bytes and per-phase times. The acceptance decision requires an endpoint improvement above control noise and preserved behavior.
4. **Bound the measurement.** Proposed candidate budget is 15 minutes end to end: 2 minutes preflight, 4 minutes for ready builds and fixture setup, 7 minutes for parity and sampling, 2 minutes for cleanup and evidence. At most one disposable fixture, one reset and 256 MiB scratch beyond existing builds. Abort before allocating a worker if fresh builds, fixture or cleanup cannot fit. A failed parity check, timeout or unexplained result ends the run and leaves the performance claim open.

## Task References

- ORB-32116 records the measurements and owns this design review.

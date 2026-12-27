---
title: "SQLite task store — Migration design"
owner: codex
created_date: 2026-12-03
updated_date: 2026-12-07
status: Accepted
feature: task-store-sqlite
doc_role: design
type: design
summary: "Storage contract, evidence, compatibility fence and recoverable cutover for task events and comments."
related_features: [task-artifacts, mid-run-steering, task-publication, state-compatibility]
---

# SQLite task store — Migration design

This design, proposed in [ORB-28173], covers the two append-only logs in the [v2 bundle](../task-artifacts/specs/task-bundle-v2.md). The proposed destination is the existing host task registry at `~/.orbit/tasks/index.sqlite`. Its name predates this change. Once it owns history, deleting it and reindexing from bundle files would lose data.

## 1. Close the file access paths first

Introduce the store API boundary as the first deliverable, backed by the current files. Cover ordered reads and paging, append as part of a mutation, operation receipt lookup, export, import and recovery. Inventory the direct users of both log filenames and exercise each through the file-backed API before switching storage. A whole-task persistence rewrite is unnecessary for these two streams.

| Caller | Required behavior at the boundary |
|---|---|
| CLI, MCP, dashboard, list/search projections, steering and forecast | Read the correct owner partition and ordered range. Search may build disposable chunks from committed rows. |
| Ordinary updates, task creation, deletion, coordination and claimed-leaf settlement | Apply the existing task/claim authorization and mutation key. Route paired event and comment writes through one transaction. |
| Interrupted writes, doctor, repair and reindex | Recover by recorded commit outcome. Rebuild derived rows without truncating authoritative streams. Missing logs or a missing registry after cutover must surface as corruption. |
| Publication capture/restore and archive import | Use an explicit interchange reader/writer. Snapshot capture and validation resolve both streams through the store. |

Some paths in the historical investigation have since moved. The live source includes [file commit recovery](../../../crates/orbit-store/src/driver/file/task_bundle/bundle_io/commit/recovery.rs), [claim evidence](../../../crates/orbit-store/src/claim/lifecycle/evidence.rs) and the [task store](../../../crates/orbit-store/src/task/operations.rs). During implementation, check raw-path users and directory-copy callers across the workspace so a helper cannot silently publish an empty history.

## 2. Rows, identity and authority

Use separate event and comment tables in the registry. In each table the primary key is (owner partition, task ID, stream position). Add a unique constraint on (partition, task, stable row ID). Store the complete versioned row with its original ID, timestamp and precision, actor, body or event details, optional operation key, provenance and extension fields. Typed lookup columns must agree with that payload. Reject unsupported row versions before cutover. Preserve source order even when clocks repeat or move backwards. Allocate new positions inside the append transaction. An event and a comment may share a mutation key; use existing receipt semantics, including legacy receipts embedded in text.

The [steering watermark](../mid-run-steering/2_design.md#1-snapshot-watermark) names a position and timestamp. Assign migrated positions from the existing reader's enumeration, including comments ineligible for steering. Preserve run and claim watermarks in their existing stores. Export includes every original row and author field. An importer must retain Orbit's existing provenance checks; import cannot turn a label into operator authority.

Preserve the pending set for comments with verified provenance under the existing identity, eligibility and baseline rules. A human-labelled legacy comment row has verified provenance when the store can show an authenticated owner write for that specific row. Withhold human-labelled legacy comment rows without verified provenance from operator steering, including any human-labelled legacy comment row the store cannot classify. Retain the original rows and watermarks for history. Record which previously pending rows were withheld for owner review. An authenticated owner can confirm the specific guidance by appending a new confirmation comment at a new log position. Ordinary steering delivers that new comment at most once under the existing delivery and deduplication rules. The original withheld row stays in history and out of the pending set, and existing watermarks are never moved backward. Preserve prior delivery receipts. [Owner decision](./4_decisions.md#require-authenticated-confirmation-for-unverifiable-imported-guidance).

The owner resolves workspace, task and caller from the governed request. A follower submits its claim to the owner. Reads and appends use existing identity, claim and scope checks. A shared database file grants access to other tasks regardless of its SQL schema. Today's [sandbox design](../policy-sandbox/2_design.md) includes global task-store paths in some child profiles. Inventory these grants on Linux and macOS, including inherited directory and read access. Route managed CLI and MCP operations through the authorized owner endpoint before removing direct access to the registry directory, database, WAL and shared-memory files from untrusted children. Confirm a sandbox can still perform its granted task operations and cannot open another task's history directly. This boundary must be in place before activation.

## 3. Commit and recovery semantics

For a pure append, use one short registry transaction for the new rows, idempotency evidence, and associated registry listing fields and change stamps. A separate search index or cache is a rebuildable projection. Where one is updated asynchronously, record its invalidation in the same transaction and replay it after a crash. Hold locks in the existing store order. No filesystem scans, remote calls or backup copies run inside the SQLite write transaction.

A lifecycle event may accompany a new `task.yaml` status. SQLite cannot commit a file rename. Extend the existing task commit boundary as follows:

1. Under the task boundary lock, persist a mutation ID, expected prior version, durable staged files and sufficient recovery metadata. Readers encountering an in-flight mutation must finish recovery or wait.
2. In one registry transaction check the prior version, insert both streams' new rows and affected index changes, and record the mutation ID as committed. A failure rolls back all SQL changes. Its staged files can then be discarded.
3. Publish committed staged files durably, clear the intent and acknowledge the caller. A crash after SQL commit replays file publication from staging. Before SQL commit recovery discards staging. Inspect the durable receipt if commit acknowledgement was lost. A matching retry returns the original outcome without appending again.

Apply the visibility rule to index-only and file-backed readers alike. A fast path that bypasses the lock must consult the pending-publication state or serve the last complete snapshot. Verify the invariant that a reader cannot see a new status alongside an old terminal event, including during recovery. Keep existing bulk-restore/delete journals until their operations can meet the same invariant.

## 4. Capacity and contention

The November 25 ORB-28160 artifact, `task-read-investigation.md`, sampled 16,035 indexed tasks. Two dashboard responses delivered 23 rows, 11 of them repeated with unchanged timestamps. The installed CLI's one uninstrumented task-list sample took 183 ms. Those observations describe reads. They do not establish how many writes SQLite can sustain.

For this draft a read-only count grouped retained events and comments from all owner partitions by each record's UTC timestamp. On December 3, 2026 UTC the owner retained 34 events and one comment. During the busier six complete hours from 00:00 to 06:00 UTC on December 4, it retained 3,278 events and 314 comments.

| UTC hour beginning December 4 | 00 | 01 | 02 | 03 | 04 | 05 |
|---|---:|---:|---:|---:|---:|---:|
| Event and comment rows | 0 | 240 | 726 | 807 | 922 | 897 |

The six-hour median was 766.5 rows per hour. The busiest minute was 03:52 UTC with 83 rows. To repeat, enumerate the owner’s task partitions, read the two JSONL streams whose file modification times reach the window, and count rows by their recorded `at` in half-open UTC intervals. The sample was taken after both windows closed. Deleted tasks, imported timestamps, file rewrites and multiple rows per transaction limit what it measures. It omits other registry writers, lock hold times and bursts within a minute.

Choose the host registry because it already owns the index fields that must commit with the rows. A database per workspace would split that transaction or require relocating the registry fields. Before rollout, replay the observed busy minute on a disposable registry with concurrent readers and ordinary registry writers. Measure committed appends, busy/timeouts and high-percentile write latency against the file-backed baseline and existing busy budgets. Include a burst of simultaneous appends. A lost append, exhausted retry budget or sustained backlog holds rollout for investigation. One representative fixture and the busiest-minute replay suffice for this decision.

## 5. Operator cutover and mixed-version clients

Cut over one owner host in a maintenance window. File-backed operation continues until the operator chooses to activate the new format. Do not run a destructive migration on normal read/open.

| Phase | Authority and recovery |
|---|---|
| Prepare | Deploy a bridge version that understands the transition, respects a store-wide epoch at each operation and refuses unknown formats. Inventory local CLI, dashboard, long-lived MCP, schedulers, followers and restore/import tools. Rehearse on a disposable copy. |
| Fence | Quiesce admissions and store access, drain active transactions, recover old pending writes, acquire the exclusive host maintenance lock, and take the coordinated backup in §6. Stop or disconnect pre-bridge processes and prevent their restart against this store. Any process that cannot be fenced prevents activation. |
| Copy | Confirm space for staging, WAL growth and backup before copying. Keep files authoritative with normal access quiesced. Read each registered task in stable order. Stage validated rows in shadow tables in bounded transactions. Record source identity, stream counts and ordered content digests alongside progress. A restart verifies the seal on source files before resuming. |
| Verify | Compare counts, ordered IDs, payloads and digests for both streams per task. Check envelopes against final lifecycle events and replay representative watermarks. Reconcile every difference in the pending steering set against the recorded provenance holds. Empty streams stay empty. Diagnose malformed rows, duplicate IDs or unresolved tails by task and position. Use existing explicit repair for an admissible damaged tail, then restart verification. |
| Activate | Commit the active epoch, compatibility floors, and publication of the verified tables together in the registry. Make every opener, including read-only tools, check the epoch. Retain a durable host format witness outside the database so losing the database cannot trigger new-store bootstrap or a silent fallback to files. |
| Resume | Verify a cold client, a previously connected client and a claimed follower through the owner. Release maintenance only after both compatibility and restore checks pass. Retire sidecars under the same epoch rules. Any retained pre-cutover copies belong to backup. |

Write and sync the host witness as **cutover pending** before activation. A crash with that witness requires exclusive recovery. If the registry still has the old epoch, resume or abort the staged copy and clear the witness only after verifying the old store. If it has the new epoch, finalize the witness and complete retirement. A missing or inconsistent registry after activation requires restore. Never infer authority from which sidecar happens to exist.

Use the registry's [schema ledger and legacy version fence](../../../crates/orbit-store/src/driver/sqlite/task_index/schema/mod.rs). Mark the activation incompatible with old reads and writes. Checking only on connection open misses a client that already has a handle. Bridge clients recheck the epoch under the operation boundary, invalidate cached handles and return a stable incompatible-store diagnostic before touching files. For releases that cannot do this, verify an actual pre-bridge binary is fenced both cold and already running. If its file-only paths can reach the old root, isolate that root or withhold activation. A schema number alone cannot fence direct file access.

## 6. Backup, restore and interchange

Under maintenance, take a consistent SQLite backup with its supported backup mechanism. Capture the bundle files, format witness, outstanding recovery material and stores containing active run and claim watermarks at the same boundary. Include these stores in a host restore so a restored comment stream cannot be paired with a newer delivery receipt. Store a manifest with format epoch, partition identities, stream counts and digests. A raw copy of the main SQLite file can omit committed WAL pages. Verify database integrity and restore the snapshot into an isolated owner root before activation.

A damaged host registry now affects every partition's history. Doctor must surface that condition and disable writes. Reindex regenerates derived projections only. Restore the matched database and file set, preserving allocator high-water and bindings, then verify counts and exercise one append on the isolated restore. Before activation the operator may abandon staging and resume with the verified files. After activation, restoring the pre-cutover snapshot would discard subsequent writes. Recovery with accepted writes uses a current verified backup and documented recovery point; any restore that loses acknowledged work requires explicit operator approval.

Keep the portable bundle format for [publication and restore](../task-publication/2_design.md). Capture a coherent store snapshot and emit ordered `events.jsonl` and `comments.jsonl` from the API. Import validates both streams before publishing state and applies existing ID mapping, conflict and replacement policies. Compare logical rows after a publish/restore or export/import round trip, including optional fields, body newlines and history receipts. Imported files stay in staging or exports. Normal task readers never fall back to them.

## 7. Review and validation

| Fault or fixture | Required observation |
|---|---|
| Equal timestamps, out-of-order clocks, mixed authors, empty logs and multiline comments | Stable IDs, order and content round-trip. Local and claimed runs keep their watermarks and the same verified pending guidance. |
| Unverifiable legacy guidance, owner confirmation and retry | Imported rows remain in history and withheld rows are recorded for review. Authenticated confirmation appends a new comment at a new log position; ordinary steering delivers that comment at most once. The original withheld row stays in history and out of the pending set, and existing watermarks are not moved backward. A retry preserves the confirmation record ([ORB-32398]). |
| Concurrent append, duplicate mutation, failure inside SQL, crash before/after SQL commit and after file rename | One logical append per accepted operation, consistent index and envelope, deterministic retry. |
| Interrupted copy or activation, missing DB, failed integrity check, insufficient disk | One identifiable authority, diagnostic with recovery action, no implicit reset. Recovery resumes twice without changing counts. |
| Old live MCP and cold CLI, followers and managed sandboxed agents | Authorized work succeeds on supported clients. Incompatible clients stop before filesystem or DB writes. A stale claim or unrelated task cannot gain access. |
| Host restore and portable round trip | Digests, IDs, allocator and steering marks survive the applicable restore. Backup recovery and portable task import are tested separately. |

Use focused storage, compatibility, authorization and steering tests plus the usual
required PR checks. The owner accepted this scope in [ORB-31621]. [ORB-28173] is approved
but blocked; its record lists owner-scoped access, guidance confirmation, managed-access
verification and coordinated host restore as remaining. Host activation is a later
operator decision.

## 8. Concerns & honest limitations

The host database concentrates failure across workspaces and makes restore discipline essential. Mixed file/SQL changes still need coordinated recovery until a later phase moves envelope fields. The observed write rates support a bounded trial; latency under concurrent index maintenance remains unmeasured.

## Task References

- [ORB-28160] supplied the read investigation and writer inventory.
- [ORB-28173] is the approved, currently blocked migration implementation task.
- [ORB-31621] recorded the owner's acceptance of this migration scope.
- [ORB-32398] corrected the authenticated guidance-confirmation contract.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
type: pattern
summary: "Task/Reservation Commit Boundary"
last_validated: 2026-12-24
created_date: 2026-09-19
---
# Task/Reservation Commit Boundary

One durable decision publishes a task transition, its history, a file reservation, and the
dependent coordination rows that go with them — across storage that cannot commit together.

A task's status lives in its bundle files, its projection in the task registry database, and
its reservation in the host store database. Anything that must publish all of them as one fact
(distributed admission is the first such caller) cannot get there by chaining three
independently committed writes, and cannot roll an already-published `task.yaml` back. The
boundary makes the decision in one place and replays everything else from it.

Implementation: `crates/orbit-store/src/boundary/` (protocol, serialization, recovery), with
the execution-claim rules in `crates/orbit-store/src/claim/`, over `crates/orbit-store/src/repository/task_commit_journal.rs`, `task_coordination.rs` and `executor_census.rs` (the SQL). Bundle storage, registry bindings and index selection live in
`crates/orbit-store/src/repository/task_bundle/`. The bundle file format lives in
`crates/orbit-store/src/driver/file/task_bundle/`. Claimed and ordinary artifact writes share the
evidence helpers in `crates/orbit-store/src/claim/lifecycle/evidence.rs`. Bulk task import, restore and
reindex live in `crates/orbit-store/src/migrate/task/`. The task record as a caller holds it,
`TaskV2Store` with its document, history, artifact and reservation repositories, lives in
`crates/orbit-store/src/task/` above the boundary; the reservation SQL stays in
`crates/orbit-store/src/repository/task_reservation/`.

## The two mechanisms

**One serialization boundary per task-store partition, with a host admission lock.**
The host lock, always taken before the partition lock, excludes ordinary writers across
partitions while an admission reads a dependency that another workspace's partition holds.
Ordinary operations, claim mutations, commits, and an admission whose decision reads only its
own partition hold it shared, so they never stall another partition's work. Only that
cross-partition admission holds it exclusive. Holding it exclusively for every admission
section stalled every workspace's task reads and writes behind one drain's claims. The
partition advisory lock then protects recovery and bundle publication. Ordinary task reads and writes, and ordinary reservation writes, take it
*shared* — they still run concurrently with one another and still take their own per-bundle or
SQLite locks underneath. An admission section takes it *exclusive*, so its readiness reads and
its commit see state no ordinary write can change in between. Every participant takes the
boundary **before** any bundle lock, including `with_task_write_lock`, so the two locks are
always acquired in the same order; the shared helper's per-thread re-entrance makes a nested
task lock inside an admission section run under the outer acquisition rather than deadlock.

Guarded task deletion re-reads eligibility under `with_task_write_lock` and holds that
lock through bundle deletion. Its earlier status check is only a preflight: a task that
became active meanwhile is preserved unless the caller explicitly forces deletion.

Both boundary locks prefer a waiting exclusive acquirer. An admission, recovery or
cross-partition admission refused by shared holders queues at the lock's turnstile
(`<lock>.turnstile`) until it takes the lock. An ordinary section passes through that turnstile
before trying the lock, so it waits behind a queued writer while the sections already inside
drain. Without that priority, a writer got the lock only at an instant when no reader held it,
so a stream of overlapping ordinary sections held admissions past the 3 s warning (ORB-15107).
A section nested inside another partition's section skips the turnstile. It already holds a
partition that the queued writer may be waiting behind indirectly, and waiting behind that
writer could close a cycle. A status-only observation (routine status, through
`TaskCommitBoundary::observe_for_status`) also skips it: it decides and writes nothing, and
queueing each of its dozens of reads behind every admission and commit made one status pass
take seconds under drain load. It still takes the shared locks and settles a pending commit
first, so it never sees a half-applied transition and still waits for an exclusive holder; a
queued writer may wait for the few reads it enters meanwhile. A re-entrant acquisition never
reaches either lock. A delivery's CI poll reads its CI retry journal the same way, through
`RuntimeHost::observe_task_artifact`: that read decides nothing and the run that writes the
journal is its only writer. Queued behind owner admissions that were themselves waiting on
long dashboard reads, it once made one PR completion wait 62.5 s, including a 30 s acquisition
timeout. A changed journal is still written through ordinary sections.

A shared section (ordinary or inspection) never waits for a database reader while it holds these
locks. Once inside, it sets aside one reader of the host store and one of the task registry for its
thread, and its reads use those. When either pool has none free it releases both locks, waits
outside, then enters again; its operation has not started. It takes the readers after the locks,
not before, because an exclusive holder may need a reader that a section queued for the lock would
be keeping. A dashboard burst once kept every reader busy while sections waited inside, which held
the shared locks for up to 107 s with a writer queued behind them. A section nested in an admission
still waits under that admission's locks. A dashboard read whose client has left stops at its next
reader checkout or shared lock wait, but an exclusive section it entered (a recovery) runs to its
end.

A claim read (`inspect_*` and `resolve_*` execution claims, one claim's state, receipt storage)
holds these locks only to check for an interrupted commit and fix one SQLite snapshot. It reads and
decodes the rows from that snapshot after releasing them. Claim mutations publish their rows in one
transaction under the exclusive section, so a snapshot fixed under the shared side never holds part
of one. The turnstile orders a writer before later readers but cannot shorten the hold of readers
already inside: six dashboard inspections that each held the partition for close to a minute once
made a landing run out its 30 s deadline. With 20,000 claims a full inspection held it for 82 to
90 ms on an idle host, and now holds it for under 1 ms whatever the claim history.

Display reads take no section at all. The dashboard board and task detail, readiness (and the
fleet drains rows built from it), Jobs title labels and resource profiles' `no-diff-expected`
lookup read through the `TaskV2Store::observe_*` methods (`task/observation.rs`). Those
answer from the settled snapshot: the generated index validated without persisting proofs, settled
envelopes and bundles, and registry projections. They never settle a pending commit, repair the
index or enter the commit boundary, so no partition section can stall them. A read they make can
still wait on the lock of the task's own bundle, and the two kinds of read differ in whether they
take it:

- **Metadata-only observation** selects candidates from index rows and envelopes. An envelope read
  holds no bundle lock: a bundle whose envelope a live writer is rewriting reads as absent, and a
  coordinated commit's decided envelope can supply a row while its apply still runs, so the listed
  status can already be the decided one. A stale index row is the exception. It is read from its
  settled bundle under that bundle's shared lock, so it waits as full hydration does. An
  `EnvelopeOnly` page is built from the envelope alone, with no comments, history, artifacts or
  body documents.
- **Full bundle hydration** (a full row or task detail) reads the whole bundle under its shared
  per-bundle lock, unless a freshness stamp serves a remembered row. A writer holding that
  bundle's lock delays the read, including the whole apply of a commit that selection chose by
  its decided envelope. An apply does not hold the partition boundary, so that wait is confined to
  reads of that one task's bundle: other tasks' reads, and partition sections that do not read it,
  proceed.

Three mechanisms stay distinct. The per-bundle read lock is taken by full reads, by stale-row
reads and by writers on that bundle. The partition boundary is never entered by observation. The
coordinated fallback settles what the snapshot cannot serve: a bundle whose interrupted commit
awaits replay is refused by observation, and a task detail or board page then takes the
coordinated read, which settles it. Admission and task mutation keep their coordinated reads.
Nothing observed may feed a decision that admits or writes.

A pass that makes many task reads (a search, the config view's review section) enters one shared
section around all of them with `TaskV2Store::in_read_section`. Its nested reads re-enter
that section, so the pass queues, takes the locks and writes its holder record once instead of
once per read. Inside it, a pass must not wait on another thread's task reads or request an
admission: either would wait behind the shared lock the pass itself holds.

Long-hold diagnostics snapshot each lock's duration after holder cleanup and
descriptor close. They include named `holder record`, `holder cleanup`, `lock release`
and `interrupted commit check` steps alongside operation and recovery work.
Release reports are emitted only after the enclosing lock helper scopes have
released and removed their re-entrancy records. This keeps slow synchronous
tracing I/O out of the host and partition critical sections; emitting a
partition report before releasing the host could otherwise add seconds of
unattributed host hold time. Holder cleanup stays under its lock so it cannot
erase a subsequent exclusive holder's record.

The deterministic public task-store API experiment is
`cargo test -p orbit-store --lib task_read_report_latency_probe -- --ignored --nocapture`.
It uses eight representative task bundles, a synchronized admission whose work
is 80 ms, and a subscriber held for 2.2 seconds at its first release report.
It prints ten sequential task-show API reads and ten searches with wall time,
exit code and hold diagnostics. Run the same fixture against base and candidate
production code. `slow_release_reports_do_not_hold_task_boundaries` provides the
ordinary regression check without a timed performance assertion.

**One durable commit decision.** A journal row in the host store database:

| Step | What happens | What a crash here means |
|---|---|---|
| Prepare | Name the task's commit lease, `<partition>/.task-commit-applying/<task>`: a file the committer keeps locked until its apply finishes, under the task's bundle lock, which it took before reading the bundle and keeps as long. Then a `prepared` journal row carrying the bundle-side intent | Undecided: recovery abandons it; the task is untouched |
| Decide | **Commit point.** One SQLite transaction inserts reservations/coordination rows, checks and replaces lifecycle rows, releases the settling claim’s reservation, and flips the journal to `committed`. Then `task.yaml` is published without syncs, so lock-free envelope readers see the decided status | Decided: recovery replays the apply |
| Apply | After the admission section has released the partition, still under the bundle lock and lease: truncate `events.jsonl` to the intent's recorded pre-apply length (nothing to do, and no sync, when it is already there), append its events in one write and one sync, replay summary/comments/artifact bytes and manifest, republish `task.yaml` durably, settle the row `applied`, update the registry index, then unname the lease and release the bundle | Still decided: the next entrant replays it again |

Recovery reads only `prepared` and `committed` rows; an `applied` or `aborted` row is never read
again. `orbit gc journal` deletes applied rows older than 14 days, keeping each
task's newest applied row. It selects candidates in one read and deletes them by key in short
batches, and it never selects a row recovery would replay.

Nothing infers the decision from bundle contents, and nothing tries to un-publish an envelope.
Because no bundle file but `task.yaml` is touched before the apply, and that only after the
commit point, a pre-commit failure has nothing to compensate beyond the journal row and the
lease.

Only the prepare and the decision exclude the partition. Every file sync a commit requests is
in its apply, after the section, so a writer to another task in the partition waits for one
task's decision, not for its publication. Under concurrent claim
mutations with real syncs on ext4 the exclusive hold fell from p50 ~24 ms to ~1.2 ms
(`exclusive_claim_sections_stay_short_under_concurrent_durable_mutations`, run on demand).
A thread that commits a task twice in one section applies the first commit before the second
reads the bundle.

**Recovery before exposure.** A dead lease signals an interrupted commit. A live committer holds
its lease's lock from before it prepares until it has applied, and the kernel drops a dead
process's locks but not its files, so a lease nobody holds belongs to a commit that crashed.
Every entrant checks the partition's leases: a store read before it reads, an ordinary section
once it holds the partition shared, an admission once it holds it exclusively. Finding a dead
one, it drops any shared acquisition and settles the journal exclusively. An undecided row is
abandoned, a decided one is replayed under the task's bundle lock, and a row whose lease is
still held is left to its live committer. A bundle reader or writer that meets a dead lease
under the bundle lock is refused until that replay, so a half-applied task is never read or
written over. A live apply blocks full bundle reads of its own task for its duration, and no
other task's reads or partition sections. Listings that already tolerate a bundle in flight
may show the decided envelope while its history is still being applied.

The lease's name is not synced, which keeps every sync out of the section. A host crash can
therefore lose a lease whose decision survived, so opening a partition's boundary, which every
process does before it reads, replays any unsettled row whose lease nobody holds. Detection
never rests on lease files alone: the interrupted check, the sidecar
fast path's nothing-to-recover check and pending recovery all also consult the unsettled
journal rows and probe each row's lease. A committer settles its row before it drops its lease,
and may do both between the read of the rows and a probe, so a lease that is not held counts only
while its row, read again, is still unsettled. A
compensation or replay that fails leaves the lease dead and returns the error: the partition
stays closed until recovery succeeds, rather than opening with unknown commit state.

## Integration API

Compose the participants together so every instance shares the same locks and decision journal:

```rust
let backends = orbit_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(registry, partition_id, store)?;
let boundary = backends.commit_boundary.clone(); // task + reservation backends share it
```

Publish a decision, optionally inside a section that also covers the readiness reads:

```rust
boundary.with_admission(|| {
    // Readiness, dependencies, ordering, conflicts: read through the ordinary
    // task APIs. Nothing an ordinary write could change moves under them.
    let outcome = boundary.commit_task_transition(&TaskCoordinationCommitParams {
        task_id,
        actor,
        expected_status: vec![TaskStatus::Backlog], // compare-and-set inside the boundary
        status: Some(TaskStatus::InProgress),
        status_event: Some("pulled_by".into()),
        status_note,
        append_history,
        reservation: Some(reserve_params), // the task's own canonical footprint
        rows: vec![TaskCoordinationRow { kind, row_id, payload_json }],
    })?;
    Ok(outcome)
})
```

`TaskCoordinationCommitOutcome` is the full result vocabulary: `Committed` (durable, with the
reservation result and journal id), `Stale` (compare-and-set refused), `Conflicted`
(reservation overlap), `RowExists` (a coordination row identity was already published). Only
`Committed` writes anything.

Coordination rows are the generic slot for a caller's own durable coordination records — an
admission receipt, a claim, a tombstone. `(workspace_id, kind, row_id)` is unique, so replaying
a commit under an identity that already exists is refused by the database rather than
duplicated, and `TaskCommitBoundary::coordination_rows` reads them back after recovery settles.
The boundary stores `payload_json` without interpreting it: receipt schema, claim phases,
replay semantics, and retention belong to the caller, not here.

Call execution-claim rules through `backends.task.coordination`. This
`TaskCoordination` holds the partition's `Arc<TaskCommitBoundary>` and uses
its sections, record operations and commit. Ordinary task and reservation
writers consult the same rules inside their existing sections.

Opening a boundary installs `CommitChecks` from the claim unit before any
journal recovery. The commit calls the unscoped-write guard inside admission.
It prepares evidence under the bundle lock, asks for the overlap notice that
goes into the deciding SQLite transaction, and stamps failure receipts inside
that transaction. Deferred apply and crash replay record lease overlaps and
apply the evidence from the persisted intent. The checks borrow the boundary
running the operation, so opening a partition can replay before returning its
first shared handle.

Internal claim lifecycle uses the same boundary. `ClaimInvocation` is supplied by trusted
runtime code, never deserialized from tool input. Current claim, machine, immutable bound run,
and phase are checked under exclusive serialization; the SQL decision also compares the old
claim/state payloads before replacing them. Mutation receipts deduplicate exact retries; a
retry replays its receipt in an ordinary section, so it does not exclude the partition's
readers. A check across claims (a leaf run bound to another attempt, a task's release budget)
asks SQL for the lifecycle rows that mention the run or task and decodes only those, never the
partition's whole claim history, inside the exclusive section. Recovery
revokes authority and refuses unresolved external merge intent; it does not infer failure from age
or reservation expiry. Read-only claim inspection refuses pending repair rather than replaying it.

Journal intent schema 2 includes replayable evidence. Schema 1 remains readable with empty evidence;
older binaries refuse schema 2. Comment replay records the original log length, artifact replay
writes the recorded bytes/manifest, and summary replay writes the recorded content. A crash after
the decision leaves a repair obligation, never a successful partial settlement.

Before preparing the journal, claimed evidence checks the combined artifact manifest for
file/ancestor conflicts and verifies that existing destination parents are directories and
replacement destinations are files. These checks run under admission and bundle locks, before
any artifact writes or commit lease, so an impossible artifact topology cannot create a
durable replay obligation. Nested files and replacements retain the same recovery protocol.

## Composition and cost

Runtime builder branches use `workspace_coordinated_backends`, including explicit
data roots, checkoutless partitions, and alternate runtime constructors. Observation-only
opens use `workspace_observational_backends` when a read-only command's partition is absent
or coordination setup encounters a filesystem permission denial. This includes writable
runtime opens before CLI tool dispatch: an absent partition reads as empty, and an actual
mutation still fails at its storage write. The observation handle creates no partition,
lock, or journal marker during construction on a settled partition, and retains
journal-binding verification. Recovery is fenced before exposure there too: when an
unsettled journal row's lease nobody holds, a handle that may write replays the decision
as the normal constructor does, and a genuinely read-only handle (a read-only store or
registry) refuses construction with a recovery-required error instead of exposing the
unapplied task, history, comment, artifact or reservation sidecars as settled. Reads
through a composed handle likewise settle or fail before exposing state, never serving
the old sidecars while recovery is owed. The task and
reservation stores come from the same composition. The durable
`.task-commit-required` marker binds an activated partition to its coordination journal,
and a composition opened against a different journal is rejected. Maintenance/import
operations must be quiesced separately.

Ordinary operations remain concurrent under shared host and partition locks. An admission
section excludes its own partition's writers. It excludes writers across the host registry
only while a decision checks a cross-workspace dependency. A partition-scoped section reaching
such a dependency stops before it writes anything, and the decision is taken again in a
host-wide section. Recovery nesting is tracked per partition rather than by a process-wide
depth.

Owner admission applies the shared completed-archive dependency rule to status history
from canonical bundles inside that lock, after recovering each registered dependency owner.
An archived prerequisite counts as done only when its readable history reached done and
then remained done or archived. Queue depth and claim selection use the same projection;
the prerequisite's stored status stays archived. Abandoned or reopened archives, rejected
or missing prerequisites, and histories without completion remain unsatisfied. Damaged
event logs abort admission without changing a dependent or creating a claim.

Internal distributed admission builds on this journal. Dependent rows can be finalized from
the reservation result inside the deciding SQLite transaction, so the receipt captures the
actual reservation ID and expiry atomically. Idle receipts use a SQL-only transaction because
there is no task bundle to publish. Receipt compaction replaces the payload with a permanent
tombstone; it never deletes the request identity and refuses unsettled claims.

The pull and drain verbs (`orbit.task.pull`, `orbit.drain.*`) are absent from the public MCP
tool list and reach an owner through the internal drain protocol. Generic task writes refuse
active execution claims; claimed work writes through claim-scoped mutations. A live landing attempt
records its completion hold (the `completion_held` history entry and comment) through the handed-off
claim as `RecordLandingCompletionHold`, never as an unscoped update. There are two exceptions.
`update_task_document` admits an operator's change of the task's hold and nothing else: under the
lock it refuses a change of any tag but `no-drain` and a release without a recorded hold, and it
records no creation grant. The other is an
operator's comment-only update: orbit-core flags it, and `update_task_history` admits it under
the claim only when its sole effect is appending one comment, recording no creation grant.
Every other write inside that update still takes the ordinary fence. Frozen
claim footprints also participate in ordinary reservation conflicts after TTL expiry.
Backlog admission and readiness include those frozen footprints even when
the owner's task envelopes or local leaf runs do not show the follower's
work. Explicit task selection passes through the owner-wave admission
section too: an overlapping live claim defers the task as a lock conflict
before a leaf run is created, naming the claiming task and run. Releasing
the claim makes the task eligible on the next pass, subject to other gates.
`no-diff-expected` candidates publish an empty owner-wave footprint and do
not wait on other tasks' claims. Explicit file reservations still apply.
Claims whose task is known to carry `no-diff-expected` hold no context lock
in backlog admission, readiness or the owner-wave section, even when their
frozen footprint is nonempty. Their same-task admission and write fences
remain in force. A claim whose task metadata is unavailable retains its
frozen surface as a conservative lock holder.
A coordinated record update that starts work (`started`, `pulled_by` or
`resume_readmitted` into `in-progress`) runs the ordinary footprint guard
before its companion artifact, document and history writes, against the
footprint the update would start on; the guard inside `update_task_history`,
under the task lock, remains the authoritative check. A claim refusal
therefore leaves the task's fields, status, history and artifacts unchanged,
while a proposed task's separate approval write to `backlog` still stands
and is named in the refusal.

A record update whose only document change is attribution (`planned_by`,
`implemented_by`) publishes it in the `update_task_history` commit, so a
transition that names who did the work costs one bundle commit, and a refused
transition leaves the attribution unwritten. Any other document change keeps
its own commit ahead of the history write.

## When to reach for it

- **Two storage technologies must publish one fact**, and one of them has no rollback for what
  it already published. Record the decision once; make everything else a replay of it.
- **A decision must be made from state that cannot move under it.** Put the readers and the
  commit in the same exclusive section, and make every ordinary writer take the shared side —
  a lock held only around the final writes does not prevent the check from going stale. Keep
  that section proportional to the one decision: select candidates before it, under the shared
  side, and inside it re-read and re-check only what the chosen candidate's decision rests on,
  so a stale selection can defer a candidate but never admit it (pull admission, ORB-14724).

## When NOT to

- **A single-store write.** One SQLite transaction, or the bundle's own `PendingWriteGuard`,
  already gives atomicity with far less machinery.
- **A general distributed-transaction framework.** This boundary is deliberately one shape —
  one task transition plus its reservation and coordination rows — because that shape can be
  replayed deterministically. A generic multi-resource transaction manager cannot.

Coordinated activation pins the partition to its canonical file-backed journal path.
A second composition using another database is refused; dependency recovery also
checks this binding before reading a foreign partition. Moving a journal requires
an explicit offline migration of its binding, not an implicit reopen.

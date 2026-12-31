//! Durable commit/recovery protocol for a multi-file task-bundle update.
//!
//! `.pending-write.yaml` is the recovery evidence. It records jsonl lengths,
//! the pre-image envelope digest, and document bodies *before* mutation,
//! with the write's identity: the task, a generation the host store hands
//! out (it rises with every write and is never reused), and the step it
//! holds in the reserved call running on the writer's thread, if any.
//!
//! 1. Under the bundle's write lock, the host store gives the write its
//!    generation and prepared step; then the pending record is written
//!    (durable), in phase `prepared`.
//! 2. Apply document rewrites and jsonl appends.
//! 3. COMMIT POINT. Each write has one commit file: `task.yaml`, or for an
//!    artifact write the artifact manifest, which is its own write and step
//!    ahead of the envelope write that follows it. A write that publishes a
//!    changed commit file first records the digest of the bytes it is about
//!    to publish, then commits at the durable publish (temp `fsync`, rename,
//!    parent `fsync`). A write that does not, or whose bytes are unchanged,
//!    commits by durably moving the record's phase to `committed`. No commit
//!    is inferred from equal bytes.
//! 4. Still under the lock, the receipt (committed or aborted) is stored in
//!    the host store, and only then is the pending record removed. A receipt
//!    that cannot be stored leaves the record for the next writer.
//!
//! Failure before commit, in-process or on crash: abort restores documents,
//! truncates jsonl to the recorded lengths, stores the aborted receipt, and
//! removes pending. The bundle returns to its pre-call state.
//!
//! The next writer settles a leftover record before anything else, from the
//! record alone: phase `committed`, or the commit file equal to the recorded
//! after-image, is committed; the commit file equal to its pre-image is not;
//! anything else is unknown, and the record and the bundle stay as found.
//! A reader that cannot write shows the settled state when the record
//! decides it on disk (the pre-image, or a durable `committed` phase) and
//! otherwise reports that recovery is required. It never shows a mix.
//!
//! A journal is evidence, not trusted input: before abort or the read view
//! touches anything, its documents must be exactly the canonical slots and its
//! log lengths must fit the logs on disk. A journal that fails keeps the bundle
//! and the record as found and reports the cause.
//!
//! Failure during abort/recovery: pending remains. The next recover retries.
//! A settled event/envelope mismatch with no pending file is corruption.
//!
//! Every bundle writer must recover before it mutates: [`PendingWriteGuard`]
//! does so on `begin`, and the repository's bundle write lock does so for
//! every writer it admits, including coordinated commits and their replay.

mod guard;
mod read_view;
mod record;
mod recovery;

pub(crate) use guard::{BundleWriteLedger, PendingWriteGuard, publish_envelope};
#[cfg(test)]
pub(crate) use guard::{drop_fault, finish_checkpoint};
pub(crate) use read_view::{
    apply_pending_read_view, apply_pending_task_fields_view, check_envelope_pending_write,
    check_manifest_pending_write, pending_committed_events_len, read_pending_events_prefix,
};
pub(crate) use record::{PENDING_WRITE_FILE_NAME, has_pending_write, validate_log_bound};
pub(crate) use recovery::{
    EnvelopeSettlement, recover_pending_bundle_at, recover_pending_write, truncate_jsonl_file,
};

#[cfg(all(not(test), feature = "test-support"))]
pub(crate) use guard::{drop_fault, finish_checkpoint};

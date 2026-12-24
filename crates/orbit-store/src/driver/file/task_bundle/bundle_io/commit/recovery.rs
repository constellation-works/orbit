//! Pending-write settlement, pre-image restoration, receipts, and JSONL
//! rollback truncation.

use orbit_common::OrbitError;
use orbit_common::fs::io::{atomic_write_text, sync_parent_dir, with_exclusive_file_lock};
use orbit_types::task::{TASK_COMMENTS_FILE_NAME, TASK_EVENTS_FILE_NAME};
use std::fs::{File, OpenOptions};
use std::path::Path;

use super::guard::BundleWriteLedger;
use super::record::{
    CommitFile, PendingPhase, PendingWrite, Verdict, read_pending, remove_pending_file,
    validate_log_bounds,
};
use crate::contract::{AuditStepOutcome, BundleWriteReceipt};
use crate::driver::file::task_bundle::bundle_io::{self, TaskBundleV2, read_bundle_at};
use crate::driver::file::task_bundle::bundle_lock_target;

/// Result of checking `.pending-write.yaml` against the current `task.yaml`.
pub(crate) enum EnvelopeSettlement {
    /// Either no pending write exists or `task.yaml` still matches its
    /// pre-image digest.
    Settled,
    /// `.pending-write.yaml` exists beside a changed `task.yaml`, so a reader
    /// without an active writer must require recovery.
    RecoveryRequired(OrbitError),
}

/// What a reader without the write lock may show of a bundle with a
/// pending record.
pub(super) enum PendingWriteInspection {
    None,
    /// Not committed: the record's pre-image is the bundle.
    PreImage(PendingWrite),
    /// Durably committed by the record's phase: the files are the bundle.
    CommittedInPlace,
    /// Committed by a publication of this commit file that may not be
    /// durable yet, or unknown: only a writer may settle it.
    Unsettled(CommitFile),
}

/// Recover a leftover pending write under the bundle lock, then read.
///
/// Without the host store this can settle only a record that holds no
/// call's step; one that does is left for a writer that can store its
/// receipt.
pub(crate) fn recover_pending_bundle_at(bundle_dir: &Path) -> Result<TaskBundleV2, OrbitError> {
    with_exclusive_file_lock(&bundle_lock_target(bundle_dir), "task artifact v2", || {
        recover_pending_write(bundle_dir, None)?;
        read_bundle_at(bundle_dir)
    })
}

/// Settle a leftover pending write: decide it from the record, finish or
/// roll it back on disk, store its receipt in `ledger`, and only then remove
/// the record. Call under the bundle's write lock, before anything else
/// touches the bundle.
///
/// An undecidable record, a receipt the host store refuses, or a record
/// holding a call's step with no `ledger` to receive it keeps the record
/// and the bundle as found, and is an error.
pub(crate) fn recover_pending_write(
    bundle_dir: &Path,
    ledger: Option<&dyn BundleWriteLedger>,
) -> Result<(), OrbitError> {
    let Some(pending) = read_pending(bundle_dir)? else {
        return Ok(());
    };
    match pending.decide(bundle_dir)? {
        Verdict::NotCommitted => settle_not_committed(bundle_dir, &pending, ledger),
        Verdict::Committed => {
            // The original rename may have returned a sync error. Make the
            // published file durable before discarding its recovery record.
            let path = pending.commit_file.path(bundle_dir);
            let parent = path.parent().unwrap_or(bundle_dir);
            let dir = File::open(parent).map_err(|err| OrbitError::from_write_io(parent, err))?;
            sync_parent_dir(&dir).map_err(|err| OrbitError::from_write_io(parent, err))?;
            store_receipt(ledger, &pending, Verdict::Committed)?;
            remove_pending_file(bundle_dir)
        }
        Verdict::Unknown => Err(OrbitError::Store(format!(
            "pending-write record at {} cannot be settled: {} is neither the image before the \
             interrupted write nor the one it published; the record and the bundle are kept as \
             found",
            bundle_dir.display(),
            pending.commit_file.name()
        ))),
    }
}

/// Roll a write that did not commit back to its pre-image, store its
/// aborted receipt, then remove its record.
pub(super) fn settle_not_committed(
    bundle_dir: &Path,
    pending: &PendingWrite,
    ledger: Option<&dyn BundleWriteLedger>,
) -> Result<(), OrbitError> {
    restore_pre_image(bundle_dir, pending)?;
    store_receipt(ledger, pending, Verdict::NotCommitted)?;
    remove_pending_file(bundle_dir)
}

/// Store the receipt `verdict` gives `pending`'s step, if it holds one.
pub(super) fn store_receipt(
    ledger: Option<&dyn BundleWriteLedger>,
    pending: &PendingWrite,
    verdict: Verdict,
) -> Result<(), OrbitError> {
    let Some(step) = pending.step_ref() else {
        return Ok(());
    };
    let outcome = match verdict {
        Verdict::Committed => AuditStepOutcome::Committed,
        Verdict::NotCommitted => AuditStepOutcome::Aborted,
        Verdict::Unknown => return Ok(()),
    };
    let target = pending.target.as_deref().unwrap_or_default();
    let Some(ledger) = ledger else {
        return Err(OrbitError::Store(format!(
            "the interrupted write to task {target} is step {} of execution '{}', and its \
             receipt needs the host store; the next task write through Orbit settles it",
            step.step, step.execution_id
        )));
    };
    ledger.settle(&BundleWriteReceipt {
        step: &step,
        target,
        generation: pending.generation,
        outcome,
    })
}

pub(super) fn inspect_pending_write(
    bundle_dir: &Path,
) -> Result<PendingWriteInspection, OrbitError> {
    let Some(pending) = read_pending(bundle_dir)? else {
        return Ok(PendingWriteInspection::None);
    };
    if !pending.is_legacy() && pending.phase == PendingPhase::Committed {
        return Ok(PendingWriteInspection::CommittedInPlace);
    }
    if pending.decide(bundle_dir)? == Verdict::NotCommitted {
        return Ok(PendingWriteInspection::PreImage(pending));
    }
    Ok(PendingWriteInspection::Unsettled(pending.commit_file))
}

/// Put back what the record says the bundle held before its write. Safe to
/// repeat: a second pass finds the logs already at their lengths and writes
/// the same documents.
fn restore_pre_image(bundle_dir: &Path, pending: &PendingWrite) -> Result<(), OrbitError> {
    validate_log_bounds(bundle_dir, pending)?;
    truncate_jsonl_file(&bundle_dir.join(TASK_EVENTS_FILE_NAME), pending.events_len)?;
    truncate_jsonl_file(
        &bundle_dir.join(TASK_COMMENTS_FILE_NAME),
        pending.comments_len,
    )?;
    for (name, content) in &pending.documents {
        let path = bundle_dir.join(name);
        atomic_write_text(&path, content).map_err(|err| OrbitError::from_write_io(&path, err))?;
    }
    Ok(())
}

/// Cut a JSONL sidecar back to a recorded length.
///
/// Both recovery paths use it: the pending-write rollback restores a bundle's
/// pre-call state, and the commit-boundary replay drops any partial tail
/// before re-appending its intent rows.
pub(crate) fn truncate_jsonl_file(path: &Path, len: u64) -> Result<(), OrbitError> {
    let mut options = OpenOptions::new();
    options.write(true);
    match bundle_io::open_bundle_file_no_follow(path, &mut options) {
        Ok(file) => {
            let actual = file
                .metadata()
                .map_err(|err| OrbitError::from_write_io(path, err))?
                .len();
            // Already at that length: nothing to cut, and the next append's
            // sync covers the file's length anyway.
            if actual == len {
                return Ok(());
            }
            // `set_len` would zero-extend a shorter log to an unverified length.
            if actual < len {
                return Err(OrbitError::Store(format!(
                    "cannot roll back {} to {len} bytes: it holds only {actual}",
                    path.display()
                )));
            }
            file.set_len(len)
                .map_err(|err| OrbitError::from_write_io(path, err))?;
            orbit_common::fs::io::sync_file(&file)
                .map_err(|err| OrbitError::from_write_io(path, err))?;
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && len == 0 => Ok(()),
        Err(err) => Err(OrbitError::from_write_io(path, err)),
    }
}

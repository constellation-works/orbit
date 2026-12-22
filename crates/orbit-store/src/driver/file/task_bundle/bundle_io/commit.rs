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

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod drop_fault {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    thread_local! {
        static ABANDON: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub(crate) fn set_abandon(bundle_dir: PathBuf) {
        let canonical = std::fs::canonicalize(&bundle_dir).unwrap_or(bundle_dir);
        ABANDON.with(|slot| *slot.borrow_mut() = Some(canonical));
    }

    pub(super) fn take_abandon(bundle_dir: &Path) -> bool {
        let canonical =
            std::fs::canonicalize(bundle_dir).unwrap_or_else(|_| bundle_dir.to_path_buf());
        ABANDON.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_ref().is_some_and(|target| target == &canonical) {
                *slot = None;
                true
            } else {
                false
            }
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod finish_checkpoint {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    struct FinishHook {
        target: PathBuf,
        hook: Box<dyn FnOnce()>,
    }

    thread_local! {
        static HOOK: RefCell<Option<FinishHook>> = const { RefCell::new(None) };
    }

    pub(crate) fn set(bundle_dir: PathBuf, hook: impl FnOnce() + 'static) {
        let canonical = std::fs::canonicalize(&bundle_dir).unwrap_or(bundle_dir);
        HOOK.with(|slot| {
            *slot.borrow_mut() = Some(FinishHook {
                target: canonical,
                hook: Box::new(hook),
            });
        });
    }

    pub(super) fn run(bundle_dir: &Path) {
        let canonical =
            std::fs::canonicalize(bundle_dir).unwrap_or_else(|_| bundle_dir.to_path_buf());
        let hook = HOOK.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_ref().is_some_and(|item| item.target == canonical) {
                slot.take().map(|item| item.hook)
            } else {
                None
            }
        });
        if let Some(hook) = hook {
            hook();
        }
    }
}

use orbit_common::OrbitError;
use orbit_common::fs::io::{
    StagedTextFile, atomic_write_text, sync_parent_dir, with_exclusive_file_lock,
};
use orbit_common::security::release::sha256_hex;
use orbit_types::task::{
    ArtifactManifestV2, TASK_ACCEPTANCE_FILE_NAME, TASK_ARTIFACT_MANIFEST_FILE_NAME,
    TASK_ARTIFACTS_DIR_NAME, TASK_COMMENTS_FILE_NAME, TASK_DESCRIPTION_FILE_NAME,
    TASK_ENVELOPE_FILE_NAME, TASK_EVENTS_FILE_NAME, TASK_EXECUTION_SUMMARY_FILE_NAME,
    TASK_PLAN_FILE_NAME, TaskEnvelopeV2,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::panic::Location;
use std::path::{Path, PathBuf};

use super::{
    TaskBundleV2, read_bundle_at, read_required_bytes, read_required_text, scan_jsonl_records,
};
use crate::contract::{AuditStepOutcome, AuditStepRef, BundleWriteReceipt, PreparedBundleWrite};
use crate::driver::file::yaml::{serialize_yaml_with, write_yaml_durable_with};

pub(crate) const PENDING_WRITE_FILE_NAME: &str = ".pending-write.yaml";

const PENDING_WRITE_SCHEMA_VERSION: u32 = 2;

/// A record an older binary left: no identity and no phase. It is settled by
/// that binary's rule, a changed envelope meaning committed, and has no
/// receipt to store.
const LEGACY_PENDING_WRITE_SCHEMA_VERSION: u32 = 1;

const DOCUMENT_FILES: [&str; 4] = [
    TASK_DESCRIPTION_FILE_NAME,
    TASK_ACCEPTANCE_FILE_NAME,
    TASK_PLAN_FILE_NAME,
    TASK_EXECUTION_SUMMARY_FILE_NAME,
];

/// The file whose publication commits a write.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum CommitFile {
    #[default]
    Envelope,
    /// An artifact write: its blobs are written first and the manifest that
    /// names them is published last.
    ArtifactManifest,
}

impl CommitFile {
    fn name(self) -> &'static str {
        match self {
            Self::Envelope => TASK_ENVELOPE_FILE_NAME,
            Self::ArtifactManifest => "the artifact manifest",
        }
    }

    fn path(self, bundle_dir: &Path) -> PathBuf {
        match self {
            Self::Envelope => bundle_dir.join(TASK_ENVELOPE_FILE_NAME),
            Self::ArtifactManifest => bundle_dir
                .join(TASK_ARTIFACTS_DIR_NAME)
                .join(TASK_ARTIFACT_MANIFEST_FILE_NAME),
        }
    }

    /// The digest of this file in `bundle_dir` now; `None` when it does not
    /// exist, which only a manifest may.
    fn sha256(self, bundle_dir: &Path) -> Result<Option<String>, OrbitError> {
        let path = self.path(bundle_dir);
        match super::read_bundle_file_bytes(&path) {
            Ok(bytes) => Ok(Some(sha256_hex(&bytes))),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound && self != Self::Envelope => {
                Ok(None)
            }
            Err(err) => Err(OrbitError::from_write_io(&path, err)),
        }
    }
}

/// Where a pending write stands on disk.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum PendingPhase {
    /// Begun: committed only if the commit file now holds the recorded
    /// after-image.
    #[default]
    Prepared,
    /// Durably committed by the record itself, for a write that left its
    /// commit file unchanged.
    Committed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PendingWrite {
    schema_version: u32,
    events_len: u64,
    comments_len: u64,
    envelope_sha256: String,
    documents: BTreeMap<String, String>,
    /// The task written. Absent only in a legacy record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    /// The write's generation among the bundle's writes; 0 in a legacy
    /// record.
    #[serde(default)]
    generation: i64,
    /// The call whose step this write is, when one was reserved in the host
    /// store; `step` is set exactly when this is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    execution_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    step: Option<i64>,
    #[serde(default)]
    phase: PendingPhase,
    #[serde(default)]
    commit_file: CommitFile,
    /// The manifest's digest before an artifact write; absent when there was
    /// none, and for any other write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manifest_sha256: Option<String>,
    /// The digest of the commit file this write publishes, recorded before the
    /// publish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    published_sha256: Option<String>,
}

impl PendingWrite {
    fn is_legacy(&self) -> bool {
        self.schema_version == LEGACY_PENDING_WRITE_SCHEMA_VERSION
    }

    fn step_ref(&self) -> Option<AuditStepRef> {
        Some(AuditStepRef {
            execution_id: self.execution_id.clone()?,
            step: self.step?,
        })
    }

    /// The commit file's digest before the write.
    fn before_sha256(&self) -> Option<&str> {
        match self.commit_file {
            CommitFile::Envelope => Some(&self.envelope_sha256),
            CommitFile::ArtifactManifest => self.manifest_sha256.as_deref(),
        }
    }

    /// Decide the write from the record and its commit file now in
    /// `bundle_dir`.
    fn decide(&self, bundle_dir: &Path) -> Result<Verdict, OrbitError> {
        Ok(self.verdict(self.commit_file.sha256(bundle_dir)?.as_deref()))
    }

    /// Decide the write from the record and `current`, its commit file's
    /// digest now.
    fn verdict(&self, current: Option<&str>) -> Verdict {
        if self.is_legacy() {
            return if current == self.before_sha256() {
                Verdict::NotCommitted
            } else {
                Verdict::Committed
            };
        }
        if self.phase == PendingPhase::Committed {
            return Verdict::Committed;
        }
        if current == self.before_sha256() {
            return Verdict::NotCommitted;
        }
        if current.is_some() && current == self.published_sha256.as_deref() {
            return Verdict::Committed;
        }
        Verdict::Unknown
    }
}

/// What a pending record says about its write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Committed,
    NotCommitted,
    /// The commit file is neither image the record knows.
    Unknown,
}

/// The host store's side of a task bundle write: it gives the write its
/// generation and, when a reserved call is running on this thread, its
/// prepared step, before any file changes; and it stores the receipt that
/// settles that step. Implemented by the host store.
pub(crate) trait BundleWriteLedger {
    /// The next generation of `target`'s bundle, and the write's prepared
    /// step. `code_path` names the writer.
    fn prepare(
        &self,
        target: &str,
        code_path: &'static Location<'static>,
    ) -> Result<PreparedBundleWrite, OrbitError>;

    /// Store `receipt`. The same receipt again changes nothing; a step that
    /// says otherwise, or is missing, is an error.
    fn settle(&self, receipt: &BundleWriteReceipt<'_>) -> Result<(), OrbitError>;
}

pub(crate) struct PendingWriteGuard<'l> {
    bundle_dir: PathBuf,
    pending: PendingWrite,
    ledger: &'l dyn BundleWriteLedger,
    committed: bool,
}

impl<'l> PendingWriteGuard<'l> {
    /// Settle any leftover record, then begin `target`'s write, which
    /// commits at `task.yaml`: take its generation and step from `ledger` and
    /// write the record. Call under the bundle's write lock.
    #[track_caller]
    pub(crate) fn begin(
        bundle_dir: &Path,
        target: &str,
        ledger: &'l dyn BundleWriteLedger,
    ) -> Result<Self, OrbitError> {
        Self::start(
            bundle_dir,
            target,
            CommitFile::Envelope,
            ledger,
            Location::caller(),
        )
    }

    /// [`Self::begin`] for an artifact write, which commits at the artifact
    /// manifest and changes nothing else a reader sees.
    #[track_caller]
    pub(crate) fn begin_manifest(
        bundle_dir: &Path,
        target: &str,
        ledger: &'l dyn BundleWriteLedger,
    ) -> Result<Self, OrbitError> {
        Self::start(
            bundle_dir,
            target,
            CommitFile::ArtifactManifest,
            ledger,
            Location::caller(),
        )
    }

    fn start(
        bundle_dir: &Path,
        target: &str,
        commit_file: CommitFile,
        ledger: &'l dyn BundleWriteLedger,
        code_path: &'static Location<'static>,
    ) -> Result<Self, OrbitError> {
        recover_pending_write(bundle_dir, Some(ledger))?;
        let mut pending = snapshot_pending(bundle_dir)?;
        pending.commit_file = commit_file;
        if commit_file == CommitFile::ArtifactManifest {
            pending.manifest_sha256 = commit_file.sha256(bundle_dir)?;
        }
        let prepared = ledger.prepare(target, code_path)?;
        pending.target = Some(target.to_owned());
        pending.generation = prepared.generation;
        if let Some(step) = prepared.step {
            pending.execution_id = Some(step.execution_id);
            pending.step = Some(step.step);
        }
        if let Err(error) = write_pending(bundle_dir, &pending) {
            // Nothing changed: say so, so the step is not left unknown.
            if let Err(receipt) = store_receipt(Some(ledger), &pending, Verdict::NotCommitted) {
                orbit_common::tracing::warn!(
                    target: "orbit.store.task_bundle_v2",
                    bundle_dir = %bundle_dir.display(),
                    error = %receipt,
                    "could not store the aborted receipt of a bundle write that never began",
                );
            }
            return Err(error);
        }
        Ok(Self {
            bundle_dir: bundle_dir.to_path_buf(),
            pending,
            ledger,
            committed: false,
        })
    }

    /// Publish `envelope` as `task.yaml`: record the digest of the bytes
    /// first, so recovery can tell this publication from any other, then
    /// publish durably. When the bytes change the envelope, the write
    /// commits here. Publish at most once per write.
    pub(crate) fn publish_envelope(&mut self, envelope: &TaskEnvelopeV2) -> Result<(), OrbitError> {
        let yaml = serialize_yaml_with(envelope, |err| OrbitError::Store(err.to_string()))?;
        self.publish(CommitFile::Envelope, &yaml)
    }

    /// [`Self::publish_envelope`] for an artifact write's manifest, after
    /// the blobs it names are written.
    pub(crate) fn publish_manifest(
        &mut self,
        manifest: &ArtifactManifestV2,
    ) -> Result<(), OrbitError> {
        manifest.validate()?;
        let yaml = serialize_yaml_with(manifest, |err| OrbitError::Store(err.to_string()))?;
        self.publish(CommitFile::ArtifactManifest, &yaml)
    }

    /// Commit the write, if its envelope publication did not already, then
    /// store its receipt and remove the record.
    ///
    /// An error means the write did not commit, and dropping the guard
    /// rolls it back. Once it has committed, a receipt that cannot be stored
    /// or a record that cannot be removed is logged, and the record stays
    /// for the next writer to settle.
    pub(crate) fn finish(&mut self) -> Result<(), OrbitError> {
        if !self.committed {
            match self.pending.decide(&self.bundle_dir)? {
                Verdict::NotCommitted => {
                    // Nothing changed the commit file: the record's phase is
                    // the commit point.
                    self.pending.phase = PendingPhase::Committed;
                    if let Err(error) = write_pending(&self.bundle_dir, &self.pending) {
                        self.pending.phase = PendingPhase::Prepared;
                        return Err(error);
                    }
                }
                Verdict::Committed => {}
                Verdict::Unknown => {
                    return Err(OrbitError::Store(format!(
                        "{} at {} changed to content this write did not publish; the \
                         pending-write record and the bundle are kept as found",
                        self.pending.commit_file.name(),
                        self.bundle_dir.display()
                    )));
                }
            }
            self.committed = true;
        }
        #[cfg(any(test, feature = "test-support"))]
        finish_checkpoint::run(&self.bundle_dir);
        if let Err(error) = store_receipt(Some(self.ledger), &self.pending, Verdict::Committed) {
            orbit_common::tracing::warn!(
                target: "orbit.store.task_bundle_v2",
                bundle_dir = %self.bundle_dir.display(),
                error = %error,
                "committed a bundle write but could not store its receipt; the pending-write \
                 record stays for the next writer",
            );
            return Ok(());
        }
        if let Err(error) = remove_pending_file(&self.bundle_dir) {
            orbit_common::tracing::warn!(
                target: "orbit.store.task_bundle_v2",
                bundle_dir = %self.bundle_dir.display(),
                error = %error,
                "failed to remove pending-write record after commit",
            );
        }
        Ok(())
    }

    fn publish(&mut self, commit_file: CommitFile, yaml: &str) -> Result<(), OrbitError> {
        if self.pending.commit_file != commit_file {
            return Err(OrbitError::Store(format!(
                "a write that commits at {} cannot publish {}",
                self.pending.commit_file.name(),
                commit_file.name()
            )));
        }
        let after = sha256_hex(yaml.as_bytes());
        if self.pending.published_sha256.as_deref() != Some(after.as_str()) {
            self.pending.published_sha256 = Some(after);
            write_pending(&self.bundle_dir, &self.pending)?;
        }
        let path = commit_file.path(&self.bundle_dir);
        let mut staged = StagedTextFile::new(&path, yaml)
            .map_err(|err| OrbitError::from_write_io(&path, err))?;
        staged
            .commit()
            .map_err(|err| OrbitError::from_write_io(&path, err))
    }
}

impl Drop for PendingWriteGuard<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        #[cfg(any(test, feature = "test-support"))]
        if drop_fault::take_abandon(&self.bundle_dir) {
            return;
        }
        // A failed parent sync can follow a successful rename. Never compensate
        // a commit file that has already changed; leave the journal for
        // recovery.
        let result = match self.pending.decide(&self.bundle_dir) {
            Ok(Verdict::NotCommitted) => {
                settle_not_committed(&self.bundle_dir, &self.pending, Some(self.ledger))
            }
            Ok(Verdict::Committed | Verdict::Unknown) => return,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            orbit_common::tracing::warn!(
                target: "orbit.store.task_bundle_v2",
                bundle_dir = %self.bundle_dir.display(),
                error = %error,
                "failed to settle bundle write; pending-write record retained",
            );
        }
    }
}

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
enum PendingWriteInspection {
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
    with_exclusive_file_lock(
        &crate::driver::file::task_bundle::bundle_lock_target(bundle_dir),
        "task artifact v2",
        || {
            recover_pending_write(bundle_dir, None)?;
            read_bundle_at(bundle_dir)
        },
    )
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
fn settle_not_committed(
    bundle_dir: &Path,
    pending: &PendingWrite,
    ledger: Option<&dyn BundleWriteLedger>,
) -> Result<(), OrbitError> {
    restore_pre_image(bundle_dir, pending)?;
    store_receipt(ledger, pending, Verdict::NotCommitted)?;
    remove_pending_file(bundle_dir)
}

/// Store the receipt `verdict` gives `pending`'s step, if it holds one.
fn store_receipt(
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

fn inspect_pending_write(bundle_dir: &Path) -> Result<PendingWriteInspection, OrbitError> {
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

fn pending_write_recovery_error(bundle_dir: &Path, commit_file: CommitFile) -> OrbitError {
    let changed = match commit_file {
        CommitFile::Envelope => "envelope",
        CommitFile::ArtifactManifest => "artifact manifest",
    };
    OrbitError::Store(format!(
        "pending-write recovery required for {} before reading the changed {changed}",
        bundle_dir.display()
    ))
}

/// The pending record whose pre-image a reader shows, if any.
fn active_pending_write(bundle_dir: &Path) -> Result<Option<PendingWrite>, OrbitError> {
    match inspect_pending_write(bundle_dir)? {
        PendingWriteInspection::None | PendingWriteInspection::CommittedInPlace => Ok(None),
        PendingWriteInspection::PreImage(pending) => Ok(Some(pending)),
        PendingWriteInspection::Unsettled(commit_file) => {
            Err(pending_write_recovery_error(bundle_dir, commit_file))
        }
    }
}

/// Check whether `bundle_dir`'s `.pending-write.yaml` leaves `task.yaml`
/// readable or requires recovery before exposing the changed envelope.
pub(crate) fn check_envelope_pending_write(
    bundle_dir: &Path,
) -> Result<EnvelopeSettlement, OrbitError> {
    match inspect_pending_write(bundle_dir)? {
        PendingWriteInspection::None
        | PendingWriteInspection::PreImage(_)
        | PendingWriteInspection::CommittedInPlace
        // An artifact write leaves `task.yaml` as it was.
        | PendingWriteInspection::Unsettled(CommitFile::ArtifactManifest) => {
            Ok(EnvelopeSettlement::Settled)
        }
        PendingWriteInspection::Unsettled(CommitFile::Envelope) => {
            Ok(EnvelopeSettlement::RecoveryRequired(
                pending_write_recovery_error(bundle_dir, CommitFile::Envelope),
            ))
        }
    }
}

/// Refuse to show `bundle_dir`'s artifact manifest while an artifact write's
/// publication of it is not settled. Any other pending write leaves the
/// manifest as it was.
pub(crate) fn check_manifest_pending_write(bundle_dir: &Path) -> Result<(), OrbitError> {
    match inspect_pending_write(bundle_dir)? {
        PendingWriteInspection::Unsettled(CommitFile::ArtifactManifest) => Err(
            pending_write_recovery_error(bundle_dir, CommitFile::ArtifactManifest),
        ),
        PendingWriteInspection::None
        | PendingWriteInspection::PreImage(_)
        | PendingWriteInspection::CommittedInPlace
        | PendingWriteInspection::Unsettled(CommitFile::Envelope) => Ok(()),
    }
}

/// Committed `events.jsonl` prefix length whenever a pending record exists
/// that has not durably committed in place. The prefix remains safe even
/// after envelope publication or a failed sync.
pub(crate) fn pending_committed_events_len(bundle_dir: &Path) -> Result<Option<u64>, OrbitError> {
    Ok(read_pending(bundle_dir)?
        .filter(|pending| pending.is_legacy() || pending.phase != PendingPhase::Committed)
        .map(|pending| pending.events_len))
}

/// Read and validate the committed `events.jsonl` prefix recorded by an active
/// pending write.
pub(crate) fn read_pending_events_prefix(
    bundle_dir: &Path,
    events_len: u64,
) -> Result<Vec<orbit_types::task::TaskEventRowV2>, OrbitError> {
    let path = bundle_dir.join(TASK_EVENTS_FILE_NAME);
    let raw = read_required_bytes(&path)?;
    let len = usize::try_from(events_len).map_err(|_| {
        OrbitError::Store(format!(
            "events prefix length overflow at {}",
            path.display()
        ))
    })?;
    if raw.len() < len {
        return Err(OrbitError::Store(format!(
            "truncated task events log at {}: expected at least {} bytes, found {}",
            path.display(),
            len,
            raw.len()
        )));
    }
    super::jsonl::parse_task_events(&path, &raw[..len])
}

/// In-memory abort view of an incomplete pending write so listing does not
/// fail-fast. Persistence is [`recover_pending_write`].
pub(crate) fn apply_pending_read_view(
    bundle_dir: &Path,
    bundle: &mut TaskBundleV2,
) -> Result<(), OrbitError> {
    let Some(pending) = active_pending_write(bundle_dir)? else {
        return Ok(());
    };
    validate_log_bounds(bundle_dir, &pending)?;
    bundle.events = read_jsonl_prefix(&bundle_dir.join(TASK_EVENTS_FILE_NAME), pending.events_len)?;
    bundle.comments = read_jsonl_prefix(
        &bundle_dir.join(TASK_COMMENTS_FILE_NAME),
        pending.comments_len,
    )?;
    if let Some(value) = pending.documents.get(TASK_DESCRIPTION_FILE_NAME) {
        bundle.description = value.clone();
    }
    if let Some(value) = pending.documents.get(TASK_ACCEPTANCE_FILE_NAME) {
        bundle.acceptance = value.clone();
    }
    if let Some(value) = pending.documents.get(TASK_PLAN_FILE_NAME) {
        bundle.plan = value.clone();
    }
    if let Some(value) = pending.documents.get(TASK_EXECUTION_SUMMARY_FILE_NAME) {
        bundle.execution_summary = value.clone();
    }
    Ok(())
}

pub(crate) fn publish_envelope(path: &Path, envelope: &TaskEnvelopeV2) -> Result<(), OrbitError> {
    let yaml = serialize_yaml_with(envelope, |err| OrbitError::Store(err.to_string()))?;
    let mut staged =
        StagedTextFile::new(path, &yaml).map_err(|err| OrbitError::from_write_io(path, err))?;
    staged
        .commit()
        .map_err(|err| OrbitError::from_write_io(path, err))
}

fn snapshot_pending(bundle_dir: &Path) -> Result<PendingWrite, OrbitError> {
    let mut documents = BTreeMap::new();
    for name in DOCUMENT_FILES {
        documents.insert(
            name.to_string(),
            read_required_text(&bundle_dir.join(name))?,
        );
    }
    Ok(PendingWrite {
        schema_version: PENDING_WRITE_SCHEMA_VERSION,
        events_len: super::jsonl::jsonl_valid_prefix_len(&bundle_dir.join(TASK_EVENTS_FILE_NAME))?,
        comments_len: super::jsonl::jsonl_valid_prefix_len(
            &bundle_dir.join(TASK_COMMENTS_FILE_NAME),
        )?,
        envelope_sha256: envelope_sha256(bundle_dir)?,
        documents,
        target: None,
        generation: 0,
        execution_id: None,
        step: None,
        phase: PendingPhase::Prepared,
        commit_file: CommitFile::Envelope,
        manifest_sha256: None,
        published_sha256: None,
    })
}

fn write_pending(bundle_dir: &Path, pending: &PendingWrite) -> Result<(), OrbitError> {
    write_yaml_durable_with(&pending_path(bundle_dir), pending, |err| {
        OrbitError::Store(err.to_string())
    })
}

/// Whether an incomplete multi-file write is recorded for this bundle. Its
/// documents are then not the ones a reader should see; only the full read
/// applies the recorded view. An unanswerable probe counts as pending.
pub(crate) fn has_pending_write(bundle_dir: &Path) -> bool {
    pending_path(bundle_dir).try_exists().unwrap_or(true)
}

fn read_pending(bundle_dir: &Path) -> Result<Option<PendingWrite>, OrbitError> {
    let path = pending_path(bundle_dir);
    match super::read_bundle_file_string(&path) {
        Ok(raw) => {
            let pending: PendingWrite = serde_yaml::from_str(&raw).map_err(|err| {
                OrbitError::Store(format!(
                    "invalid pending-write record at {}: {err}",
                    path.display()
                ))
            })?;
            if pending.schema_version != PENDING_WRITE_SCHEMA_VERSION && !pending.is_legacy() {
                return Err(OrbitError::Store(format!(
                    "unsupported pending-write schema {} at {}",
                    pending.schema_version,
                    path.display()
                )));
            }
            validate_document_inventory(&path, &pending)?;
            validate_write_identity(&path, &pending)?;
            Ok(Some(pending))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(OrbitError::from_write_io(&path, err)),
    }
}

/// Refuse a journal whose documents are not exactly the four canonical slots.
///
/// Abort writes each stored key as a path under the bundle, so an unknown key
/// would name an arbitrary file and a missing one would leave a slot
/// unrestored. The journal stays on disk as evidence.
fn validate_document_inventory(path: &Path, pending: &PendingWrite) -> Result<(), OrbitError> {
    if let Some(unknown) = pending
        .documents
        .keys()
        .find(|name| !DOCUMENT_FILES.contains(&name.as_str()))
    {
        return Err(OrbitError::Store(format!(
            "invalid pending-write record at {}: unknown document '{unknown}'; the record is \
             preserved and the bundle is unchanged",
            path.display()
        )));
    }
    if let Some(missing) = DOCUMENT_FILES
        .iter()
        .find(|name| !pending.documents.contains_key(**name))
    {
        return Err(OrbitError::Store(format!(
            "invalid pending-write record at {}: missing document '{missing}'; the record is \
             preserved and the bundle is unchanged",
            path.display()
        )));
    }
    Ok(())
}

/// Refuse a journal whose identity is incomplete: a current record names
/// its task and a positive generation, and holds a step exactly when it
/// names its call. A legacy record holds no identity at all.
fn validate_write_identity(path: &Path, pending: &PendingWrite) -> Result<(), OrbitError> {
    let complete = if pending.is_legacy() {
        pending.target.is_none()
            && pending.generation == 0
            && pending.execution_id.is_none()
            && pending.step.is_none()
            && pending.phase == PendingPhase::Prepared
            && pending.commit_file == CommitFile::Envelope
            && pending.manifest_sha256.is_none()
            && pending.published_sha256.is_none()
    } else {
        pending.target.is_some()
            && pending.generation > 0
            && pending.execution_id.is_some() == pending.step.is_some()
            && (pending.commit_file == CommitFile::ArtifactManifest
                || pending.manifest_sha256.is_none())
    };
    if complete {
        return Ok(());
    }
    Err(OrbitError::Store(format!(
        "invalid pending-write record at {}: its write identity is incomplete; the record is \
         preserved and the bundle is unchanged",
        path.display()
    )))
}

/// Refuse a journal whose log lengths the current logs cannot honor.
///
/// A recorded length past the end of its file would extend the log on abort,
/// and one inside a record would leave a cut row. Both mean the journal does
/// not describe these files, so nothing is restored or truncated.
fn validate_log_bounds(bundle_dir: &Path, pending: &PendingWrite) -> Result<(), OrbitError> {
    validate_log_bound(
        &bundle_dir.join(TASK_EVENTS_FILE_NAME),
        pending.events_len,
        "pending-write record",
    )?;
    validate_log_bound(
        &bundle_dir.join(TASK_COMMENTS_FILE_NAME),
        pending.comments_len,
        "pending-write record",
    )
}

pub(crate) fn validate_log_bound(path: &Path, len: u64, record: &str) -> Result<(), OrbitError> {
    let actual = existing_file_len(path)?;
    let invalid = |reason: String| {
        OrbitError::Store(format!(
            "invalid {record} for {}: {reason}; the record is preserved and the \
             bundle is unchanged",
            path.display()
        ))
    };
    if len > actual {
        return Err(invalid(format!(
            "recorded length {len} is past the {actual} bytes on disk"
        )));
    }
    // A torn tail is allowed after the recorded prefix, but the prefix itself
    // must end at a row boundary, including when it reaches EOF.
    if len > 0 {
        use std::io::{Read, Seek, SeekFrom};
        let mut options = OpenOptions::new();
        options.read(true);
        let mut file = super::open_bundle_file_no_follow(path, &mut options)
            .map_err(|err| OrbitError::from_write_io(path, err))?;
        file.seek(SeekFrom::Start(len - 1))
            .map_err(|err| OrbitError::from_write_io(path, err))?;
        let mut last = [0u8; 1];
        file.read_exact(&mut last)
            .map_err(|err| OrbitError::from_write_io(path, err))?;
        if last[0] != b'\n' {
            return Err(invalid(format!("recorded length {len} does not end a row")));
        }
    }
    Ok(())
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

fn remove_pending_file(bundle_dir: &Path) -> Result<(), OrbitError> {
    let raw_path = pending_path(bundle_dir);
    let path = match super::validated_bundle_file_path(&raw_path) {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(OrbitError::from_write_io(&raw_path, err)),
    };
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(OrbitError::from_write_io(&path, err)),
    }
}

fn pending_path(bundle_dir: &Path) -> PathBuf {
    bundle_dir.join(PENDING_WRITE_FILE_NAME)
}

fn envelope_sha256(bundle_dir: &Path) -> Result<String, OrbitError> {
    let path = bundle_dir.join(TASK_ENVELOPE_FILE_NAME);
    let bytes = super::read_bundle_file_bytes(&path)
        .map_err(|err| OrbitError::from_write_io(&path, err))?;
    Ok(sha256_hex(&bytes))
}

fn existing_file_len(path: &Path) -> Result<u64, OrbitError> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(metadata.len()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(err) => Err(OrbitError::from_write_io(path, err)),
    }
}

/// Cut a JSONL sidecar back to a recorded length.
///
/// Both recovery paths use it: the pending-write rollback restores a bundle's
/// pre-call state, and the commit-boundary replay drops any partial tail
/// before re-appending its intent rows.
pub(crate) fn truncate_jsonl_file(path: &Path, len: u64) -> Result<(), OrbitError> {
    let mut options = OpenOptions::new();
    options.write(true);
    match super::open_bundle_file_no_follow(path, &mut options) {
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

fn read_jsonl_prefix<T: serde::de::DeserializeOwned>(
    path: &Path,
    len: u64,
) -> Result<Vec<T>, OrbitError> {
    let raw = read_required_bytes(path)?;
    let end = (len as usize).min(raw.len());
    scan_jsonl_records(path, &raw[..end])
}

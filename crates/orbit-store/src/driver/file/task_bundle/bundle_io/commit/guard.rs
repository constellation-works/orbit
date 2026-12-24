//! Active pending-write guard, host-store write ledger trait, and envelope
//! publication.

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
use orbit_common::fs::io::StagedTextFile;
use orbit_common::security::release::sha256_hex;
use orbit_types::task::{ArtifactManifestV2, TaskEnvelopeV2};
use std::panic::Location;
use std::path::{Path, PathBuf};

use super::record::{
    CommitFile, PendingPhase, PendingWrite, Verdict, remove_pending_file, snapshot_pending,
    write_pending,
};
use super::recovery::{recover_pending_write, settle_not_committed, store_receipt};
use crate::contract::{BundleWriteReceipt, PreparedBundleWrite};
use crate::driver::file::yaml::serialize_yaml_with;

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

pub(crate) fn publish_envelope(path: &Path, envelope: &TaskEnvelopeV2) -> Result<(), OrbitError> {
    let yaml = serialize_yaml_with(envelope, |err| OrbitError::Store(err.to_string()))?;
    let mut staged =
        StagedTextFile::new(path, &yaml).map_err(|err| OrbitError::from_write_io(path, err))?;
    staged
        .commit()
        .map_err(|err| OrbitError::from_write_io(path, err))
}

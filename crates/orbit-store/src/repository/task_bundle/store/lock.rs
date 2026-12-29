//! Bundle read, write and replay locks, pending-write guards, and commit-lease
//! checks.

use orbit_common::OrbitError;
use orbit_common::fs::io::{
    FileLockOptions, FileLockProbe, hold_exclusive_file_lock_options, probe_file_lock,
    with_shared_file_lock, with_shared_file_lock_options,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::read::read_bundle_tolerating_in_flight;
use super::{BundleWriteHold, COMMIT_LEASE_DIR, TaskBundleStoreV2, TaskBundleV2};
use crate::driver::file::task_bundle::{
    PendingWriteGuard, bundle_lock_target, read_envelope_at, recover_pending_write,
};
use crate::repository::task_bundle::{StatusWrite, guard_reopened};

impl TaskBundleStoreV2 {
    /// Read one registered bundle on the lightweight listing path while holding
    /// its shared bundle lock across `op`, skipping it when a concurrent
    /// writer has it in flight or the bundle no longer exists.
    pub(crate) fn with_settled_bundle_read_lock<T, F>(
        &self,
        task_id: &str,
        op: F,
    ) -> Result<Option<T>, OrbitError>
    where
        F: FnOnce(TaskBundleV2) -> Result<T, OrbitError>,
    {
        let bundle_dir = self.bundle_path(task_id)?;
        if !bundle_dir.try_exists()? {
            return Ok(None);
        }
        with_shared_file_lock(&bundle_lock_target(&bundle_dir), "task artifact v2", || {
            let Some(bundle) = read_bundle_tolerating_in_flight(&bundle_dir)? else {
                return Ok(None);
            };
            op(bundle).map(Some)
        })
    }

    /// Run `op` while holding this task's exclusive bundle lock.
    ///
    /// A lifecycle write spans more than one file — a transition appends to
    /// `events.jsonl` and republishes `task.yaml` — so it is only a consistent
    /// unit to a reader that observes the same lock. This store owns the lock
    /// target for both sides ([`bundle_lock_target`]) precisely so a reader and
    /// a writer cannot drift onto different files (ORB-11349).
    ///
    /// A leftover `.pending-write.yaml` is settled before `op` runs. Reads
    /// hide an aborted write's rows while the files still hold them, so a
    /// writer that skipped recovery would number new rows from the hidden
    /// view, append after the aborted ones, and republish the envelope —
    /// which recovery then takes as proof the aborted write committed.
    pub(crate) fn with_bundle_write_lock<T, F>(&self, task_id: &str, op: F) -> Result<T, OrbitError>
    where
        F: FnOnce() -> Result<T, OrbitError>,
    {
        let _hold = self.hold_bundle_write_lock(task_id)?;
        op()
    }

    /// The write lock a commit replay takes: the one bundle writer admitted
    /// past an interrupted commit, since it is that commit's settlement.
    pub(crate) fn with_bundle_replay_lock<T, F>(
        &self,
        task_id: &str,
        op: F,
    ) -> Result<T, OrbitError>
    where
        F: FnOnce() -> Result<T, OrbitError>,
    {
        let _hold = self.hold_bundle_lock_for_write(task_id)?;
        op()
    }

    /// Run `op` while holding this task's shared bundle lock.
    ///
    /// Holders exclude writers of this bundle but not each other. No
    /// pending-write recovery runs: that is a mutation, and the full-bundle
    /// read already hides an aborted write's rows.
    pub(crate) fn with_bundle_read_lock<T, F>(&self, task_id: &str, op: F) -> Result<T, OrbitError>
    where
        F: FnOnce() -> Result<T, OrbitError>,
    {
        let bundle_dir = self.bundle_path(task_id)?;
        with_shared_file_lock(&bundle_lock_target(&bundle_dir), "task artifact v2", || {
            read_envelope_at(&bundle_dir)?;
            refuse_interrupted_commit(&bundle_dir)?;
            op()
        })
    }

    /// Begin a recorded multi-file write to `task_id`'s bundle, or refuse the
    /// status change it makes. Call under its write lock.
    #[track_caller]
    pub(crate) fn begin_pending_write(
        &self,
        task_id: &str,
        status: StatusWrite<'_>,
    ) -> Result<PendingWriteGuard<'_>, OrbitError> {
        if let StatusWrite::To {
            stored,
            to,
            answers_reopening,
        } = status
        {
            let changes = to != stored.envelope.status;
            guard_reopened(task_id, &stored.events, changes, answers_reopening)?;
        }
        PendingWriteGuard::begin(
            &self.bundle_path(task_id)?,
            task_id,
            self.required_ledger(task_id)?,
        )
    }

    /// [`Self::begin_pending_write`] for an artifact write, which commits at
    /// the artifact manifest.
    #[track_caller]
    pub(crate) fn begin_manifest_write(
        &self,
        task_id: &str,
    ) -> Result<PendingWriteGuard<'_>, OrbitError> {
        PendingWriteGuard::begin_manifest(
            &self.bundle_path(task_id)?,
            task_id,
            self.required_ledger(task_id)?,
        )
    }

    /// [`Self::with_bundle_write_lock`]'s lock, held until the returned guard
    /// drops, for a coordinated commit that keeps the bundle after it
    /// releases its partition. A bundle whose earlier commit was interrupted
    /// is refused until its partition replays that commit.
    pub(crate) fn hold_bundle_write_lock(
        &self,
        task_id: &str,
    ) -> Result<BundleWriteHold, OrbitError> {
        let hold = self.hold_bundle_lock_for_write(task_id)?;
        if !hold._lock.is_reentry() {
            refuse_interrupted_commit(&self.bundle_path(task_id)?)?;
        }
        Ok(hold)
    }

    /// Wait up to `timeout` for this task's bundle writer to release its lock,
    /// without holding the lock past the wait. Readers don't exclude each
    /// other here and there is nothing to wait for when no writer holds it.
    pub(crate) fn await_bundle_writer(
        &self,
        task_id: &str,
        timeout: Duration,
    ) -> Result<(), OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        with_shared_file_lock_options(
            &bundle_lock_target(&bundle_dir),
            "task artifact v2",
            FileLockOptions {
                timeout,
                ..FileLockOptions::default()
            },
            || Ok(()),
        )
    }

    fn hold_bundle_lock_for_write(&self, task_id: &str) -> Result<BundleWriteHold, OrbitError> {
        let bundle_dir = self.bundle_path(task_id)?;
        let lock = hold_exclusive_file_lock_options(
            &bundle_lock_target(&bundle_dir),
            "task artifact v2",
            FileLockOptions::default(),
        )?;
        // A queued writer may resume after deletion. Check under the stable
        // lock before any helper can create parent directories.
        read_envelope_at(&bundle_dir)?;
        recover_pending_write(&bundle_dir, self.ledger())?;
        Ok(BundleWriteHold { _lock: lock })
    }
}

/// The commit lease for the task whose bundle is `bundle_dir`.
pub(crate) fn commit_lease_path(bundle_dir: &Path) -> Option<PathBuf> {
    Some(
        bundle_dir
            .parent()?
            .join(COMMIT_LEASE_DIR)
            .join(bundle_dir.file_name()?),
    )
}

/// Refuse a bundle whose coordinated commit died between its decision and
/// its apply. Its committer held the bundle lock for as long as it held the
/// lease, so a lease nobody holds, seen under that bundle lock, outlived it:
/// reading would show a half-applied transition, and writing would add rows
/// the commit's replay then truncates. The partition replays the commit the
/// next time any section enters it, so the caller can retry.
pub(super) fn refuse_interrupted_commit(bundle_dir: &Path) -> Result<(), OrbitError> {
    if has_interrupted_commit(bundle_dir)? {
        return Err(OrbitError::Store(format!(
            "task bundle '{}' has an interrupted commit awaiting replay; retry once its \
             partition has recovered",
            bundle_dir.display()
        )));
    }
    Ok(())
}

/// Whether this bundle's commit lease outlived its committer; see
/// [`refuse_interrupted_commit`].
pub(super) fn has_interrupted_commit(bundle_dir: &Path) -> Result<bool, OrbitError> {
    let Some(lease) = commit_lease_path(bundle_dir) else {
        return Ok(false);
    };
    Ok(
        probe_file_lock(&lease).map_err(|err| OrbitError::from_write_io(&lease, err))?
            == FileLockProbe::Free,
    )
}

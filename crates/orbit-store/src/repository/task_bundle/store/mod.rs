//! Task bundle orchestration joins file durability and registry bindings.
//! Full-bundle reads and mutations share a persistent external lock; deletion
//! publishes a recoverable rename before cleanup.

mod lock;
mod read;
mod write;

use orbit_common::OrbitError;
use orbit_common::fs::io::HeldFileLock;
use orbit_types::task::TASK_ENVELOPE_FILE_NAME;
use std::path::PathBuf;

use crate::Store;
use crate::driver::file::task_bundle::BundleWriteLedger;
use crate::repository::task_index::{TaskBundleBinding, TaskRegistryStore};

pub(crate) use crate::driver::file::task_bundle::{TaskBundleV2, TaskDocumentV2, TaskSearchDocs};
pub(crate) use lock::commit_lease_path;

/// Steps a boundary section's hold report names for bundle reads
/// ([`orbit_common::fs::io::hold_step`]): opening, reading and decoding the
/// bundle's files. A wait for the bundle's lock is a step of its own.
const BUNDLE_READ_STEP: &str = "bundle read";

const ARTIFACT_BLOB_READ_STEP: &str = "artifact blob read";

const ENVELOPE_READ_STEP: &str = "envelope read";

const SEARCH_DOCS_READ_STEP: &str = "search docs read";

const SIDECAR_READ_STEP: &str = "sidecar read";

/// Directory beside a partition's bundles holding one lease per task whose
/// coordinated commit has prepared and not yet settled. Its committer holds
/// the lease's lock, inside the task's bundle lock, for the whole commit.
pub(crate) const COMMIT_LEASE_DIR: &str = ".task-commit-applying";

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Listing-path bundle reads on this thread, so tests can bound what a
    /// read costs while the generated index is degraded.
    pub(crate) static LISTING_BUNDLE_READS: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
    /// Every lightweight bundle read on this thread, listing or by id, so
    /// tests can bound how many bundles an admission section opens.
    pub(crate) static LIGHTWEIGHT_BUNDLE_READS: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
    /// Canonical (artifact-hashing) bundle reads on this thread.
    pub(crate) static CANONICAL_BUNDLE_READS: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
}

/// This task's exclusive bundle lock, held until the guard drops. See
/// [`TaskBundleStoreV2::hold_bundle_write_lock`].
pub(crate) struct BundleWriteHold {
    _lock: HeldFileLock,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TaskBundleCreateResult {
    pub(crate) binding: TaskBundleBinding,
}

pub(crate) struct TaskBundleStoreV2 {
    pub(crate) registry: TaskRegistryStore,
    pub(crate) workspace_id: String,
    /// The host store that gives this partition's bundle writes their
    /// generations and steps and keeps their receipts. Without it the store
    /// can read, and settle a leftover write that holds no call's step, but
    /// cannot begin a write.
    ledger: Option<Store>,
}

impl TaskBundleStoreV2 {
    pub(crate) fn new(registry: TaskRegistryStore, workspace_id: String) -> Self {
        Self {
            registry,
            workspace_id,
            ledger: None,
        }
    }

    /// This store, with `ledger` keeping its writes' generations, steps and
    /// receipts.
    pub(crate) fn with_ledger(mut self, ledger: Store) -> Self {
        self.ledger = Some(ledger);
        self
    }

    pub(crate) fn bundle_path(&self, task_id: &str) -> Result<PathBuf, OrbitError> {
        self.registry
            .canonical_task_bundle_path(&self.workspace_id, task_id)
    }

    /// The single file [`Self::read_envelope_if_settled`] parses, for callers
    /// that decide whether that parse is still needed.
    pub(crate) fn envelope_path(&self, task_id: &str) -> Result<PathBuf, OrbitError> {
        Ok(self.bundle_path(task_id)?.join(TASK_ENVELOPE_FILE_NAME))
    }

    fn required_ledger(&self, task_id: &str) -> Result<&dyn BundleWriteLedger, OrbitError> {
        self.ledger().ok_or_else(|| {
            OrbitError::Store(format!(
                "a write to task {task_id} needs the host store to record it; this task store \
                 was opened without one"
            ))
        })
    }

    fn ledger(&self) -> Option<&dyn BundleWriteLedger> {
        self.ledger
            .as_ref()
            .map(|store| store as &dyn BundleWriteLedger)
    }
}

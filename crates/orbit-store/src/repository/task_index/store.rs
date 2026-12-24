use orbit_common::OrbitError;
use std::path::Path;
use std::sync::Arc;

use super::change_stamps::TaskChangeStamps;
use super::index::TaskIndexSnapshots;
use crate::driver::sqlite::host::read_pool::{ReadGuard, ReadPool};
use crate::driver::sqlite::task_index::TaskIndexDb;

/// The task registry: the repository over `tasks/index.sqlite`.
///
/// The driver's `TaskIndexDb` opens the file and owns its connections; this
/// type holds the SQL and row mapping, split by concern across this module's
/// siblings, and reaches the file only through `TaskIndexDb::read` and
/// `TaskIndexDb::write` (derived caches use `TaskIndexDb::cache_write`).
#[derive(Clone)]
pub struct TaskRegistryStore {
    pub(super) index_snapshots: Arc<TaskIndexSnapshots>,
    pub(super) change_stamps: Arc<TaskChangeStamps>,
    // Drop the retained read-only cache connections before the writer and its
    // writable read pool. The final writable connection checkpoints committed
    // WAL frames so a closed registry's main file remains a complete snapshot.
    pub(super) db: TaskIndexDb,
}

impl TaskRegistryStore {
    pub fn open(path: &Path) -> Result<Self, OrbitError> {
        TaskIndexDb::open(path).map(Self::over)
    }

    /// Open an existing registry without creating files, applying schema, or
    /// taking a writer connection. Used by a differing-generation read-only join.
    pub fn open_read_only(path: &Path) -> Result<Self, OrbitError> {
        TaskIndexDb::open_read_only(path).map(Self::over)
    }

    fn over(db: TaskIndexDb) -> Self {
        Self {
            index_snapshots: Arc::default(),
            change_stamps: Arc::default(),
            db,
        }
    }

    /// Refuse the registry at `path` as lost, naming its recovery, when it is
    /// absent over retained task partitions. Opens and creates nothing, so a
    /// write-free open can ask before it names any step that would recreate
    /// the registry.
    pub fn refuse_lost(path: &Path) -> Result<(), OrbitError> {
        TaskIndexDb::refuse_lost(path)
    }

    /// Whether this read-only open found an older registry, which the next
    /// writable open migrates.
    pub fn owes_migration(&self) -> bool {
        self.db.owes_migration()
    }

    /// Whether this registry was opened for observation only.
    pub(crate) fn is_read_only(&self) -> Result<bool, OrbitError> {
        self.db.is_read_only()
    }

    /// Check out a read connection from the task index's read path.
    pub(super) fn read(&self) -> Result<ReadGuard<'_>, OrbitError> {
        self.db.read()
    }

    /// The pool behind [`Self::read`], if this registry has one.
    pub(crate) fn reader_pool(&self) -> Option<&Arc<ReadPool>> {
        self.db.reader_pool()
    }

    /// Root directory that holds per-workspace canonical bundle trees
    /// (`<global>/tasks/workspaces`). Used by task-migration tooling to locate
    /// and enumerate on-disk bundles for a workspace.
    pub(crate) fn workspaces_dir(&self) -> &Path {
        self.db.workspaces_dir()
    }
}

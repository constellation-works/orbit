use orbit_search::LexicalIndex;
use orbit_store::WorkspaceTaskBackends;
use orbit_store::{ExecutorDefDir, FileStore, PolicyDefDirs, Store};
use orbit_store::{
    TaskArtifactRepository, TaskDocumentRepository, TaskHistoryRepository,
    TaskReservationRepository,
};
use orbit_store::{TaskCoordination, TaskV2Store};
use std::sync::Arc;

use super::job_runs::JobRuns;

pub(super) struct DefStores {
    pub(super) executor: FileStore<ExecutorDefDir>,
    pub(super) policy: FileStore<PolicyDefDirs>,
}

#[derive(Clone)]
pub struct OrbitStores {
    pub(crate) task: Arc<TaskV2Store>,
    task_coordination: TaskCoordination,
    pub(crate) task_document: TaskDocumentRepository,
    pub(crate) task_history: TaskHistoryRepository,
    pub(crate) task_artifact: TaskArtifactRepository,
    lexical_index: SearchIndex,
    global_root: std::path::PathBuf,
    pub(crate) task_reservation: TaskReservationRepository,
    pub job_run: Arc<JobRuns>,
    pub(crate) executor_def: FileStore<ExecutorDefDir>,
    pub(crate) policy_def: FileStore<PolicyDefDirs>,
    /// Host SQLite handle. Accessors clone it; they must not call `Store::open` again.
    pub(crate) host: Store,
}

impl OrbitStores {
    pub(super) fn new(
        tasks: WorkspaceTaskBackends,
        lexical_index: SearchIndex,
        global_root: std::path::PathBuf,
        task_reservation: TaskReservationRepository,
        job_run: Arc<JobRuns>,
        defs: DefStores,
        host: Store,
    ) -> Self {
        Self {
            task: tasks.task,
            task_coordination: tasks.coordination,
            task_document: tasks.document,
            task_history: tasks.history,
            task_artifact: tasks.artifact,
            lexical_index,
            global_root,
            task_reservation,
            job_run,
            executor_def: defs.executor,
            policy_def: defs.policy,
            host,
        }
    }

    pub fn tasks(&self) -> &TaskV2Store {
        self.task.as_ref()
    }

    /// This workspace's task coordination through the shared commit boundary.
    pub fn task_coordination(&self) -> &TaskCoordination {
        &self.task_coordination
    }

    pub fn task_documents(&self) -> &TaskDocumentRepository {
        &self.task_document
    }

    pub fn task_history(&self) -> &TaskHistoryRepository {
        &self.task_history
    }

    pub fn task_artifacts(&self) -> &TaskArtifactRepository {
        &self.task_artifact
    }

    /// The optional lexical index. Callers reach its store through
    /// [`LexicalIndex::store`], which names the absence when there is none.
    pub fn lexical_index(&self) -> Result<&LexicalIndex, orbit_common::OrbitError> {
        self.lexical_index.open()
    }

    /// Open an independent search handle for a deadline-bound repair pass.
    pub fn open_repair_index(&self) -> Result<Option<LexicalIndex>, orbit_common::OrbitError> {
        if self.lexical_index.read_only {
            Ok(None)
        } else {
            LexicalIndex::open(&self.lexical_index.path).map(Some)
        }
    }

    /// Filesystem path of this workspace's lexical search database.
    pub fn search_index_path(&self) -> &std::path::Path {
        &self.lexical_index.path
    }

    /// Host-wide Orbit root directory (contains machine clock settings).
    pub fn global_root(&self) -> &std::path::Path {
        &self.global_root
    }

    pub fn task_reservations(&self) -> &TaskReservationRepository {
        &self.task_reservation
    }

    /// This workspace's job runs, local pull admissions and drain intent.
    pub fn jobs(&self) -> &JobRuns {
        self.job_run.as_ref()
    }

    /// The host SQLite store: tool, plugin and script grant records, among
    /// others, reached as `read()?.<record>()` and `write(|tx| tx.<record>())`.
    pub fn host_store(&self) -> &Store {
        &self.host
    }

    /// The global executor definitions.
    pub fn executors(&self) -> &FileStore<ExecutorDefDir> {
        &self.executor_def
    }

    /// The workspace policy definitions layered over the global ones.
    pub(crate) fn policies(&self) -> &FileStore<PolicyDefDirs> {
        &self.policy_def
    }
}

/// Share one successful open across readers and task writers. An open error
/// stays typed and a subsequent request may retry it.
#[derive(Clone)]
pub(super) struct SearchIndex {
    path: std::path::PathBuf,
    read_only: bool,
    index: Arc<once_cell::sync::OnceCell<LexicalIndex>>,
}

impl SearchIndex {
    pub(super) fn new(path: std::path::PathBuf, read_only: bool) -> Self {
        Self {
            path,
            read_only,
            index: Arc::default(),
        }
    }

    fn open(&self) -> Result<&LexicalIndex, orbit_common::OrbitError> {
        self.index.get_or_try_init(|| {
            if self.read_only {
                LexicalIndex::open_read_only(&self.path)
            } else {
                LexicalIndex::open(&self.path)
            }
        })
    }
}

use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{Task, TaskComment, TaskHistoryEntry};
use std::cell::{OnceCell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use super::matching::searchable_task_text;
use crate::app::task::{self, task_has_all_normalized_tags};
use crate::runtime::Run;
use crate::runtime::stored::task_access::ListedRow;

/// Why a covering task owns a candidate, serialized snake_case at the report
/// boundary (`exact_key`, `material_coverage`, `rejected_owner`,
/// `confirmed_duplicate`, `open_compiler_diagnostics`, `covered_by_repair`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DuplicateMatchKind {
    ExactKey,
    MaterialCoverage,
    RejectedOwner,
    ConfirmedDuplicate,
    OpenCompilerDiagnostics,
    CoveredByRepair,
}

pub(crate) trait DuplicateTaskLookup {
    fn list_tasks_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError>;

    /// Shared so a snapshot hands the same allocation to every candidate
    /// instead of cloning the workspace's task list per assessment.
    fn list_tasks(&self) -> Result<Rc<[Task]>, OrbitError>;

    /// Every task's envelope without body documents, for scans that first
    /// select by status, tags, relations or timestamps and hydrate only
    /// the selected tasks with [`Self::get_task`]. Defaults to the full
    /// listing, which answers the same fields with bodies attached.
    fn list_task_metadata(&self) -> Result<Rc<[Task]>, OrbitError> {
        self.list_tasks()
    }

    /// Metadata for tasks carrying all of `tags` without hydrating bodies or
    /// reading event logs. Defaults to filtering [`Self::list_task_metadata`].
    fn list_task_metadata_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        let normalized = orbit_types::task::normalize_task_tags(tags.to_vec());
        Ok(self
            .list_task_metadata()?
            .iter()
            .filter(|task| task_has_all_normalized_tags(task, &normalized))
            .cloned()
            .collect())
    }

    /// The canonical task, every artifact payload verified. Use it for any
    /// decision that reads a payload.
    fn get_task(&self, task_id: &str) -> Result<Task, OrbitError>;

    /// The task as its listed row reads it: envelope, bodies, history,
    /// comments and manifest validated, artifact payloads not hashed. For a
    /// scan that judges identity and history before it may need a payload,
    /// so an unrelated task's unreadable payload cannot fail the batch.
    fn get_listed_task(&self, task_id: &str) -> Result<Task, OrbitError>;

    fn get_task_comments(&self, task_id: &str) -> Result<Rc<[TaskComment]>, OrbitError>;

    /// A task's history, read for the typed creation decision a
    /// rejected-owner colocated binding matches on.
    fn get_task_history(&self, task_id: &str) -> Result<Rc<[TaskHistoryEntry]>, OrbitError>;

    /// The canonical text a material-coverage match searches for `task`:
    /// its own fields plus its comments, canonicalized once. A snapshot
    /// lookup memoizes it per task, so assessing many candidates against
    /// the same workspace neither re-reads comments nor re-canonicalizes
    /// bodies that cannot have changed during the action.
    fn searchable_text(&self, task: &Task) -> Result<Rc<str>, OrbitError> {
        let comments = self.get_task_comments(&task.id)?;
        Ok(Rc::from(searchable_task_text(task, &comments)))
    }
}

impl DuplicateTaskLookup for Run {
    fn list_tasks_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        task::list_tasks_by_tags(self.stored(), tags)
    }

    fn list_tasks(&self) -> Result<Rc<[Task]>, OrbitError> {
        task::list_tasks(self.stored()).map(Rc::from)
    }

    fn list_task_metadata(&self) -> Result<Rc<[Task]>, OrbitError> {
        task::list_task_metadata(self.stored()).map(Rc::from)
    }

    fn list_task_metadata_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        task::list_task_metadata_by_tags(self.stored(), tags)
    }

    fn get_task(&self, task_id: &str) -> Result<Task, OrbitError> {
        task::get_task(self.stored(), task_id)
    }

    fn get_listed_task(&self, task_id: &str) -> Result<Task, OrbitError> {
        match task::listed_task_row(self.stored(), task_id)? {
            ListedRow::Row(row) => Ok(row.task),
            ListedRow::Absent => Err(OrbitError::not_found(
                NotFoundKind::Task,
                task_id.to_string(),
            )),
            // Older claimed owners that do not serve `listed_task` fall back
            // to the canonical task projection.
            ListedRow::Unserved(_) => task::get_task(self.stored(), task_id),
        }
    }

    fn get_task_comments(&self, task_id: &str) -> Result<Rc<[TaskComment]>, OrbitError> {
        task::get_task_comments(self.stored(), task_id).map(Rc::from)
    }

    fn get_task_history(&self, task_id: &str) -> Result<Rc<[TaskHistoryEntry]>, OrbitError> {
        task::get_task_history(self.stored(), task_id).map(Rc::from)
    }
}

/// One action's read-through snapshot over another lookup.
///
/// `find_covering_task` lists every task and reads every open task's comments
/// once per candidate. An action that assesses many candidates — one per
/// cluster and one per legacy key in the CI sweep — would otherwise
/// re-hydrate the whole workspace for each of them. The snapshot fills
/// lazily, so the open exact-key fast path still never lists broadly, and it is
/// dropped with the action, so nothing it caches can outlive the reads it
/// was taken from. Tag queries, direct task reads and each task's
/// canonical searchable text are likewise served from the snapshot after
/// their first read, so repeated candidates re-check the same evidence
/// instead of re-hydrating it.
pub(crate) struct SnapshotDuplicateLookup<'a, L: ?Sized> {
    inner: &'a L,
    tasks: OnceCell<Rc<[Task]>>,
    metadata: OnceCell<Rc<[Task]>>,
    comments: RefCell<BTreeMap<String, Rc<[TaskComment]>>>,
    history: RefCell<BTreeMap<String, Rc<[TaskHistoryEntry]>>>,
    searchable: RefCell<BTreeMap<String, Rc<str>>>,
    by_id: RefCell<BTreeMap<String, Task>>,
    by_tags: RefCell<BTreeMap<Vec<String>, Rc<[Task]>>>,
    metadata_by_tags: RefCell<BTreeMap<Vec<String>, Rc<[Task]>>>,
    listed: RefCell<BTreeMap<String, Task>>,
    listed_by_id: OnceCell<BTreeMap<String, Task>>,
}

impl<'a, L: DuplicateTaskLookup + ?Sized> SnapshotDuplicateLookup<'a, L> {
    pub(crate) fn new(inner: &'a L) -> Self {
        Self {
            inner,
            tasks: OnceCell::new(),
            metadata: OnceCell::new(),
            comments: RefCell::new(BTreeMap::new()),
            history: RefCell::new(BTreeMap::new()),
            searchable: RefCell::new(BTreeMap::new()),
            by_id: RefCell::new(BTreeMap::new()),
            by_tags: RefCell::new(BTreeMap::new()),
            metadata_by_tags: RefCell::new(BTreeMap::new()),
            listed: RefCell::new(BTreeMap::new()),
            listed_by_id: OnceCell::new(),
        }
    }

    /// A task from the hydrated listing, which already read every bundle.
    fn hydrated_task(&self, task_id: &str) -> Option<Task> {
        let tasks = self.tasks.get()?;
        let listed = self.listed_by_id.get_or_init(|| {
            tasks
                .iter()
                .map(|task| (task.id.clone(), task.clone()))
                .collect()
        });
        listed.get(task_id).cloned()
    }
}

impl<L: DuplicateTaskLookup + ?Sized> DuplicateTaskLookup for SnapshotDuplicateLookup<'_, L> {
    fn list_tasks_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        if let Some(tasks) = self.by_tags.borrow().get(tags) {
            return Ok(tasks.iter().cloned().collect());
        }
        // Once the full listing is hydrated it answers tag selections
        // directly, with the store's all-tags-required semantics.
        if let Some(tasks) = self.tasks.get() {
            return Ok(tasks
                .iter()
                .filter(|task| {
                    tags.iter()
                        .all(|required| task.tags.iter().any(|tag| tag == required))
                })
                .cloned()
                .collect());
        }
        let tasks: Rc<[Task]> = Rc::from(self.inner.list_tasks_by_tags(tags)?);
        self.by_tags
            .borrow_mut()
            .insert(tags.to_vec(), Rc::clone(&tasks));
        Ok(tasks.iter().cloned().collect())
    }

    fn list_tasks(&self) -> Result<Rc<[Task]>, OrbitError> {
        if let Some(tasks) = self.tasks.get() {
            return Ok(Rc::clone(tasks));
        }
        // A failed hydration is not cached: the caller fails the whole action
        // on the first error, so there is no retry to serve stale emptiness to.
        let tasks = self.inner.list_tasks()?;
        Ok(Rc::clone(self.tasks.get_or_init(|| tasks)))
    }

    fn list_task_metadata(&self) -> Result<Rc<[Task]>, OrbitError> {
        // The hydrated listing carries every envelope field in full, so
        // it answers a selection without a second store pass.
        if let Some(tasks) = self.tasks.get() {
            return Ok(Rc::clone(tasks));
        }
        if let Some(tasks) = self.metadata.get() {
            return Ok(Rc::clone(tasks));
        }
        let tasks = self.inner.list_task_metadata()?;
        Ok(Rc::clone(self.metadata.get_or_init(|| tasks)))
    }

    fn list_task_metadata_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        let normalized = orbit_types::task::normalize_task_tags(tags.to_vec());
        if let Some(tasks) = self.metadata_by_tags.borrow().get(&normalized) {
            return Ok(tasks.iter().cloned().collect());
        }
        if let Some(tasks) = self.tasks.get().or_else(|| self.metadata.get()) {
            return Ok(tasks
                .iter()
                .filter(|task| task_has_all_normalized_tags(task, &normalized))
                .cloned()
                .collect());
        }
        let tasks: Rc<[Task]> = Rc::from(self.inner.list_task_metadata_by_tags(&normalized)?);
        self.metadata_by_tags
            .borrow_mut()
            .insert(normalized, Rc::clone(&tasks));
        Ok(tasks.iter().cloned().collect())
    }

    fn get_task(&self, task_id: &str) -> Result<Task, OrbitError> {
        if let Some(task) = self.by_id.borrow().get(task_id) {
            return Ok(task.clone());
        }
        // A hydrated listing already read every bundle, so a keyed read
        // would only repeat it.
        if let Some(task) = self.hydrated_task(task_id) {
            return Ok(task);
        }
        let task = self.inner.get_task(task_id)?;
        self.by_id
            .borrow_mut()
            .insert(task_id.to_string(), task.clone());
        Ok(task)
    }

    fn get_listed_task(&self, task_id: &str) -> Result<Task, OrbitError> {
        // A canonical read already validated everything a listed read does.
        if let Some(task) = self.by_id.borrow().get(task_id) {
            return Ok(task.clone());
        }
        if let Some(task) = self.hydrated_task(task_id) {
            return Ok(task);
        }
        if let Some(task) = self.listed.borrow().get(task_id) {
            return Ok(task.clone());
        }
        let task = self.inner.get_listed_task(task_id)?;
        self.listed
            .borrow_mut()
            .insert(task_id.to_string(), task.clone());
        Ok(task)
    }

    fn get_task_comments(&self, task_id: &str) -> Result<Rc<[TaskComment]>, OrbitError> {
        if let Some(comments) = self.comments.borrow().get(task_id) {
            return Ok(Rc::clone(comments));
        }
        let comments = self.inner.get_task_comments(task_id)?;
        self.comments
            .borrow_mut()
            .insert(task_id.to_string(), Rc::clone(&comments));
        Ok(comments)
    }

    fn get_task_history(&self, task_id: &str) -> Result<Rc<[TaskHistoryEntry]>, OrbitError> {
        if let Some(history) = self.history.borrow().get(task_id) {
            return Ok(Rc::clone(history));
        }
        let history = self.inner.get_task_history(task_id)?;
        self.history
            .borrow_mut()
            .insert(task_id.to_string(), Rc::clone(&history));
        Ok(history)
    }

    fn searchable_text(&self, task: &Task) -> Result<Rc<str>, OrbitError> {
        if let Some(text) = self.searchable.borrow().get(&task.id) {
            return Ok(Rc::clone(text));
        }
        let comments = self.get_task_comments(&task.id)?;
        let text: Rc<str> = Rc::from(searchable_task_text(task, &comments));
        self.searchable
            .borrow_mut()
            .insert(task.id.clone(), Rc::clone(&text));
        Ok(text)
    }
}

use std::collections::{BTreeMap, BTreeSet};

use orbit_common::OrbitError;
use orbit_types::task::{
    ArtifactManifestFileV2, ExternalRef, Task, TaskArtifact, TaskComment, TaskHistoryEntry,
    TaskStatus,
};

use orbit_store::RegisteredTaskResolution;

use super::listing::TaskListFilter;

use crate::OrbitRuntime;
use crate::application::task::TaskJobPort;

pub(crate) type TaskHistoryResult = Result<Vec<TaskHistoryEntry>, OrbitError>;

impl OrbitRuntime {
    pub fn get_task(&self, id: &str) -> Result<Task, OrbitError> {
        self.stored().task().get(id)
    }

    /// Observational counterpart of [`Self::get_task`]: reads the task from its
    /// settled bundle without entering the task-commit boundary.
    pub(crate) fn observe_task(&self, id: &str) -> Result<Task, OrbitError> {
        if self.stored().task().held_by_owner() {
            return self.get_task(id);
        }
        self.stores()
            .tasks()
            .observe_task(id)?
            .ok_or_else(|| OrbitError::not_found(orbit_common::NotFoundKind::Task, id.to_string()))
    }

    /// Resolve a dependency target through this machine's registered owner.
    ///
    /// A dependency is the one task reference that legitimately crosses a
    /// workspace boundary: task ids are globally unique, and readiness already
    /// projects statuses across every registered workspace
    /// ([`Self::task_status_index`]). Reading the dependency's body has to
    /// follow the same ownership, or preparation reports a prerequisite that
    /// admission can plainly see as `not found` [ORB-12544].
    ///
    /// Selected-task authority is unchanged: this runtime still acts in, and
    /// writes to, its own workspace only. The resolution never falls back to
    /// another host, never accepts a caller-supplied owner, and never mutates
    /// the prerequisite's workspace.
    pub fn resolve_dependency_task(
        &self,
        id: &str,
    ) -> Result<RegisteredTaskResolution, OrbitError> {
        self.stored().task().resolve_dependency(id)
    }

    /// Whether a prerequisite named in pilot-warning prose is `done`,
    /// resolved registry-aware like admission: this workspace's store
    /// first, then the registered owner of a foreign task. Missing and
    /// unfinished targets are not done.
    pub fn warning_prerequisite_is_done(&self, id: &str) -> bool {
        matches!(self.get_task(id), Ok(found) if found.status == TaskStatus::Done)
            || matches!(
                self.get_dependency_task(id),
                Ok(Some(found)) if found.status == TaskStatus::Done
            )
    }

    /// A dependency's body through its registered owner, or `None` when no
    /// workspace registered on this machine owns it.
    pub fn get_dependency_task(&self, id: &str) -> Result<Option<Task>, OrbitError> {
        Ok(match self.resolve_dependency_task(id)? {
            RegisteredTaskResolution::Resolved(task) => Some(*task),
            RegisteredTaskResolution::Missing | RegisteredTaskResolution::ForeignAuthority => None,
        })
    }

    /// The workspace partition holding `id` on this machine, when a
    /// workspace registered here owns it.
    pub fn registered_task_workspace(&self, id: &str) -> Result<Option<String>, OrbitError> {
        self.stored().task().registered_workspace(id)
    }

    /// A dependency's history through its registered owner, or `None` when
    /// no workspace registered on this machine owns it.
    pub fn get_dependency_history(
        &self,
        id: &str,
    ) -> Result<Option<Vec<TaskHistoryEntry>>, OrbitError> {
        self.dependency_history(id)
    }

    /// Whether a dependency id names a task this machine can read.
    ///
    /// `false` covers both an id the registered owners do not hold and one
    /// whose prefix belongs to another host; neither is an error, since a
    /// dependency may be recorded before its target exists here.
    pub(crate) fn dependency_task_is_readable(&self, id: &str) -> Result<bool, OrbitError> {
        Ok(matches!(
            self.resolve_dependency_task(id)?,
            RegisteredTaskResolution::Resolved(_)
        ))
    }

    pub fn get_task_artifacts(&self, id: &str) -> Result<Vec<TaskArtifact>, OrbitError> {
        self.stored().task().artifacts(id)
    }

    pub fn get_task_artifact_manifest(
        &self,
        id: &str,
    ) -> Result<Vec<ArtifactManifestFileV2>, OrbitError> {
        self.stored().task().artifact_manifest(id)
    }

    pub fn get_task_artifact(
        &self,
        id: &str,
        path: &str,
    ) -> Result<Option<TaskArtifact>, OrbitError> {
        self.stored().task().artifact(id, path)
    }

    /// Observational counterpart of [`Self::get_task_artifact`]: reads an
    /// artifact payload from its settled bundle without entering the
    /// task-commit boundary.
    pub(crate) fn observe_task_artifact(
        &self,
        id: &str,
        path: &str,
    ) -> Result<Option<TaskArtifact>, OrbitError> {
        if self.stored().task().held_by_owner() {
            return self.get_task_artifact(id, path);
        }
        self.stores()
            .task_artifacts()
            .observe_task_artifact(id, path)
    }

    /// Read one exact artifact through the same task/path authority and inline
    /// bound as the public artifact tool. Missing evidence remains distinguishable.
    pub(crate) fn get_task_artifact_inline(
        &self,
        id: &str,
        path: &str,
    ) -> Result<Option<TaskArtifact>, OrbitError> {
        self.stored().task().artifact_inline(id, path)
    }

    pub fn get_task_comments(&self, id: &str) -> Result<Vec<TaskComment>, OrbitError> {
        self.stored().task().comments(id)
    }

    pub fn get_task_history(&self, id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
        self.stored().task().history(id)
    }

    /// Read the history of each listed task in request order, checking
    /// partition settledness once per batch rather than per task. A worker
    /// still reads each history through its owner.
    pub(crate) fn get_task_histories(&self, ids: &[String]) -> Vec<TaskHistoryResult> {
        self.stored().task().histories(ids)
    }

    /// Evidence that each listed task's history and comments are unchanged
    /// since an earlier stamp, taken without reading them and in one pass;
    /// a task is absent when nothing can vouch for its logs. A worker reads
    /// through its owner, so it has none.
    pub(crate) fn task_history_stamps(&self, ids: &[String]) -> BTreeMap<String, String> {
        self.stored()
            .task()
            .history_stamps(ids)
            .unwrap_or_else(|error| {
                tracing::debug!(%error, "task history stamps unavailable");
                BTreeMap::new()
            })
    }

    /// Evidence that each listed task's whole bundle is unchanged since an
    /// earlier stamp, taken without reading it; a task is absent when
    /// nothing can vouch for it. A worker reads through its owner, so it has
    /// none.
    pub(crate) fn task_bundle_stamps(&self, ids: &[String]) -> BTreeMap<String, String> {
        self.stored()
            .task()
            .bundle_stamps(ids)
            .unwrap_or_else(|error| {
                tracing::debug!(%error, "task bundle stamps unavailable");
                BTreeMap::new()
            })
    }

    pub fn list_tasks(&self) -> Result<Vec<Task>, OrbitError> {
        self.stored().task().list()
    }

    /// The workspace's tasks as [`Self::list_tasks`] returns them, minus the
    /// body documents (`description`, `acceptance_criteria`, `plan` and
    /// `execution_summary` are empty).
    ///
    /// Reads envelope metadata only, so the cost is one index probe per task
    /// instead of a bundle read. Use it for aggregates that read status,
    /// attribution, tags, priority, type or timestamps; anything that renders
    /// or forwards a task body still needs [`Self::list_tasks`] or
    /// [`Self::get_task`]. Worker invocations collect complete bounded bodyless
    /// pages through their authenticated owner; any failed page fails the read.
    pub fn list_task_metadata(&self) -> Result<Vec<Task>, OrbitError> {
        self.stored().task().metadata()
    }

    /// [`Self::list_task_metadata`] narrowed to the tasks carrying at least
    /// one of `tags` (matched case-insensitively, as tag filters are), in the
    /// same newest-first order. The store selects them from its index after
    /// the same single freshness pass, so the cost follows the tagged tasks,
    /// not the workspace. An empty `tags` selects nothing.
    pub fn list_task_metadata_with_any_tag(
        &self,
        tags: &BTreeSet<String>,
    ) -> Result<Vec<Task>, OrbitError> {
        if tags.is_empty() {
            return Ok(Vec::new());
        }
        self.stored().task().metadata_with_any_tag(tags)
    }

    /// [`Self::list_task_metadata`] for the listed `ids` only: one keyed read
    /// per id, so the cost follows the ids asked for, not the workspace. A
    /// worker invocation pages bounded ID selections through its owner.
    pub fn list_task_metadata_for_ids(
        &self,
        ids: &BTreeSet<String>,
    ) -> Result<Vec<Task>, OrbitError> {
        self.stored().task().metadata_for_ids(ids)
    }

    /// [`Self::list_task_metadata_for_ids`] from the settled snapshot, for
    /// display labels: no commit-boundary section or recovery, so a held
    /// task writer never stalls the read. An id whose bundle is in flight is
    /// absent. Never an admission or mutation precondition.
    pub fn observe_task_metadata_for_ids(
        &self,
        ids: &BTreeSet<String>,
    ) -> Result<Vec<Task>, OrbitError> {
        self.stored().task().observe_metadata_for_ids(ids)
    }

    /// Creation time and status for settled tasks whose current status
    /// is in `statuses` or whose `updated_at` is at or after `updated_since`,
    /// projected from the validated index without parsing every envelope on
    /// disk.
    pub(crate) fn task_lifecycle_stamps_matching(
        &self,
        statuses: &[TaskStatus],
        updated_since: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<orbit_store::contract::TaskLifecycleStamp>, OrbitError> {
        self.stored()
            .task()
            .lifecycle_stamps_matching(statuses, updated_since)
    }

    /// Each backlog task whose effective OS requirement this host does not
    /// satisfy, with the wait: `ORB-12 waits for a macos host (os:macos)`.
    ///
    /// The requirement includes the assigned crew's executor `host_os`, or
    /// the default when no supported pool can run it. A drain reports these,
    /// so one that starts nothing does not read as an empty backlog.
    pub fn host_os_backlog_waits(&self) -> Result<Vec<String>, OrbitError> {
        let limits = self.executor_host_os_limits()?;
        let pools =
            crate::app::port::TaskJob(self).crew_pools_for_input(&serde_json::Value::Null)?;
        let mut waits = Vec::new();
        for task in self.list_task_metadata()? {
            if task.status != orbit_types::task::TaskStatus::Backlog {
                continue;
            }
            let wait =
                crate::app::port::TaskJob(self).host_os_wait_for_task(&task, &pools, &limits);
            if let Some(wait) = wait {
                waits.push(format!("{} {wait}", task.id));
            }
        }
        Ok(waits)
    }

    /// [`Self::host_os_backlog_waits`] as one drain-start warning, or `None`
    /// when this host can start every backlog task (or the backlog cannot be
    /// read, which the drain itself reports).
    pub fn host_os_backlog_warning(&self) -> Option<String> {
        let waits = self.host_os_backlog_waits().ok()?;
        (!waits.is_empty()).then(|| {
            format!(
                "{} backlog task(s) need a host of another OS and will not start on this {} \
                 host: {}",
                waits.len(),
                self.host_os()
                    .map_or(std::env::consts::OS, orbit_types::task::HostOs::as_str),
                waits.join("; ")
            )
        })
    }

    /// Each backlog task tagged `ui` that waits only for this host's browser
    /// kit: this host satisfies its OS requirement, and its kit is not
    /// verified. Empty once the kit is verified. `orbit doctor` warns with
    /// these, so a host without a kit never leaves its UI work waiting
    /// unexplained.
    pub fn browser_kit_backlog_waits(&self) -> Result<Vec<String>, OrbitError> {
        if self.browser_kit_verified() {
            return Ok(Vec::new());
        }
        // The local index narrows to this filter; an owner answers whole
        // metadata scans only, so the predicate below decides either way.
        let filter = TaskListFilter {
            statuses: Some(vec![TaskStatus::Backlog]),
            any_tags: vec![orbit_types::task::UI_TAG.to_string()],
            ..TaskListFilter::default()
        };
        let candidates = self
            .stored()
            .task()
            .metadata_covering(&filter)?
            .into_iter()
            .filter(|task| {
                task.status == TaskStatus::Backlog
                    && orbit_types::task::requires_browser_kit(&task.tags)
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let limits = self.executor_host_os_limits()?;
        let pools =
            crate::app::port::TaskJob(self).crew_pools_for_input(&serde_json::Value::Null)?;
        Ok(candidates
            .into_iter()
            .filter(|task| {
                crate::app::port::TaskJob(self)
                    .host_os_wait_for_task(task, &pools, &limits)
                    .is_none()
            })
            .map(|task| task.id)
            .collect())
    }

    /// Returns the coordination registry's global status projection for
    /// dependency readiness while leaving task listing workspace-scoped.
    pub fn task_status_index(
        &self,
    ) -> Result<BTreeMap<String, orbit_types::task::TaskStatus>, OrbitError> {
        self.stored().task().status_index()
    }

    /// The status projection dependency satisfaction reads for `tasks`: the
    /// global index ([`Self::task_status_index`]) with each archived
    /// `blocked_by` target that reached `done` before it was archived
    /// projected as `done` ([`Self::satisfy_completed_archived_dependencies`]).
    pub fn dependency_status_index<'a>(
        &self,
        tasks: impl IntoIterator<Item = &'a Task>,
    ) -> Result<BTreeMap<String, orbit_types::task::TaskStatus>, OrbitError> {
        let mut status_by_id = self.task_status_index()?;
        self.satisfy_completed_archived_dependencies(&mut status_by_id, tasks);
        Ok(status_by_id)
    }

    /// [`Self::dependency_status_index`] for display: the registry's global
    /// projection read outside the commit boundary.
    pub fn observe_dependency_status_index<'a>(
        &self,
        tasks: impl IntoIterator<Item = &'a Task>,
    ) -> Result<BTreeMap<String, orbit_types::task::TaskStatus>, OrbitError> {
        let mut status_by_id = self.stored().task().observe_status_index()?;
        self.satisfy_completed_archived_dependencies(&mut status_by_id, tasks);
        Ok(status_by_id)
    }

    /// Apply the shared archived-dependency rule
    /// ([`orbit_types::task::satisfy_completed_archived_dependencies`]) to an
    /// existing status projection for `tasks`' dependency edges. Each archived
    /// target's history is read through its registered owner; an unreadable
    /// one keeps its dead end rather than failing the caller.
    pub fn satisfy_completed_archived_dependencies<'a>(
        &self,
        status_by_id: &mut BTreeMap<String, orbit_types::task::TaskStatus>,
        tasks: impl IntoIterator<Item = &'a Task>,
    ) {
        let Ok(()) =
            orbit_types::task::satisfy_completed_archived_dependencies::<std::convert::Infallible>(
                status_by_id,
                tasks.into_iter().flat_map(Task::dependencies),
                |id| {
                    Ok(self.dependency_history(id).unwrap_or_else(|error| {
                        orbit_common::tracing::warn!(
                            task_id = id,
                            %error,
                            "archived dependency history unreadable; keeping it a dead end"
                        );
                        None
                    }))
                },
            );
    }

    /// Status history of a dependency target, read through its registered
    /// owner like [`Self::resolve_dependency_task`].
    pub fn dependency_history(
        &self,
        id: &str,
    ) -> Result<Option<Vec<TaskHistoryEntry>>, OrbitError> {
        self.stored().task().dependency_history(id)
    }

    /// Status distribution per complexity bucket from the generated task index.
    pub fn task_completion_by_complexity(
        &self,
    ) -> Result<Vec<orbit_store::TaskCompletionByComplexity>, OrbitError> {
        self.stored().task().completion_by_complexity()
    }

    /// `task_id →` complexity bucket from the generated task index.
    pub fn task_complexity_by_id(&self) -> Result<BTreeMap<String, String>, OrbitError> {
        self.stored().task().complexity_by_id()
    }

    /// Terminal tasks the generated index dates at or after `since` (all of
    /// them for `None`), oldest first; see
    /// [`orbit_store::TaskTerminalTransition`] for what the time means.
    pub fn task_terminal_transitions(
        &self,
        since: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<Vec<orbit_store::TaskTerminalTransition>, OrbitError> {
        self.stored().task().terminal_transitions(since)
    }

    /// `bug` tasks the generated index dates (by `created_at`) at or after
    /// `since` (all of them for `None`), oldest first; see
    /// [`orbit_store::TaskDefectFiling`].
    pub fn task_defect_filings(
        &self,
        since: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<Vec<orbit_store::TaskDefectFiling>, OrbitError> {
        self.stored().task().defect_filings(since)
    }

    pub fn list_tasks_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        self.stored().task().list_by_tags(tags)
    }

    pub fn list_tasks_filtered(
        &self,
        status: Option<orbit_types::task::TaskStatus>,
        priority: Option<orbit_types::task::TaskPriority>,
        parent_id: Option<&str>,
        job_run_id: Option<&str>,
        external_ref: Option<&ExternalRef>,
        has_external_ref_system: Option<&str>,
    ) -> Result<Vec<Task>, OrbitError> {
        self.stored().task().list_filtered(
            status,
            priority,
            parent_id,
            job_run_id,
            external_ref,
            has_external_ref_system,
        )
    }

    /// The tasks run `run_id` bound on the machine that executes it.
    ///
    /// A run id is unique only within one machine's store, so the owner's own
    /// drain and a follower's claimed leaf can mint the same id in the same
    /// minute [ORB-13649]. A binding records the machine its run executed on,
    /// and that pair is what identifies the run. A claimed leaf asks the owner,
    /// which scopes the read to the leaf's trusted execution machine; a local
    /// run is scoped to the machine its own record names.
    pub fn list_run_tasks(&self, run_id: &str) -> Result<Vec<Task>, OrbitError> {
        let scope = self.stored().task().run_task_scope(run_id)?;
        let mut tasks = self.list_tasks_filtered(None, None, None, Some(run_id), None, None)?;
        scope.narrow(&mut tasks);
        Ok(tasks)
    }

    /// Observational counterpart of [`Self::list_run_tasks`]: reads task
    /// envelopes from the settled snapshot without entering the task-commit
    /// boundary.
    pub(crate) fn observe_run_tasks(&self, run_id: &str) -> Result<Vec<Task>, OrbitError> {
        if self.stored().task().held_by_owner() {
            return self.list_run_tasks(run_id);
        }
        if !self.stored().task().reads_visible() {
            return Ok(Vec::new());
        }
        let scope = self.stored().task().run_task_scope(run_id)?;
        let filter = super::listing::TaskListFilter {
            job_run_id: Some(run_id.to_string()),
            ..Default::default()
        };
        let page = self.stores().tasks().observe_task_rows(
            &filter,
            usize::MAX,
            None,
            super::listing::TaskListHydration::EnvelopeOnly,
        )?;
        let mut tasks: Vec<Task> = page.items.into_iter().map(|row| row.task).collect();
        scope.narrow(&mut tasks);
        Ok(tasks)
    }

    pub fn search_tasks(&self, query: &str) -> Result<Vec<Task>, OrbitError> {
        self.stored().task().search(query)
    }

    /// Stream tasks matching `query` to `visit` in listing order until it
    /// returns `false`, as [`Self::search_tasks_filtered`] followed by the
    /// `statuses` filter and `admit` would yield them.
    ///
    /// The store selects `statuses` from its index, so a task in another
    /// status costs no read. `admit` judges a task from its envelope alone,
    /// so the store skips the body read for every task it rejects, and
    /// stopping early skips the rest. A worker invocation reads through its
    /// owner, which answers whole searches only, so it filters that answer
    /// instead.
    pub(crate) fn search_tasks_visit(
        &self,
        query: &str,
        tags: &[String],
        statuses: Option<&[TaskStatus]>,
        admit: &dyn Fn(&Task) -> bool,
        visit: &mut dyn FnMut(Task) -> bool,
    ) -> Result<(), OrbitError> {
        self.stored()
            .task()
            .search_visit(query, tags, statuses, admit, visit)
    }

    /// Run `op` as one read section of this workspace's task store: the task
    /// reads it makes on this thread share one acquisition of the commit
    /// boundary instead of each taking it
    /// ([`orbit_store::TaskV2Store::in_read_section`]). For a read-only
    /// surface whose reads are many and short; `op` must not admit work or
    /// wait on another thread's task reads. A worker reads through its owner
    /// and a replica checkout reads no local tasks, so both run `op` directly.
    pub(crate) fn in_task_read_section<T>(
        &self,
        op: impl FnOnce() -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        self.stored().task().in_read_section(op)
    }

    /// Run `op` while holding this task's write lock, returning its value.
    ///
    /// The store lock takes `&mut dyn FnMut() -> Result<(), OrbitError>` so
    /// it stays object-safe; this wrapper adapts a value-returning `FnOnce`
    /// to it, so callers need no captured `Option` plumbing or unreachable
    /// "did not run" branch of their own. `op` consumes its inputs, so
    /// values used only inside the lock are moved rather than cloned.
    pub(crate) fn with_task_write_locked<T>(
        &self,
        id: &str,
        op: impl FnOnce() -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        self.with_task_locked_via(id, run_under_task_write_lock, op)
    }

    /// [`Self::with_task_write_locked`] under the comment write lock, for
    /// an operator's comment-only update admitted under an execution claim.
    pub(crate) fn with_task_comment_write_locked<T>(
        &self,
        id: &str,
        op: impl FnOnce() -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        self.with_task_locked_via(id, run_under_task_comment_write_lock, op)
    }

    /// Run `op` under the task lock `lock` selects, returning its value.
    fn with_task_locked_via<T>(
        &self,
        id: &str,
        lock: TaskLockFn,
        op: impl FnOnce() -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        let mut op = Some(op);
        let mut output = None;
        lock(self.stores().tasks(), id, &mut || {
            if let Some(op) = op.take() {
                output = Some(op()?);
            }
            Ok(())
        })?;
        output.ok_or_else(|| {
            OrbitError::Execution("task write lock did not run its operation".into())
        })
    }

    pub fn search_tasks_filtered(
        &self,
        query: &str,
        tags: &[String],
    ) -> Result<Vec<Task>, OrbitError> {
        self.stored().task().search_filtered(query, tags)
    }
}

type TaskLockFn = fn(
    &orbit_store::TaskV2Store,
    &str,
    &mut dyn FnMut() -> Result<(), OrbitError>,
) -> Result<(), OrbitError>;

fn run_under_task_write_lock(
    tasks: &orbit_store::TaskV2Store,
    id: &str,
    op: &mut dyn FnMut() -> Result<(), OrbitError>,
) -> Result<(), OrbitError> {
    tasks.with_task_write_lock(id, op)
}

fn run_under_task_comment_write_lock(
    tasks: &orbit_store::TaskV2Store,
    id: &str,
    op: &mut dyn FnMut() -> Result<(), OrbitError>,
) -> Result<(), OrbitError> {
    tasks.with_task_comment_write_lock(id, op)
}

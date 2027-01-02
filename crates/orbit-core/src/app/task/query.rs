use orbit_common::OrbitError;
use orbit_store::RegisteredTaskResolution;
use orbit_types::task::{
    ArtifactManifestFileV2, ExternalRef, Task, TaskArtifact, TaskComment, TaskHistoryEntry,
    TaskStatus, is_valid_orb_task_id,
};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use super::row::TaskListFilter;
use crate::app::port::TaskJob;
use crate::app::task::TaskCrewPoolPort;
use crate::runtime::Run;
use crate::runtime::Stored;

pub(crate) type TaskHistoryResult = Result<Vec<TaskHistoryEntry>, OrbitError>;

type TaskLockFn = fn(
    &orbit_store::TaskV2Store,
    &str,
    &mut dyn FnMut() -> Result<(), OrbitError>,
) -> Result<(), OrbitError>;

pub fn get_task(rt: &Stored, id: &str) -> Result<Task, OrbitError> {
    rt.task().get(id)
}

/// Observational counterpart of [`get_task`]: reads the task from its
/// settled bundle without entering the task-commit boundary.
pub(crate) fn observe_task(rt: &Stored, id: &str) -> Result<Task, OrbitError> {
    if rt.task().held_by_owner() {
        return get_task(rt, id);
    }
    rt.stores()
        .tasks()
        .observe_task(id)?
        .ok_or_else(|| OrbitError::not_found(orbit_common::NotFoundKind::Task, id.to_string()))
}

/// A dependency's body and the task-store partition that holds it, read as
/// [`observe_task`] reads, or `None` when no workspace registered on this
/// machine owns the id. A claimed worker's read carries no partition: its
/// owner serves the worker's own workspace.
pub(crate) fn observe_dependency_task(
    rt: &Stored,
    id: &str,
) -> Result<Option<(Task, Option<String>)>, OrbitError> {
    if rt.task().held_by_owner() {
        return Ok(get_dependency_task(rt, id)?.map(|task| (task, None)));
    }
    let store = rt.stores().tasks();
    let RegisteredTaskResolution::Resolved(task) = store.observe_registered_task(id)? else {
        return Ok(None);
    };
    Ok(Some((*task, store.observe_registered_task_workspace(id)?)))
}

/// Resolve a dependency target through this machine's registered owner.
///
/// A dependency is the one task reference that legitimately crosses a
/// workspace boundary: task ids are globally unique, and readiness already
/// projects statuses across every registered workspace
/// ([`task_status_index`]). Reading the dependency's body has to
/// follow the same ownership, or preparation reports a prerequisite that
/// admission can plainly see as `not found` [ORB-12544].
///
/// Selected-task authority is unchanged: this runtime still acts in, and
/// writes to, its own workspace only. The resolution never falls back to
/// another host, never accepts a caller-supplied owner, and never mutates
/// the prerequisite's workspace.
pub(crate) fn resolve_dependency_task(
    rt: &Stored,
    id: &str,
) -> Result<RegisteredTaskResolution, OrbitError> {
    rt.task().resolve_dependency(id)
}

/// Whether a prerequisite named in pilot-warning prose is `done`,
/// resolved registry-aware like admission: this workspace's store
/// first, then the registered owner of a foreign task. Missing and
/// unfinished targets are not done.
pub(crate) fn warning_prerequisite_is_done(rt: &Stored, id: &str) -> bool {
    matches!(get_task(rt, id), Ok(found) if found.status == TaskStatus::Done)
        || matches!(
            get_dependency_task(rt, id),
            Ok(Some(found)) if found.status == TaskStatus::Done
        )
}

/// A dependency's body through its registered owner, or `None` when no
/// workspace registered on this machine owns it.
pub fn get_dependency_task(rt: &Stored, id: &str) -> Result<Option<Task>, OrbitError> {
    Ok(match resolve_dependency_task(rt, id)? {
        RegisteredTaskResolution::Resolved(task) => Some(*task),
        RegisteredTaskResolution::Missing | RegisteredTaskResolution::ForeignAuthority => None,
    })
}

/// The workspace partition holding `id` on this machine, when a
/// workspace registered here owns it.
pub fn registered_task_workspace(rt: &Stored, id: &str) -> Result<Option<String>, OrbitError> {
    rt.task().registered_workspace(id)
}

/// A dependency's history through its registered owner, or `None` when
/// no workspace registered on this machine owns it.
pub fn get_dependency_history(
    rt: &Stored,
    id: &str,
) -> Result<Option<Vec<TaskHistoryEntry>>, OrbitError> {
    dependency_history(rt, id)
}

/// Whether a dependency id names a task this machine can read.
///
/// `false` covers both an id the registered owners do not hold and one
/// whose prefix belongs to another host; neither is an error, since a
/// dependency may be recorded before its target exists here.
pub(crate) fn dependency_task_is_readable(rt: &Stored, id: &str) -> Result<bool, OrbitError> {
    Ok(matches!(
        resolve_dependency_task(rt, id)?,
        RegisteredTaskResolution::Resolved(_)
    ))
}

pub fn get_task_artifacts(rt: &Stored, id: &str) -> Result<Vec<TaskArtifact>, OrbitError> {
    rt.task().artifacts(id)
}

pub fn get_task_artifact_manifest(
    rt: &Stored,
    id: &str,
) -> Result<Vec<ArtifactManifestFileV2>, OrbitError> {
    rt.task().artifact_manifest(id)
}

pub fn get_task_artifact(
    rt: &Stored,
    id: &str,
    path: &str,
) -> Result<Option<TaskArtifact>, OrbitError> {
    rt.task().artifact(id, path)
}

/// Observational counterpart of [`get_task_artifact`]: reads an
/// artifact payload from its settled bundle without entering the
/// task-commit boundary.
pub(crate) fn observe_task_artifact(
    rt: &Stored,
    id: &str,
    path: &str,
) -> Result<Option<TaskArtifact>, OrbitError> {
    if rt.task().held_by_owner() {
        return get_task_artifact(rt, id, path);
    }
    rt.stores().task_artifacts().observe_task_artifact(id, path)
}

/// Read one exact artifact through the same task/path authority and inline
/// bound as the public artifact tool. Missing evidence remains distinguishable.
/// The task lookup is a strict full-bundle read; the blob itself is verified
/// selectively, so an unrelated unreadable payload still fails this lookup.
pub(crate) fn get_task_artifact_inline(
    rt: &Stored,
    id: &str,
    path: &str,
) -> Result<Option<TaskArtifact>, OrbitError> {
    rt.task().artifact_inline(id, path)
}

pub fn get_task_comments(rt: &Stored, id: &str) -> Result<Vec<TaskComment>, OrbitError> {
    rt.task().comments(id)
}

pub fn get_task_history(rt: &Stored, id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
    rt.task().history(id)
}

/// `history` when the caller already loaded it; otherwise task `id`'s
/// history, read from the store.
pub(crate) fn given_or_read_history<'a>(
    rt: &Stored,
    id: &str,
    history: Option<&'a [TaskHistoryEntry]>,
) -> Result<Cow<'a, [TaskHistoryEntry]>, OrbitError> {
    Ok(match history {
        Some(history) => Cow::Borrowed(history),
        None => Cow::Owned(get_task_history(rt, id)?),
    })
}

/// `comments` when the caller already loaded them; otherwise task `id`'s
/// comments, read from the store.
pub(crate) fn given_or_read_comments<'a>(
    rt: &Stored,
    id: &str,
    comments: Option<&'a [TaskComment]>,
) -> Result<Cow<'a, [TaskComment]>, OrbitError> {
    Ok(match comments {
        Some(comments) => Cow::Borrowed(comments),
        None => Cow::Owned(get_task_comments(rt, id)?),
    })
}

/// Read the history of each listed task in request order, checking
/// partition settledness once per batch rather than per task. A worker
/// still reads each history through its owner.
pub(crate) fn get_task_histories(rt: &Stored, ids: &[String]) -> Vec<TaskHistoryResult> {
    rt.task().histories(ids)
}

/// Evidence that each listed task's history and comments are unchanged
/// since an earlier stamp, taken without reading them and in one pass;
/// a task is absent when nothing can vouch for its logs. A worker reads
/// through its owner, so it has none.
pub(crate) fn task_history_stamps(rt: &Stored, ids: &[String]) -> BTreeMap<String, String> {
    rt.task().history_stamps(ids).unwrap_or_else(|error| {
        tracing::debug!(%error, "task history stamps unavailable");
        BTreeMap::new()
    })
}

/// Evidence that each listed task's whole bundle is unchanged since an
/// earlier stamp, taken without reading it; a task is absent when
/// nothing can vouch for it. A worker reads through its owner, so it has
/// none.
pub(crate) fn task_bundle_stamps(rt: &Stored, ids: &[String]) -> BTreeMap<String, String> {
    rt.task().bundle_stamps(ids).unwrap_or_else(|error| {
        tracing::debug!(%error, "task bundle stamps unavailable");
        BTreeMap::new()
    })
}

pub fn list_tasks(rt: &Stored) -> Result<Vec<Task>, OrbitError> {
    rt.task().list()
}

/// The workspace's tasks as [`list_tasks`] returns them, minus the
/// body documents (`description`, `acceptance_criteria`, `plan` and
/// `execution_summary` are empty).
///
/// Reads envelope metadata only, so the cost is one index probe per task
/// instead of a bundle read. Use it for aggregates that read status,
/// attribution, tags, priority, type or timestamps; anything that renders
/// or forwards a task body still needs [`list_tasks`] or
/// [`get_task`]. Worker invocations collect complete bounded bodyless
/// pages through their authenticated owner; any failed page fails the read.
pub fn list_task_metadata(rt: &Stored) -> Result<Vec<Task>, OrbitError> {
    rt.task().metadata()
}

/// [`list_task_metadata`] narrowed to the tasks carrying at least
/// one of `tags` (matched case-insensitively, as tag filters are), in the
/// same newest-first order. The store selects them from its index after
/// the same single freshness pass, so the cost follows the tagged tasks,
/// not the workspace. An empty `tags` selects nothing.
pub(crate) fn list_task_metadata_with_any_tag(
    rt: &Stored,
    tags: &BTreeSet<String>,
) -> Result<Vec<Task>, OrbitError> {
    if tags.is_empty() {
        return Ok(Vec::new());
    }
    rt.task().metadata_with_any_tag(tags)
}

/// [`list_task_metadata`] narrowed to the tasks carrying all of `tags`
/// (matched case-insensitively, as tag filters are), in the same newest-first
/// order. An empty `tags` returns [`list_task_metadata`].
pub(crate) fn list_task_metadata_by_tags(
    rt: &Stored,
    tags: &[String],
) -> Result<Vec<Task>, OrbitError> {
    let normalized = orbit_types::task::normalize_task_tags(tags.to_vec());
    if normalized.is_empty() {
        return list_task_metadata(rt);
    }
    let filter = TaskListFilter {
        tags: normalized.clone(),
        ..TaskListFilter::default()
    };
    let mut tasks = rt.task().metadata_covering(&filter)?;
    tasks.retain(|task| task_has_all_normalized_tags(task, &normalized));
    Ok(tasks)
}

pub(crate) fn task_has_all_normalized_tags(task: &Task, normalized: &[String]) -> bool {
    normalized.iter().all(|required| {
        task.tags
            .iter()
            .any(|tag| tag.trim().to_lowercase() == *required)
    })
}

/// [`list_task_metadata`] for the listed `ids` only: one keyed read
/// per id, so the cost follows the ids asked for, not the workspace. A
/// worker invocation pages bounded ID selections through its owner.
pub fn list_task_metadata_for_ids(
    rt: &Stored,
    ids: &BTreeSet<String>,
) -> Result<Vec<Task>, OrbitError> {
    rt.task().metadata_for_ids(ids)
}

/// [`list_task_metadata_for_ids`] from the settled snapshot, for
/// display labels: no commit-boundary section or recovery, so a held
/// task writer never stalls the read. An id whose bundle is in flight is
/// absent. Never an admission or mutation precondition.
pub(crate) fn observe_task_metadata_for_ids(
    rt: &Stored,
    ids: &BTreeSet<String>,
) -> Result<Vec<Task>, OrbitError> {
    rt.task().observe_metadata_for_ids(ids)
}

/// Creation time and status for settled tasks whose current status
/// is in `statuses` or whose `updated_at` is at or after `updated_since`,
/// projected from the validated index without parsing every envelope on
/// disk.
pub(crate) fn task_lifecycle_stamps_matching(
    rt: &Stored,
    statuses: &[TaskStatus],
    updated_since: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<orbit_store::contract::TaskLifecycleStamp>, OrbitError> {
    rt.task().lifecycle_stamps_matching(statuses, updated_since)
}

/// Each backlog task whose effective OS requirement this host does not
/// satisfy, with the wait: `ORB-12 waits for a macos host (os:macos)`.
///
/// The requirement includes the assigned crew's executor `host_os`, or
/// the default when no supported pool can run it. A drain reports these,
/// so one that starts nothing does not read as an empty backlog.
fn host_os_backlog_waits(rt: &Run) -> Result<Vec<String>, OrbitError> {
    let limits = rt.host().executor_host_os_limits()?;
    let pools = TaskJob(rt).crew_pools_for_input(&serde_json::Value::Null)?;
    let mut waits = Vec::new();
    for task in list_task_metadata(rt.stored())? {
        if task.status != orbit_types::task::TaskStatus::Backlog {
            continue;
        }
        let wait = TaskJob(rt).host_os_wait_for_task(&task, &pools, &limits);
        if let Some(wait) = wait {
            waits.push(format!("{} {wait}", task.id));
        }
    }
    Ok(waits)
}

/// `host_os_backlog_waits` as one drain-start warning, or `None`
/// when this host can start every backlog task (or the backlog cannot be
/// read, which the drain itself reports).
pub fn host_os_backlog_warning(rt: &Run) -> Option<String> {
    let waits = host_os_backlog_waits(rt).ok()?;
    (!waits.is_empty()).then(|| {
        format!(
            "{} backlog task(s) need a host of another OS and will not start on this {} \
             host: {}",
            waits.len(),
            crate::runtime::host_os(rt.base())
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
pub fn browser_kit_backlog_waits(rt: &Run) -> Result<Vec<String>, OrbitError> {
    if rt.host().browser_kit_verified() {
        return Ok(Vec::new());
    }
    // The local index narrows to this filter; an owner answers whole
    // metadata scans only, so the predicate below decides either way.
    let filter = TaskListFilter {
        statuses: Some(vec![TaskStatus::Backlog]),
        any_tags: vec![orbit_types::task::UI_TAG.to_string()],
        ..TaskListFilter::default()
    };
    let candidates = rt
        .stored()
        .task()
        .observe_metadata_covering(&filter)?
        .into_iter()
        .filter(|task| {
            task.status == TaskStatus::Backlog
                && orbit_types::task::requires_browser_kit(&task.tags)
        })
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let limits = rt.host().executor_host_os_limits()?;
    let pools = TaskJob(rt).crew_pools_for_input(&serde_json::Value::Null)?;
    Ok(candidates
        .into_iter()
        .filter(|task| {
            TaskJob(rt)
                .host_os_wait_for_task(task, &pools, &limits)
                .is_none()
        })
        .map(|task| task.id)
        .collect())
}

/// Returns the coordination registry's global status projection for
/// dependency readiness while leaving task listing workspace-scoped.
pub fn task_status_index(
    rt: &Stored,
) -> Result<BTreeMap<String, orbit_types::task::TaskStatus>, OrbitError> {
    rt.task().status_index()
}

/// The status projection dependency satisfaction reads for `tasks`: the
/// global index ([`task_status_index`]) with each archived
/// `blocked_by` target that reached `done` before it was archived
/// projected as `done` ([`satisfy_completed_archived_dependencies`]).
pub fn dependency_status_index<'a>(
    rt: &Stored,
    tasks: impl IntoIterator<Item = &'a Task>,
) -> Result<BTreeMap<String, orbit_types::task::TaskStatus>, OrbitError> {
    let mut status_by_id = task_status_index(rt)?;
    satisfy_completed_archived_dependencies(rt, &mut status_by_id, tasks);
    Ok(status_by_id)
}

/// [`dependency_status_index`] for display: the registry's global
/// projection read outside the commit boundary.
pub(crate) fn observe_dependency_status_index<'a>(
    rt: &Stored,
    tasks: impl IntoIterator<Item = &'a Task>,
) -> Result<BTreeMap<String, orbit_types::task::TaskStatus>, OrbitError> {
    let mut status_by_id = rt.task().observe_status_index()?;
    satisfy_completed_archived_dependencies(rt, &mut status_by_id, tasks);
    Ok(status_by_id)
}

/// The union of task ids referenced by the supplied rows. Other namespaces,
/// such as friction and ADR ids, have no task status.
pub(super) fn task_reference_targets<'a>(
    tasks: impl IntoIterator<Item = &'a Task>,
) -> BTreeSet<String> {
    tasks
        .into_iter()
        .flat_map(|task| {
            task.dependencies().into_iter().chain(
                task.relations
                    .iter()
                    .map(|relation| relation.target.clone()),
            )
        })
        .filter(|id| is_valid_orb_task_id(id))
        .collect()
}

/// Apply the shared archived-dependency rule
/// ([`orbit_types::task::satisfy_completed_archived_dependencies`]) to an
/// existing status projection for `tasks`' dependency edges. Each archived
/// target's history is read through its registered owner; an unreadable
/// one keeps its dead end rather than failing the caller.
pub fn satisfy_completed_archived_dependencies<'a>(
    rt: &Stored,
    status_by_id: &mut BTreeMap<String, orbit_types::task::TaskStatus>,
    tasks: impl IntoIterator<Item = &'a Task>,
) {
    let Ok(()) =
        orbit_types::task::satisfy_completed_archived_dependencies::<std::convert::Infallible>(
            status_by_id,
            tasks.into_iter().flat_map(Task::dependencies),
            |id| {
                Ok(dependency_history(rt, id).unwrap_or_else(|error| {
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
/// owner like `resolve_dependency_task`.
pub fn dependency_history(
    rt: &Stored,
    id: &str,
) -> Result<Option<Vec<TaskHistoryEntry>>, OrbitError> {
    rt.task().dependency_history(id)
}

/// Status distribution per complexity bucket from the generated task index.
pub fn task_completion_by_complexity(
    rt: &Stored,
) -> Result<Vec<orbit_store::TaskCompletionByComplexity>, OrbitError> {
    rt.task().completion_by_complexity()
}

/// `task_id →` complexity bucket from the generated task index.
pub fn task_complexity_by_id(rt: &Stored) -> Result<BTreeMap<String, String>, OrbitError> {
    rt.task().complexity_by_id()
}

/// Terminal tasks the generated index dates at or after `since` (all of
/// them for `None`), oldest first; see
/// [`orbit_store::TaskTerminalTransition`] for what the time means.
pub fn task_terminal_transitions(
    rt: &Stored,
    since: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<Vec<orbit_store::TaskTerminalTransition>, OrbitError> {
    rt.task().terminal_transitions(since)
}

/// `bug` tasks the generated index dates (by `created_at`) at or after
/// `since` (all of them for `None`), oldest first; see
/// [`orbit_store::TaskDefectFiling`].
pub fn task_defect_filings(
    rt: &Stored,
    since: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<Vec<orbit_store::TaskDefectFiling>, OrbitError> {
    rt.task().defect_filings(since)
}

pub fn list_tasks_by_tags(rt: &Stored, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
    rt.task().list_by_tags(tags)
}

pub fn list_tasks_filtered(
    rt: &Stored,
    status: Option<orbit_types::task::TaskStatus>,
    priority: Option<orbit_types::task::TaskPriority>,
    parent_id: Option<&str>,
    job_run_id: Option<&str>,
    external_ref: Option<&ExternalRef>,
    has_external_ref_system: Option<&str>,
) -> Result<Vec<Task>, OrbitError> {
    rt.task().list_filtered(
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
pub fn list_run_tasks(rt: &Stored, run_id: &str) -> Result<Vec<Task>, OrbitError> {
    let scope = rt.task().run_task_scope(run_id)?;
    let mut tasks = list_tasks_filtered(rt, None, None, None, Some(run_id), None, None)?;
    scope.narrow(&mut tasks);
    Ok(tasks)
}

#[cfg(feature = "test-support")]
pub fn search_tasks(rt: &Stored, query: &str) -> Result<Vec<Task>, OrbitError> {
    rt.task().search(query)
}

/// Stream tasks matching `query` to `visit` in listing order until it
/// returns `false`, as [`search_tasks_filtered`] followed by the
/// `statuses` filter and `admit` would yield them.
///
/// The store selects `statuses` from its index, so a task in another
/// status costs no read. `admit` judges a task from its envelope alone,
/// so the store skips the body read for every task it rejects, and
/// stopping early skips the rest. A worker invocation reads through its
/// owner, which answers whole searches only, so it filters that answer
/// instead.
pub(crate) fn search_tasks_visit(
    rt: &Stored,
    query: &str,
    tags: &[String],
    statuses: Option<&[TaskStatus]>,
    admit: &dyn Fn(&Task) -> bool,
    visit: &mut dyn FnMut(Task) -> bool,
) -> Result<(), OrbitError> {
    rt.task().search_visit(query, tags, statuses, admit, visit)
}

/// Run `op` as one read section of this workspace's task store: the task
/// reads it makes on this thread share one acquisition of the commit
/// boundary instead of each taking it
/// ([`orbit_store::TaskV2Store::in_read_section`]). For a read-only
/// surface whose reads are many and short; `op` must not admit work or
/// wait on another thread's task reads. A worker reads through its owner
/// and a replica checkout reads no local tasks, so both run `op` directly.
pub(crate) fn in_task_read_section<T>(
    rt: &Stored,
    op: impl FnOnce() -> Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    rt.task().in_read_section(op)
}

/// Run `op` while holding this task's write lock, returning its value.
///
/// The store lock takes `&mut dyn FnMut() -> Result<(), OrbitError>` so
/// it stays object-safe; this wrapper adapts a value-returning `FnOnce`
/// to it, so callers need no captured `Option` plumbing or unreachable
/// "did not run" branch of their own. `op` consumes its inputs, so
/// values used only inside the lock are moved rather than cloned.
pub(crate) fn with_task_write_locked<T>(
    rt: &Stored,
    id: &str,
    op: impl FnOnce() -> Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    with_task_locked_via(rt, id, run_under_task_write_lock, op)
}

/// [`with_task_write_locked`] under the comment write lock, for
/// an operator's comment-only update admitted under an execution claim.
pub(crate) fn with_task_comment_write_locked<T>(
    rt: &Stored,
    id: &str,
    op: impl FnOnce() -> Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    with_task_locked_via(rt, id, run_under_task_comment_write_lock, op)
}

/// Run `op` under the task lock `lock` selects, returning its value.
fn with_task_locked_via<T>(
    rt: &Stored,
    id: &str,
    lock: TaskLockFn,
    op: impl FnOnce() -> Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    let mut op = Some(op);
    let mut output = None;
    lock(rt.stores().tasks(), id, &mut || {
        if let Some(op) = op.take() {
            output = Some(op()?);
        }
        Ok(())
    })?;
    output.ok_or_else(|| OrbitError::Execution("task write lock did not run its operation".into()))
}

pub fn search_tasks_filtered(
    rt: &Stored,
    query: &str,
    tags: &[String],
) -> Result<Vec<Task>, OrbitError> {
    rt.task().search_filtered(query, tags)
}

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

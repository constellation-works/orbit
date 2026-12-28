//! `stats`: compute friction rates.

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskStatus};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::app::task;
use crate::runtime::Stored;
use crate::runtime::stored::friction::CompletedTasks;
use crate::runtime::stored::friction::TaskSnapshot;
use crate::runtime::stored::friction::completed_tasks_by_family;
use crate::runtime::stored::friction::store_for;
use crate::runtime::workspace::catalog::FederatedWorkspaceTarget;
use crate::unit::change_watch::task_change_stamps;
use crate::unit::friction::ReadOptions;

struct ScopeTaskCounts {
    tasks_done: Option<CompletedTasks>,
    period_pending: Vec<String>,
}

pub(super) fn stats(runtime: &Stored) -> Result<Value, OrbitError> {
    // One span per workspace-wide computation, so a fixture can count them.
    let _span =
        tracing::trace_span!(target: "orbit.core.friction_stats", "friction_stats").entered();
    // Rates read only status and attribution, so envelope metadata suffices.
    // Owner reads are observational. A task commit publishes the decided
    // envelope before it updates the index row, and holds that task's bundle
    // lock until deferred apply finishes. The operational metadata read waits
    // on that lock (`index writer wait`, up to two seconds) and, when the
    // wait expires with the same row still stale, scans and rebuilds the
    // workspace index. Dashboard list and stats polls hit that window on
    // every in-flight commit. A worker still reads through its owner.
    if runtime.task().held_by_owner() {
        let tasks = task::list_task_metadata(runtime)?;
        return store_for(runtime)?.stats(&tasks);
    }
    let Some(cache) = runtime.friction_task_cache() else {
        let tasks = task::observe_task_metadata(runtime)?;
        return store_for(runtime)?.stats(&tasks);
    };

    let tasks_done = {
        let mut cache = cache.lock().map_err(|error| {
            OrbitError::Execution(format!("friction task cache mutex poisoned: {error}"))
        })?;
        // Sample before reading metadata: a concurrent index commit forces the
        // following request to refresh, even if it overlaps this read.
        let raw_stamps = task_change_stamps(runtime)?;
        if let Some(snapshot) = cache
            .as_ref()
            .filter(|snapshot| Arc::ptr_eq(&snapshot.raw_stamps, &raw_stamps))
        {
            Arc::clone(&snapshot.tasks_done_by_family)
        } else {
            let mut stamps: Vec<_> = raw_stamps
                .iter()
                .filter(|stamp| matches!(stamp.status, TaskStatus::Done | TaskStatus::Archived))
                .cloned()
                .collect();
            stamps.sort_unstable_by(|a, b| a.id.cmp(&b.id));
            if let Some(snapshot) = cache.as_mut().filter(|snapshot| snapshot.stamps == stamps) {
                snapshot.raw_stamps = raw_stamps;
                Arc::clone(&snapshot.tasks_done_by_family)
            } else {
                let _load = tracing::trace_span!(
                    target: "orbit.core.friction_task_metadata",
                    "friction_task_metadata_load"
                )
                .entered();
                let (tasks, complete) = match cache.as_ref() {
                    None => (
                        task::observe_task_metadata(runtime)?
                            .into_iter()
                            .filter(|task| {
                                matches!(task.status, TaskStatus::Done | TaskStatus::Archived)
                            })
                            .collect(),
                        true,
                    ),
                    Some(previous) => {
                        let old: BTreeMap<_, _> = previous
                            .stamps
                            .iter()
                            .map(|stamp| (&stamp.id, stamp))
                            .collect();
                        let current: BTreeMap<_, _> =
                            stamps.iter().map(|stamp| (&stamp.id, stamp)).collect();
                        let changed: BTreeSet<String> = stamps
                            .iter()
                            .filter(|stamp| old.get(&stamp.id).copied() != Some(*stamp))
                            .map(|stamp| stamp.id.clone())
                            .collect();
                        let updated = task::observe_task_metadata_for_ids(runtime, &changed)?;
                        // An in-flight bundle may be absent. Do not remember that
                        // incomplete read under the new stamp; retry next time.
                        if updated.len() != changed.len() {
                            (
                                task::observe_task_metadata(runtime)?
                                    .into_iter()
                                    .filter(|task| {
                                        matches!(
                                            task.status,
                                            TaskStatus::Done | TaskStatus::Archived
                                        )
                                    })
                                    .collect(),
                                false,
                            )
                        } else {
                            let mut tasks: Vec<_> = previous
                                .tasks
                                .iter()
                                .filter(|task| {
                                    current.contains_key(&task.id) && !changed.contains(&task.id)
                                })
                                .cloned()
                                .collect();
                            tasks.extend(updated);
                            (tasks, true)
                        }
                    }
                };
                let tasks_done_by_family = Arc::new(completed_tasks_by_family(&tasks));
                let tasks = Arc::new(tasks);
                if complete {
                    *cache = Some(TaskSnapshot {
                        raw_stamps,
                        stamps,
                        tasks,
                        tasks_done_by_family: Arc::clone(&tasks_done_by_family),
                    });
                }
                tasks_done_by_family
            }
        }
    };
    store_for(runtime)?.stats_with_family_counts(&tasks_done)
}

/// A filtered report read uses the same origin predicate as the page.
pub(super) fn requested(
    core: &crate::Core,
    input: &orbit_common::governance::operation::OperationInput,
    hub_granted: bool,
) -> Result<Value, OrbitError> {
    use crate::runtime::stored::friction::{current_month, render_stats};
    use orbit_store::contract::{FrictionListFilter, FrictionReadFilter};

    let runtime = core.stored()?;
    let options = ReadOptions::parse(input)?;
    let (from, to) = super::list::date_bounds(input)?;
    if !options.uses_hub_query() && from.is_none() && to.is_none() {
        return stats(runtime);
    }
    let scope = options.resolve(runtime, hub_granted)?;
    let partitions = scope.partitions();
    let (month_start, next_month_start) = current_month()?;
    let counts = runtime.sqlite_store()?.read()?.friction().visible_counts(
        &partitions,
        &FrictionReadFilter {
            page: FrictionListFilter {
                from,
                to,
                ..Default::default()
            },
            applicable_workspace_id: scope.applies_to.clone(),
            ..Default::default()
        },
        month_start,
        next_month_start,
    )?;
    let mut notes = Vec::new();
    if let Some(note) = scope.coverage_note() {
        // Counts over an unimported partition are not a complete zero.
        notes.push(note);
    }
    let tasks_done = if options.applies_to.is_some() {
        None
    } else {
        let ScopeTaskCounts {
            tasks_done,
            period_pending,
        } = completed_tasks_by_family_in_scope(runtime, scope.origins, from, to)?;
        if !period_pending.is_empty() {
            notes.push(format!(
                "incomplete period coverage: task history in {} has a pending commit awaiting \
                 recovery; an ordinary task read in that workspace settles it",
                period_pending.join(", ")
            ));
        }
        tasks_done
    };
    let mut stats = render_stats(counts, tasks_done.as_ref());
    if !notes.is_empty() {
        stats["notes"] = serde_json::json!(notes);
    }
    Ok(stats)
}

fn completed_tasks_by_family_in_scope(
    runtime: &crate::runtime::Stored,
    origins: BTreeMap<String, Option<FederatedWorkspaceTarget>>,
    from: Option<chrono::DateTime<chrono::Utc>>,
    to: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<ScopeTaskCounts, OrbitError> {
    let own = runtime.base().workspace_id()?;
    let mut counts = CompletedTasks::default();
    let mut period_pending = Vec::new();
    for (id, target) in origins {
        let label = target.as_ref().map_or_else(
            || runtime.base().workspace_label(),
            |target| target.name.clone(),
        );
        let owner = origin_runtime(runtime, &own, &id, target.as_ref())?;
        let owner = owner.as_ref().unwrap_or(runtime);
        let tasks_access = owner.task();
        let tasks = if tasks_access.held_by_owner() {
            tasks_access.metadata()?
        } else if !tasks_access.reads_visible() {
            Vec::new()
        } else {
            owner
                .stores()
                .tasks()
                .observe_task_candidates(
                    &orbit_store::contract::TaskListFilter::default(),
                    usize::MAX,
                )?
                .items
                .into_iter()
                .map(task::metadata_task)
                .collect()
        };
        let (tasks, undated) = if from.is_some() || to.is_some() {
            match completed_tasks_in_period(owner, tasks, from, to)? {
                Some(dated) => dated,
                None => {
                    period_pending.push(label);
                    continue;
                }
            }
        } else {
            (tasks, 0)
        };
        counts.merge(CompletedTasks {
            no_completion_date: undated,
            ..completed_tasks_by_family(&tasks)
        });
    }
    Ok(ScopeTaskCounts {
        tasks_done: period_pending.is_empty().then_some(counts),
        period_pending,
    })
}

fn origin_runtime(
    runtime: &crate::runtime::Stored,
    own: &str,
    id: &str,
    target: Option<&FederatedWorkspaceTarget>,
) -> Result<Option<Stored>, OrbitError> {
    if id == own {
        return Ok(None);
    }
    let catalog = runtime.workspace_catalog().ok_or_else(|| {
        OrbitError::WorkspaceError("shared friction scope requires a workspace registry".into())
    })?;
    let target = target.ok_or_else(|| {
        OrbitError::WorkspaceError("shared friction scope lost its registered origin".into())
    })?;
    Ok(Some(catalog.open_observational(target)?))
}

/// The completed tasks whose latest completion falls in the period, and how
/// many completed tasks could fall in it but record no completion to date them
/// by. `None` when a pending commit hides some history.
fn completed_tasks_in_period(
    owner: &crate::runtime::Stored,
    tasks: Vec<Task>,
    from: Option<chrono::DateTime<chrono::Utc>>,
    to: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<Option<(Vec<Task>, u64)>, OrbitError> {
    let candidates: Vec<Task> = tasks
        .into_iter()
        .filter(|task| {
            matches!(task.status, TaskStatus::Done | TaskStatus::Archived)
                && from.is_none_or(|from| task.updated_at >= from)
        })
        .collect();
    let ids: Vec<String> = candidates.iter().map(|task| task.id.clone()).collect();
    match owner.task().observe_histories(&ids)? {
        orbit_store::contract::ObservedTaskHistories::Pending => Ok(None),
        orbit_store::contract::ObservedTaskHistories::Settled(histories) => {
            let mut dated = Vec::new();
            let mut undated = 0;
            for (task, history) in candidates.into_iter().zip(histories) {
                let done_at = history
                    .and_then(|history| task::latest_status_entry_at(&history, TaskStatus::Done));
                match done_at {
                    Some(at) => {
                        if from.is_none_or(|from| at >= from) && to.is_none_or(|to| at <= to) {
                            dated.push(task);
                        }
                    }
                    // A task filed after the period cannot have completed in it.
                    None => undated += u64::from(to.is_none_or(|to| task.created_at <= to)),
                }
            }
            Ok(Some((dated, undated)))
        }
    }
}

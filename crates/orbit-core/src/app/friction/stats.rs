//! `stats`: compute friction rates.

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskStatus};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::OrbitRuntime;
use crate::app::task;
use crate::application::change_watch::TaskChangeStamp;

pub(crate) struct TaskSnapshot {
    raw_stamps: Arc<Vec<TaskChangeStamp>>,
    stamps: Vec<TaskChangeStamp>,
    tasks: Arc<Vec<Task>>,
    tasks_done_by_family: Arc<BTreeMap<String, u64>>,
}

pub(super) fn stats(runtime: &OrbitRuntime) -> Result<Value, OrbitError> {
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
    if runtime.stored().task().held_by_owner() {
        let tasks = task::list_task_metadata(runtime)?;
        return crate::runtime::stored::friction::store_for(runtime)?.stats(&tasks);
    }
    if !runtime.cache_friction_tasks {
        let tasks = task::observe_task_metadata(runtime)?;
        return crate::runtime::stored::friction::store_for(runtime)?.stats(&tasks);
    }

    let tasks_done = {
        let mut cache = runtime.friction_tasks.lock().map_err(|error| {
            OrbitError::Execution(format!("friction task cache mutex poisoned: {error}"))
        })?;
        // Sample before reading metadata: a concurrent index commit forces the
        // following request to refresh, even if it overlaps this read.
        let raw_stamps = runtime.task_change_stamps()?;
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
                let tasks_done_by_family = Arc::new(
                    crate::runtime::stored::friction::completed_tasks_by_family(&tasks),
                );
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
    crate::runtime::stored::friction::store_for(runtime)?.stats_with_family_counts(&tasks_done)
}

/// A filtered report read uses the same origin predicate as the page.
pub(super) fn requested(
    core: &crate::Core,
    input: &orbit_common::governance::operation::OperationInput,
    hub_granted: bool,
) -> Result<Value, OrbitError> {
    use crate::runtime::stored::friction::{current_month, render_stats};
    use orbit_store::contract::{FrictionListFilter, FrictionReadFilter};

    let runtime = core.runtime();
    let options = crate::unit::friction::ReadOptions::parse(input)?;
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
    let coverage = scope.coverage_note();
    let tasks_done = if options.applies_to.is_some() {
        None
    } else {
        let own = runtime.workspace_id()?;
        let mut counts = BTreeMap::new();
        for (id, target) in scope.origins {
            let owner = if id == own {
                None
            } else {
                let catalog = runtime.workspace_catalog().ok_or_else(|| {
                    OrbitError::WorkspaceError(
                        "shared friction scope requires a workspace registry".into(),
                    )
                })?;
                let target = target.ok_or_else(|| {
                    OrbitError::WorkspaceError(
                        "shared friction scope lost its registered origin".into(),
                    )
                })?;
                Some(OrbitRuntime::from_kernel(
                    catalog.open_observational(&target)?,
                ))
            };
            let owner = owner.as_ref().unwrap_or(runtime);
            let mut tasks = if owner.stored().task().held_by_owner() {
                task::list_task_metadata(owner)?
            } else {
                task::observe_task_metadata(owner)?
            };
            if from.is_some() || to.is_some() {
                let mut dated = Vec::new();
                for task in tasks {
                    if !matches!(task.status, TaskStatus::Done | TaskStatus::Archived)
                        || from.is_some_and(|from| task.updated_at < from)
                    {
                        continue;
                    }
                    let history = task::get_task_history(owner, &task.id)?;
                    if task::latest_status_entry_at(&history, TaskStatus::Done).is_some_and(|at| {
                        from.is_none_or(|from| at >= from) && to.is_none_or(|to| at <= to)
                    }) {
                        dated.push(task);
                    }
                }
                tasks = dated;
            }
            for (family, done) in
                crate::runtime::stored::friction::completed_tasks_by_family(&tasks)
            {
                *counts.entry(family).or_default() += done;
            }
        }
        Some(counts)
    };
    let mut stats = render_stats(counts, tasks_done.as_ref());
    if let Some(note) = coverage {
        // Counts over an unimported partition are not a complete zero.
        stats["notes"] = serde_json::json!([note]);
    }
    Ok(stats)
}

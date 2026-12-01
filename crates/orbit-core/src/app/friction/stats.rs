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
    stamps: Vec<TaskChangeStamp>,
    tasks: Arc<Vec<Task>>,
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
    let tasks = if runtime.stored().task().held_by_owner() {
        Arc::new(task::list_task_metadata(runtime)?)
    } else if !runtime.cache_friction_tasks {
        Arc::new(task::observe_task_metadata(runtime)?)
    } else {
        let mut cache = runtime.friction_tasks.lock().map_err(|error| {
            OrbitError::Execution(format!("friction task cache mutex poisoned: {error}"))
        })?;
        // Sample before reading metadata: a concurrent index commit forces the
        // following request to refresh, even if it overlaps this read.
        let mut stamps: Vec<_> = runtime
            .task_change_stamps()?
            .iter()
            .filter(|stamp| matches!(stamp.status, TaskStatus::Done | TaskStatus::Archived))
            .cloned()
            .collect();
        stamps.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        if let Some(snapshot) = cache.as_ref().filter(|snapshot| snapshot.stamps == stamps) {
            Arc::clone(&snapshot.tasks)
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
                                    matches!(task.status, TaskStatus::Done | TaskStatus::Archived)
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
            let tasks = Arc::new(tasks);
            if complete {
                *cache = Some(TaskSnapshot {
                    stamps,
                    tasks: Arc::clone(&tasks),
                });
            }
            tasks
        }
    };
    crate::runtime::stored::friction::store_for(runtime)?.stats(&tasks)
}

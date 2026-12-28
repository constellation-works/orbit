//! `held_ready`: a `backlog` task that only its `no-drain` tag keeps out of
//! a drain. The item judges the tag alone, through the predicates automatic
//! admission applies, so it and `orbit run readiness` agree on why the task
//! waits.

use chrono::{DateTime, Duration, Utc};
use orbit_common::governance::attention::cursor;
use orbit_types::task::{
    TaskHistoryEntry, TaskReferenceIndex, TaskStatus, task_dependencies_ready_with_index,
    unmet_task_dependencies_with_index,
};
use orbit_types::tool::{AttentionItem, AttentionKind, AttentionNext};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::subject::Subject;
use crate::app::task;
use crate::unit::admission::{
    human_crew_exclusion, no_drain_exclusion, scheduled_exclusion_from_history,
};

/// How long a task must have been ready but for its tag before it is an
/// item. Fixed, like every attention threshold: a session that files a task
/// for itself and starts it within the hour never sees one.
const HELD_READY_AFTER_HOURS: i64 = 2;

/// The item's reason when the tag carries no hold record.
const NO_HOLD_REASON: &str = "tagged no-drain with no hold recorded";

/// The dependency projection admission reads, loaded once per query from
/// the observational status index.
pub(super) struct DependencyReadiness {
    status_by_id: BTreeMap<String, TaskStatus>,
    reference_index: TaskReferenceIndex,
}

impl DependencyReadiness {
    pub(super) fn new(status_by_id: BTreeMap<String, TaskStatus>) -> Self {
        let reference_index = TaskReferenceIndex::from_status_index(&status_by_id);
        Self {
            status_by_id,
            reference_index,
        }
    }

    /// Whether every dependency of `task` is ready, as admission reads it.
    pub(super) fn ready(&self, task: &orbit_types::task::Task) -> bool {
        task_dependencies_ready_with_index(task, &self.status_by_id, &self.reference_index)
    }

    /// The dependencies of `task` that are not ready, by id.
    pub(super) fn unmet(&self, task: &orbit_types::task::Task) -> Vec<String> {
        unmet_task_dependencies_with_index(task, &self.status_by_id, &self.reference_index)
            .into_iter()
            .map(|dependency| dependency.id)
            .collect()
    }
}

/// The `held_ready` item and its fingerprint state, when one exists.
pub(super) fn held_ready_item(
    subject: &Subject<'_>,
    history: &[TaskHistoryEntry],
    dependencies: &DependencyReadiness,
) -> Option<(AttentionItem, Value)> {
    let task = subject.task;
    let runtime = subject.runtime;
    let hold = task.hold.as_ref();
    if task.status != TaskStatus::Backlog
        || no_drain_exclusion(task, hold).is_none()
        || !dependencies.ready(task)
        || human_crew_exclusion(runtime.host(), task).is_some()
        || scheduled_exclusion_from_history(task, history).is_some()
    {
        return None;
    }
    let since = ready_since(subject, history);
    if subject.now - since < Duration::hours(HELD_READY_AFTER_HOURS) {
        return None;
    }
    let reason = hold.map_or_else(
        || NO_HOLD_REASON.to_string(),
        |hold| format!("{}; until {}", hold.reason, hold.until),
    );
    let item = subject.item(
        AttentionKind::HeldReady,
        since,
        &reason,
        json!({"task_hold": hold, "ready_since": since}),
        held_ready_next(subject, hold.is_some()),
    );
    let state = json!({
        "hold_recorded": hold.is_some(),
        "set_at": hold.map(|hold| hold.set_at),
        "hold_digest": hold.map(|hold| {
            cursor::attention_digest(json!([hold.reason, hold.until]).to_string().as_bytes())
        }),
    });
    Some((item, state))
}

/// When the task became ready but for its tag: the latest of its move to
/// `backlog`, its last dependency becoming `done`, its `not_before` and its
/// hold's `set_at`. A dependency whose record this owner cannot read (an
/// archived or foreign task) contributes no time.
pub(super) fn ready_since(subject: &Subject<'_>, history: &[TaskHistoryEntry]) -> DateTime<Utc> {
    let task = subject.task;
    let entered_backlog = history
        .iter()
        .rev()
        .find(|entry| entry.to_status == Some(TaskStatus::Backlog))
        .map_or(task.created_at, |entry| entry.at);
    let dependency_done = task
        .dependencies()
        .iter()
        .filter_map(|id| {
            task::observe_listed_task_row(subject.runtime.stored(), id)
                .ok()
                .flatten()
        })
        .filter_map(|row| {
            row.history
                .iter()
                .rev()
                .find(|entry| {
                    entry
                        .to_status
                        .is_some_and(TaskStatus::satisfies_dependency)
                })
                .map(|entry| entry.at)
        })
        .max();
    [
        Some(entered_backlog),
        dependency_done,
        task.not_before.filter(|at| *at <= subject.now),
        task.hold.as_ref().map(|hold| hold.set_at),
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or(entered_backlog)
}

fn held_ready_next(subject: &Subject<'_>, recorded: bool) -> AttentionNext {
    let workspace = &subject.workspace.id;
    let id = &subject.task.id;
    let mut also = vec![
        AttentionNext {
            summary: "Run the task once; the hold stays".into(),
            tool: Some("orbit.workflow".into()),
            input: Some(json!({"action": "ship", "task_ids": [id], "workspace": workspace})),
            command: format!("orbit --workspace '{workspace}' run ship {id}"),
            needs: Vec::new(),
            also: Vec::new(),
        },
        subject.show_next(),
    ];
    if !recorded {
        also.push(AttentionNext {
            summary: "Record why the task is held and what releases it".into(),
            tool: Some("orbit.task.update".into()),
            input: Some(json!({"id": id, "workspace": workspace})),
            command: format!(
                "orbit --workspace '{workspace}' task update {id} \
                 --hold-reason '<reason>' --hold-until '<until>'"
            ),
            needs: vec!["hold.reason".into(), "hold.until".into()],
            also: Vec::new(),
        });
    }
    AttentionNext {
        summary: "Release the hold so a drain can admit the task".into(),
        tool: Some("orbit.task.update".into()),
        input: Some(json!({"id": id, "workspace": workspace, "hold": {}})),
        command: format!("orbit --workspace '{workspace}' task update {id} --release-hold"),
        needs: Vec::new(),
        also,
    }
}

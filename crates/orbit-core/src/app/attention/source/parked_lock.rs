//! `parked_lock`: a task parked in `review` or tagged `no-drain` that holds
//! footprint locks which keep an otherwise eligible `backlog` task out of a
//! drain. Admission already skips the blocked task as `conflict_deferred`;
//! nothing names the holder, so a drain can sit idle for hours behind a
//! review nobody is looking at. One item per holder lists what it blocks.
//!
//! The holder and the overlap are judged through the predicates admission
//! applies (`active_task_lock_holders`, `task_lock_overlaps`), so the item and
//! `orbit run readiness` agree on what blocks what.

use chrono::{DateTime, Duration, Utc};
use orbit_types::task::{NO_DRAIN_TAG, Task, TaskHistoryEntry, TaskStatus};
use orbit_types::tool::{AttentionItem, AttentionKind, AttentionNext};
use serde_json::json;
use std::collections::BTreeMap;

use super::held_ready::DependencyReadiness;
use super::{AttentionCandidates, AttentionSourceContext, Subject, item};
use crate::app::task;
use crate::runtime::stored::locks::{
    active_task_lock_holders, lock_holder_index, task_lock_overlaps,
};
use crate::unit::admission::human_crew_exclusion;

const KIND: AttentionKind = AttentionKind::ParkedLock;

/// How long a holder must have been parked before it is an item. Fixed, like
/// every attention threshold: an ordinary review that lands within the
/// hour never shows one.
const PARKED_LOCK_AFTER: Duration = Duration::hours(2);

/// The most blocked task ids `detail` lists; `blocked_count` has the total.
const BLOCKED_LISTED: usize = 20;

pub(super) fn read_parked_locks(
    context: &AttentionSourceContext<'_>,
    tasks: &[Task],
    result: &mut AttentionCandidates,
) {
    let AttentionSourceContext {
        runtime,
        workspace,
        host,
        filter,
        now,
    } = *context;
    let started = std::time::Instant::now();
    let mut degrade = |message: String| {
        result.degraded.push(item::workspace_degraded(
            workspace,
            KIND.as_str(),
            "source_unavailable",
            message,
        ));
    };
    let workspace_root = runtime.base().paths().repo_root.as_path();
    let unlocked = runtime.base().unlocked_context_paths();
    let lock_modes = runtime.base().footprint_lock_modes();
    // Only a parked task can be an item, so only its surface is expanded;
    // with none parked the listing costs nothing more.
    let holders = active_task_lock_holders(
        tasks.iter().filter(|task| is_parked(task)),
        workspace_root,
        unlocked,
    );
    if holders.is_empty() {
        return;
    }
    let holder_index = lock_holder_index(&holders);
    let dependencies = match task::observe_dependency_status_index(runtime.stored(), tasks) {
        Ok(index) => DependencyReadiness::new(index),
        Err(error) => {
            degrade(error.to_string());
            return;
        }
    };
    // The tasks each holder keeps out, in id order.
    let mut blocked_by: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for candidate in tasks.iter().filter(|task| {
        task.status == TaskStatus::Backlog
            && !task.tags.iter().any(|tag| tag == NO_DRAIN_TAG)
            && task.not_before.is_none_or(|at| at <= now)
            && dependencies.ready(task)
            && human_crew_exclusion(runtime.host(), task).is_none()
    }) {
        let mut holders_of_candidate = task_lock_overlaps(
            candidate,
            &holder_index,
            workspace_root,
            unlocked,
            lock_modes,
        )
        .into_iter()
        .map(|overlap| overlap.locking_task_id)
        .collect::<Vec<_>>();
        holders_of_candidate.sort();
        holders_of_candidate.dedup();
        for holder in holders_of_candidate {
            blocked_by
                .entry(holder)
                .or_default()
                .push(candidate.id.clone());
        }
    }
    let blocking = tasks
        .iter()
        .filter(|task| {
            blocked_by.contains_key(&task.id)
                && is_parked(task)
                && filter.matches_task(Some(&item::attention_task(task)), Some(&task.id))
        })
        .collect::<Vec<_>>();
    for metadata in blocking {
        let row = match task::observe_listed_task_row(runtime.stored(), &metadata.id) {
            Ok(Some(row)) => row,
            Ok(None) => {
                degrade(format!("{}: current task row unavailable", metadata.id));
                continue;
            }
            Err(error) => {
                degrade(format!("{}: {error}", metadata.id));
                continue;
            }
        };
        // The listing decided cheaply; the whole record judges again.
        if !is_parked(&row.task) {
            continue;
        }
        let since = parked_since(&row.task, &row.history);
        if now - since < PARKED_LOCK_AFTER {
            continue;
        }
        let subject = Subject {
            runtime,
            task: &row.task,
            workspace,
            host,
            now,
        };
        let blocked = blocked_by.remove(&metadata.id).unwrap_or_default();
        result
            .items
            .push(parked_lock_item(&subject, since, &blocked));
    }
    result
        .timings
        .insert(KIND.as_str().into(), started.elapsed().as_micros());
}

/// A task that holds locks without a person or drain moving it: waiting in
/// `review`, or `in-progress` under a `no-drain` tag, which no drain admits
/// or supervises.
fn is_parked(task: &Task) -> bool {
    match task.status {
        TaskStatus::Review => true,
        TaskStatus::InProgress => task.tags.iter().any(|tag| tag == NO_DRAIN_TAG),
        _ => false,
    }
}

/// When the holder entered the status it holds the lock in.
fn parked_since(task: &Task, history: &[TaskHistoryEntry]) -> DateTime<Utc> {
    history
        .iter()
        .rev()
        .find(|entry| entry.to_status == Some(task.status))
        .map_or(task.created_at, |entry| entry.at)
}

fn parked_lock_item(
    subject: &Subject<'_>,
    since: DateTime<Utc>,
    blocked: &[String],
) -> AttentionItem {
    let task = subject.task;
    let no_drain = task.tags.iter().any(|tag| tag == NO_DRAIN_TAG);
    let parked_as = match (task.status, no_drain) {
        (TaskStatus::Review, true) => "review, no-drain",
        (TaskStatus::Review, false) => "review",
        _ => "in-progress, no-drain",
    };
    let listed = blocked.iter().take(BLOCKED_LISTED).collect::<Vec<_>>();
    let reason = format!(
        "Holds footprint locks while parked in {parked_as}, keeping {} eligible task(s) out of \
         every drain: {}",
        blocked.len(),
        listed
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let detail = json!({
        "parked_as": parked_as,
        "status": task.status,
        "parked_since": since,
        "blocked": listed,
        "blocked_count": blocked.len(),
    });
    let item = subject.item(
        KIND,
        since,
        &reason,
        detail,
        parked_lock_next(subject, task.status),
    );
    let state = json!({"status": task.status, "parked_as": parked_as, "blocked": blocked});
    item::finalize_attention_item(item, state, None, subject, false)
}

/// The holder's owner decides: finish its review, return it to the backlog,
/// or drop the lock. Attention writes none of it.
fn parked_lock_next(subject: &Subject<'_>, status: TaskStatus) -> AttentionNext {
    let mut next = subject.show_next();
    next.summary = if status == TaskStatus::Review {
        "Inspect the holder; finish its review or send it back so its locks release".into()
    } else {
        "Inspect the holder; finish it or send it back so its locks release".into()
    };
    next.also = vec![AttentionNext {
        summary: "See why the blocked tasks wait".into(),
        tool: None,
        input: None,
        command: format!("orbit --workspace '{}' run readiness", subject.workspace.id),
        needs: Vec::new(),
        also: Vec::new(),
    }];
    next
}

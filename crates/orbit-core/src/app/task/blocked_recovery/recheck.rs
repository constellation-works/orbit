//! The deterministic recheck: settle a blocked task with no agent when the
//! world already fixed what blocked it, and record why.
//!
//! One pass reads every blocked task and settles one that meets any of:
//!
//! - **external merge**: its delivery pull request merged outside Orbit, so
//!   the task follows the merge to `done` (the settlement `orbit task
//!   settle-merged` makes);
//! - **checks green**: the run that blocked the task recorded the failing
//!   required checks of the pull request's current head as inherited from the
//!   base (`pr_auto_fix_base_red`, `ci_base_suspect`) and the pull request's
//!   required checks all pass now, so the task returns to
//!   `backlog` and its next run continues the publication. Counted in the
//!   shared requeue bound; an operator-only task is left alone;
//! - **infrastructure cleared**: the block was a missing provider launcher or
//!   transient infrastructure whose probe now passes (the requeue `orbit task
//!   recheck-blocked --confirm` makes).
//!
//! Every settlement appends a [`BLOCKED_TASK_RECHECKED_EVENT`] history entry
//! naming the kind and why. A task that settles leaves `blocked`, so its open
//! decision request reads superseded. The pass makes no judgment call: a task
//! it cannot settle is left for final recovery.

use orbit_common::OrbitError;
use orbit_store::contract::TaskRow;
use orbit_types::task::{TaskComment, TaskHistoryEntry, TaskStatus};
use serde::Serialize;

use crate::app::port::TaskAutomation;
use crate::app::task;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::TaskAutomationPort;
use crate::app::task::TaskRecordUpdateParams as StoreTaskUpdateParams;
use crate::app::task::TaskRecords;
use crate::app::task::final_recovery::mechanical_bound;
use crate::app::task::final_recovery::{
    FINAL_RECOVERY_REQUEUED_EVENT, base_red_block_episode, base_red_owner, operator_only_requeue,
};
use crate::app::task::settle_externally_merged_task;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

/// History event a recheck settlement appends, naming its kind and why.
const BLOCKED_TASK_RECHECKED_EVENT: &str = "blocked_task_rechecked";

/// Why a blocked task was settled without an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecheckKind {
    /// Its delivery pull request merged outside Orbit.
    ExternalMerge,
    /// Its failing required checks pass now.
    ChecksGreen,
    /// Its infrastructure block cleared.
    InfraCleared,
    /// A newer delivery automation attempt replaced this task.
    SupersededAutomationAttempt,
}

impl RecheckKind {
    /// Stable token for the kind.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExternalMerge => "external_merge",
            Self::ChecksGreen => "checks_green",
            Self::InfraCleared => "infra_cleared",
            Self::SupersededAutomationAttempt => "superseded_automation_attempt",
        }
    }
}

/// One blocked task the recheck settled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockedRecheckSettlement {
    /// The settled task.
    pub task_id: String,
    /// What settled it.
    pub kind: RecheckKind,
    /// The evidence, as the history entry records it.
    pub why: String,
}

/// Settle every blocked task whose block cleared by itself, without an
/// agent. Stands down off the coordination owner, like every task write.
#[cfg(feature = "test-support")]
pub fn recheck_blocked_tasks(rt: &Run) -> Result<Vec<BlockedRecheckSettlement>, OrbitError> {
    Ok(recheck_blocked_tasks_with_rows(rt)?.0)
}

/// `recheck_blocked_tasks` returning the blocked rows it read when no task
/// settled, so a caller that also inspects blocked episodes reuses them
/// without reading again.
pub(super) fn recheck_blocked_tasks_with_rows(
    rt: &Run,
) -> Result<(Vec<BlockedRecheckSettlement>, Option<Vec<TaskRow>>), OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let mut settled = Vec::new();
    // Read once for every check below. Each settlement reads its task again
    // under the write lock before it writes.
    let mut blocked = rt.stored().task().blocked_rows()?;
    for row in &blocked {
        let task = &row.task;
        if task.tags.iter().any(|tag| tag.starts_with("auto-task:")) {
            let reason = TaskAutomation(rt).superseded_delivery_attempt(&task.id);
            let result = reason.and_then(|reason| match reason {
                Some(why) => settle_superseded_attempt(rt.stored(), task, why),
                None => Ok(None),
            });
            match result {
                Ok(Some(settlement)) => {
                    settled.push(settlement);
                    continue;
                }
                Ok(None) => {}
                Err(error) => {
                    warn_left_blocked(&task.id, "delivery supersession", &error);
                    continue;
                }
            }
        }
        match settle_external_merge_of(rt, &task.id) {
            Ok(Some(settlement)) => {
                settled.push(settlement);
                continue;
            }
            Ok(None) => {}
            Err(error) => warn_left_blocked(&task.id, "external merge", &error),
        }
        match settle_green_checks_of(rt.host(), row) {
            Ok(Some(settlement)) => settled.push(settlement),
            Ok(None) => {}
            Err(error) => warn_left_blocked(&task.id, "checks green", &error),
        }
    }
    blocked.retain(|row| settled.iter().all(|done| done.task_id != row.task.id));
    // Infrastructure blocks: the requeues write their own cleared note;
    // the recheck adds its uniform entry.
    let mut cleared = Vec::new();
    match task::requeue_cleared_infra_blocks_among(rt.stored(), &blocked) {
        Ok(tasks) => cleared.extend(tasks.into_iter().map(|task| {
            let why = format!(
                "the provider launcher `{}` for `{}` resolves again",
                task.program, task.provider
            );
            (task.task_id, why)
        })),
        Err(error) => warn_left_blocked("*", "infrastructure", &error),
    }
    match task::requeue_cleared_transient_infra_blocks_among(rt, &blocked) {
        Ok(tasks) => cleared.extend(tasks.into_iter().map(|task| {
            let why = format!(
                "transient infrastructure ({}) cleared: its probe passes",
                task.class.as_str()
            );
            (task.task_id, why)
        })),
        Err(error) => warn_left_blocked("*", "transient infrastructure", &error),
    }
    for (task_id, why) in cleared {
        record_recheck(rt.stored(), &task_id, RecheckKind::InfraCleared, &why, None)?;
        settled.push(BlockedRecheckSettlement {
            task_id,
            kind: RecheckKind::InfraCleared,
            why,
        });
    }
    let rows = settled.is_empty().then_some(blocked);
    Ok((settled, rows))
}

fn settle_superseded_attempt(
    rt: &Stored,
    task: &orbit_types::task::Task,
    why: String,
) -> Result<Option<BlockedRecheckSettlement>, OrbitError> {
    let kind = RecheckKind::SupersededAutomationAttempt;
    let mut settled = false;
    rt.stores()
        .tasks()
        .with_task_write_lock(&task.id, &mut || {
            let current = task::get_task(rt, &task.id)?;
            if current.status != TaskStatus::Blocked || current.updated_at != task.updated_at {
                return Ok(());
            }
            rt.stores().task_records().update(&task.id, StoreTaskUpdateParams {
            actor: SYSTEM_ACTOR_LABEL.to_string(),
            status: Some(TaskStatus::Archived),
            status_note: Some(format!("blocked-task recheck: {why}")),
            append_history: vec![recheck_entry(kind, &why)],
            append_comments: vec![TaskComment {
                actor: None, at: chrono::Utc::now(), by: SYSTEM_ACTOR_LABEL.to_string(),
                message: format!(
                    "blocked_task_recheck kind={}\nwhy: {why}\nThe superseded task was archived.",
                    kind.as_str()
                ),
                operation_id: None,
            }],
            expected_status: Some(vec![TaskStatus::Blocked]),
            ..Default::default()
        })?;
            settled = true;
            Ok(())
        })?;
    Ok(settled.then(|| BlockedRecheckSettlement {
        task_id: task.id.clone(),
        kind,
        why,
    }))
}

fn settle_external_merge_of(
    rt: &Run,
    task_id: &str,
) -> Result<Option<BlockedRecheckSettlement>, OrbitError> {
    // A task that cannot settle is refused with its reason; that is the
    // common case and says nothing about the block.
    let Ok(settlement) = settle_externally_merged_task(rt, task_id) else {
        return Ok(None);
    };
    let why = format!(
        "its delivery pull request #{} merged into {} as {} outside Orbit",
        settlement.pr_number, settlement.base_branch, settlement.merge_commit
    );
    record_recheck(rt.stored(), task_id, RecheckKind::ExternalMerge, &why, None)?;
    Ok(Some(BlockedRecheckSettlement {
        task_id: task_id.to_string(),
        kind: RecheckKind::ExternalMerge,
        why,
    }))
}

fn settle_green_checks_of(
    rt: &Host,
    row: &TaskRow,
) -> Result<Option<BlockedRecheckSettlement>, OrbitError> {
    let task = &row.task;
    let task_id = task.id.as_str();
    let Some(number) = task
        .github_pr_number()
        .and_then(|number| number.parse::<u64>().ok())
    else {
        return Ok(None);
    };
    // Cheap gate before any forge read: a run failure that recorded a
    // base-red failure must have blocked this episode.
    let Some(episode) = base_red_block_episode(&row.history) else {
        return Ok(None);
    };
    if operator_only_requeue(rt.stored(), task).is_some() {
        return Ok(None);
    }
    if mechanical_bound(rt.stored(), task, "recheck").is_err() {
        return Ok(None);
    }
    let forge = rt.task_pr_forge();
    let Some(blockers) = forge.pull_request_blockers(&rt.base().paths().repo_root, number)? else {
        return Ok(None);
    };
    if blockers.conflicting
        || !blockers.failed_required_checks.is_empty()
        || !blockers.pending_required_checks.is_empty()
        || blockers.passed_required_checks.is_empty()
    {
        return Ok(None);
    }
    // Only a block this very failure caused: base-red evidence for the
    // pull request's current head, recorded by the run that blocked the
    // task. Any other block is final recovery's or an operator's to clear.
    if base_red_owner(episode, &blockers.head_sha).is_none() {
        return Ok(None);
    }
    let why = format!(
        "the required checks that failed as inherited from the base ({}) pass on head {} of \
         pull request #{number}",
        blockers.passed_required_checks.join(", "),
        blockers.head_sha
    );
    let mut settled = false;
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(task_id, &mut || {
            let current = task::get_task(rt.stored(), task_id)?;
            if current.status != TaskStatus::Blocked || current.updated_at != task.updated_at {
                return Ok(());
            }
            let now = chrono::Utc::now();
            let append_comments = vec![TaskComment {
                actor: None,
                at: now,
                by: SYSTEM_ACTOR_LABEL.to_string(),
                message: format!(
                    "blocked_task_recheck kind=checks_green\nwhy: {why}\nThe task \
                         returns to backlog; its next run continues the publication."
                ),
                operation_id: None,
            }];
            rt.stored().stores().task_records().update(
                task_id,
                StoreTaskUpdateParams {
                    actor: SYSTEM_ACTOR_LABEL.to_string(),
                    status: Some(TaskStatus::Backlog),
                    status_event: Some(FINAL_RECOVERY_REQUEUED_EVENT.to_string()),
                    status_note: Some(format!("blocked-task recheck: {why}")),
                    append_history: vec![recheck_entry(RecheckKind::ChecksGreen, &why)],
                    append_comments,
                    expected_status: Some(vec![TaskStatus::Blocked]),
                    ..Default::default()
                },
            )?;
            settled = true;
            Ok(())
        })?;
    Ok(settled.then(|| BlockedRecheckSettlement {
        task_id: task_id.to_string(),
        kind: RecheckKind::ChecksGreen,
        why,
    }))
}

/// Append the recheck entry (and nothing else) to a task a settlement
/// already moved.
fn record_recheck(
    rt: &Stored,
    task_id: &str,
    kind: RecheckKind,
    why: &str,
    comment: Option<TaskComment>,
) -> Result<(), OrbitError> {
    let append_comments = comment.into_iter().collect();
    rt.stores().task_records().update(
        task_id,
        StoreTaskUpdateParams {
            actor: SYSTEM_ACTOR_LABEL.to_string(),
            append_history: vec![recheck_entry(kind, why)],
            append_comments,
            ..Default::default()
        },
    )?;
    Ok(())
}

fn recheck_entry(kind: RecheckKind, why: &str) -> TaskHistoryEntry {
    TaskHistoryEntry::new(
        chrono::Utc::now(),
        SYSTEM_ACTOR_LABEL,
        BLOCKED_TASK_RECHECKED_EVENT,
    )
    .with_note(Some(format!("kind={} why={why}", kind.as_str())))
}

fn warn_left_blocked(task_id: &str, check: &str, error: &OrbitError) {
    tracing::warn!(
        target: "orbit.core.blocked_recovery",
        task_id = %task_id,
        "the {check} recheck left a blocked task in place: {error}"
    );
}

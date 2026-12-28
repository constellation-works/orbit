//! Blocks caused by Orbit's own transient infrastructure, and their requeue.
//!
//! Final recovery classifies a deterministic step that lost only to a busy
//! lock or a locked store without an agent (see
//! [`orbit_types::workflow::TransientInfrastructure`]) and records the block
//! it applies with a [`TRANSIENT_INFRA_BLOCKED_EVENT`]. Such a task is
//! *transient-infra blocked* while that record names its current run, the
//! run's escalation is still its latest final-recovery decision, and nobody
//! but Orbit's own automation changed its status since.
//!
//! The cleared-infra requeue (`orbit task recheck-blocked --confirm`, and
//! the owner's clock tick) returns such a task to the backlog through the
//! same records an operator requeue writes, so the next run resumes the
//! candidate its failure handoff published. It acts only when:
//!
//! - the task's run has conclusively stopped, so its failure handoff has
//!   settled (final recovery blocks the task before the handoff publishes);
//! - nobody but Orbit's automation commented on or wrote to the task since
//!   the block: a human's attributed call stands;
//! - no earlier attempt on this block found that the publication does not
//!   authenticate ([`TRANSIENT_INFRA_REQUEUE_REFUSED_EVENT`]), so such a
//!   publication costs one forge round trip, not one per tick. An attempt
//!   that failed on a transient error instead (the remote, the forge, the
//!   store; [`TRANSIENT_INFRA_REQUEUE_DEFERRED_EVENT`]) is retried no sooner
//!   than `DEFERRAL_BACKOFF_MINUTES` later, at most
//!   `MAX_DEFERRALS` times;
//! - the probe passes: the task store takes an immediate write transaction
//!   now, and the task's own write lock is then free. The probe cannot take
//!   the lock that actually timed out, which may have been another file
//!   lock or a remote owner's; it shows only that the task's own
//!   coordination is usable again.
//!
//! The publication is authenticated before the task write lock is taken,
//! since that asks the remote and the forge; under the lock only the block's
//! identity and the task's last write are re-checked.
//!
//! Each publication (or, unpublished, each task) takes at most
//! [`MAX_TRANSIENT_INFRA_REQUEUES`] such requeues; after that the block stays
//! for an operator, so a condition that keeps recurring cannot loop.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_store::contract::TaskRow;
use orbit_types::task::{RecordedFinalRecovery, Task, TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    MAX_TRANSIENT_INFRA_REQUEUES, TRANSIENT_INFRA_REQUEUE_DEFERRED_EVENT,
    TRANSIENT_INFRA_REQUEUE_REFUSED_EVENT, TRANSIENT_INFRA_REQUEUED_EVENT, TransientInfraBlock,
    TransientInfraRequeue, TransientInfrastructure,
};

use super::TaskRecordUpdateParams as StoreTaskUpdateParams;
use super::helpers::{self, SYSTEM_ACTOR_LABEL, is_automation_actor};
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::CandidateRequeue;
use crate::app::task::INFRA_BLOCK_CLEARED_EVENT;
use crate::app::task::{TaskPublicationPort, TaskRecords};
use crate::runtime::Run;
use crate::runtime::Stored;

/// Transient authentication errors one block may take before it waits for an
/// operator.
const MAX_DEFERRALS: usize = 5;

/// Minutes the cleared-infra requeue waits after a transient authentication
/// error before it tries the same block again.
const DEFERRAL_BACKOFF_MINUTES: i64 = 10;

// One authentication error the next cleared-infra requeue records instead of
// calling the forge. The real refusal is a remote round trip; this only
// supplies the error text the deferral persists.
#[cfg(test)]
thread_local! {
    pub(super) static PRESERVATION_FAULT: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// A blocked task whose block is transient Orbit infrastructure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransientInfraBlockedTask {
    pub task_id: String,
    pub title: String,
    /// When the block was classified; identifies it, so a requeue can
    /// confirm it is still the one it scanned.
    pub blocked_at: DateTime<Utc>,
    pub run_id: String,
    pub failed_step_id: String,
    pub class: TransientInfrastructure,
    /// The pull request the run's failure handoff published, if any.
    pub pull_request: Option<String>,
    /// Requeues this publication already took for transient infrastructure.
    pub requeues: usize,
    /// The bound is spent: only an operator requeues it now.
    pub exhausted: bool,
    /// Whether the probe passed when the task was classified.
    pub cleared: bool,
    /// Why the cleared-infra requeue leaves this block alone even once the
    /// probe passes: the run has not stopped, a human acted after the block,
    /// or an earlier attempt could not authenticate the publication.
    pub held: Option<String>,
}

/// Blocked tasks in this workspace whose block is transient
/// infrastructure, each with whether its probe passes now.
pub fn transient_infra_blocked_tasks(
    rt: &Run,
) -> Result<Vec<TransientInfraBlockedTask>, OrbitError> {
    let blocked = task::list_tasks_filtered(
        rt.stored(),
        Some(TaskStatus::Blocked),
        None,
        None,
        None,
        None,
        None,
    )?;
    let mut found = Vec::new();
    for task in blocked {
        if let Some(block) = transient_infra_block_of(rt, &task.id)? {
            found.push(block);
        }
    }
    Ok(found)
}

fn transient_infra_block_of(
    rt: &Run,
    task_id: &str,
) -> Result<Option<TransientInfraBlockedTask>, OrbitError> {
    let task = task::get_task(rt.stored(), task_id)?;
    let Some(run_id) = task.job_run_id.clone() else {
        return Ok(None);
    };
    if task.status != TaskStatus::Blocked {
        return Ok(None);
    }
    let history = task::get_task_history(rt.stored(), task_id)?;
    let Some((index, entry, block)) = history.iter().enumerate().rev().find_map(|(i, e)| {
        if e.by != SYSTEM_ACTOR_LABEL {
            return None;
        }
        TransientInfraBlock::from_entry(e)
            .filter(|block| block.schema_version == 1 && block.run_id == run_id)
            .map(|block| (i, e, block))
    }) else {
        return Ok(None);
    };
    if !untouched_since(&history[index + 1..])
        || !matches!(
            helpers::authoritative_recovery_outcome(&history, &run_id),
            Some(RecordedFinalRecovery::Escalated { .. })
        )
    {
        return Ok(None);
    }
    let held = match task::unsettled_run(rt, &task)? {
        Some(reason) => Some(reason),
        None => block_hold(rt.stored(), &task, entry.at, &history[index + 1..])?,
    };
    let pull_request = task::handoff_receipt(rt, &task)?.map(|receipt| receipt.pull_request);
    let requeues = history
        .iter()
        .filter(|e| e.by == SYSTEM_ACTOR_LABEL)
        .filter_map(TransientInfraRequeue::from_entry)
        .filter(|requeue| requeue.pull_request == pull_request)
        .count();
    Ok(Some(TransientInfraBlockedTask {
        task_id: task.id.clone(),
        title: task.title.clone(),
        blocked_at: entry.at,
        run_id,
        failed_step_id: block.failed_step_id,
        class: block.class,
        pull_request,
        requeues,
        exhausted: requeues >= MAX_TRANSIENT_INFRA_REQUEUES,
        cleared: transient_infrastructure_clear_for(rt.stored(), block.class),
        held,
    }))
}

/// Why a human's or an earlier attempt's word stands over this block:
/// a write or comment after it by someone other than Orbit's automation,
/// or a recorded refusal to authenticate its publication.
fn block_hold(
    rt: &Stored,
    task: &Task,
    blocked_at: DateTime<Utc>,
    after: &[TaskHistoryEntry],
) -> Result<Option<String>, OrbitError> {
    if let Some(refused) = after.iter().rev().find(|entry| {
        entry.event == TRANSIENT_INFRA_REQUEUE_REFUSED_EVENT && entry.by == SYSTEM_ACTOR_LABEL
    }) {
        return Ok(Some(format!(
            "an automatic requeue could not authenticate the publication: {}",
            refused.note.as_deref().unwrap_or("no reason recorded")
        )));
    }
    let deferrals = after
        .iter()
        .filter(|entry| {
            entry.event == TRANSIENT_INFRA_REQUEUE_DEFERRED_EVENT && entry.by == SYSTEM_ACTOR_LABEL
        })
        .collect::<Vec<_>>();
    if let Some(last) = deferrals.last() {
        let note = last.note.as_deref().unwrap_or("no reason recorded");
        if deferrals.len() >= MAX_DEFERRALS {
            return Ok(Some(format!(
                "authenticating the publication failed {} times on transient errors; last: \
                 {note}",
                deferrals.len()
            )));
        }
        if Utc::now() - last.at < chrono::Duration::minutes(DEFERRAL_BACKOFF_MINUTES) {
            return Ok(Some(format!(
                "retrying after a transient error at {}: {note}",
                last.at.to_rfc3339()
            )));
        }
    }
    let comments = task::get_task_comments(rt, &task.id)?;
    let human = after
        .iter()
        .map(|entry| entry.by.as_str())
        .chain(
            comments
                .iter()
                .filter(|comment| comment.at > blocked_at)
                .map(|comment| comment.by.as_str()),
        )
        .find(|by| !is_automation_actor(by));
    Ok(human.map(|by| format!("{by} acted on the task after the block; their call stands")))
}

/// The probe for `class`: the task store takes an immediate write
/// transaction now, and for a host-configuration block the misplaced
/// table is also gone. A requeue then also has to take the task's
/// write lock.
fn transient_infrastructure_clear_for(rt: &Stored, class: TransientInfrastructure) -> bool {
    if !rt
        .sqlite_store()
        .and_then(|store| store.write(|_| Ok(())))
        .is_ok()
    {
        return false;
    }
    // A host-configuration block clears only when the misplaced table is
    // gone from this host's global config; a writable store alone would
    // requeue onto the same refusal.
    if class == TransientInfrastructure::HostConfiguration {
        let path = rt.base().global_root().join("config.toml");
        return matches!(
            orbit_config::misplaced_global_plugin_enablement(&path),
            Ok(None)
        );
    }
    true
}

/// Return every transient-infra blocked task whose probe passes, whose
/// bound is not spent and that nothing holds to the backlog, onto its
/// published candidate. A task whose lock is still held, or that changed
/// since the scan, is left blocked; one whose publication no longer
/// authenticates is left blocked with that refusal recorded.
///
/// Stands down off the coordination owner, like every task write.
pub fn requeue_cleared_transient_infra_blocks(
    rt: &Run,
) -> Result<Vec<TransientInfraBlockedTask>, OrbitError> {
    requeue_scanned_transient_infra_blocks(rt, transient_infra_blocked_tasks(rt)?)
}

/// [`requeue_cleared_transient_infra_blocks`] over blocked `rows` the pass
/// already read. Only a task whose history records a transient-infrastructure
/// block is read again.
pub(crate) fn requeue_cleared_transient_infra_blocks_among(
    rt: &Run,
    rows: &[TaskRow],
) -> Result<Vec<TransientInfraBlockedTask>, OrbitError> {
    let mut scanned = Vec::new();
    for row in rows {
        if row
            .history
            .iter()
            .any(|entry| TransientInfraBlock::from_entry(entry).is_some())
            && let Some(block) = transient_infra_block_of(rt, &row.task.id)?
        {
            scanned.push(block);
        }
    }
    requeue_scanned_transient_infra_blocks(rt, scanned)
}

fn requeue_scanned_transient_infra_blocks(
    rt: &Run,
    blocks: Vec<TransientInfraBlockedTask>,
) -> Result<Vec<TransientInfraBlockedTask>, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let mut requeued = Vec::new();
    for scanned in blocks {
        if !scanned.cleared || scanned.exhausted || scanned.held.is_some() {
            continue;
        }
        match requeue_transient_infra_block(rt, &scanned) {
            Ok(cleared) => requeued.extend(cleared),
            Err(error) => tracing::warn!(
                target: "orbit.core.transient_infra",
                task_id = %scanned.task_id,
                error = %error,
                "left a transient-infrastructure block in place"
            ),
        }
    }
    Ok(requeued)
}

fn requeue_transient_infra_block(
    rt: &Run,
    scanned: &TransientInfraBlockedTask,
) -> Result<Option<TransientInfraBlockedTask>, OrbitError> {
    let task = task::get_task(rt.stored(), &scanned.task_id)?;
    // Authenticate first, outside the lock: it asks the remote and forge.
    let preserved = match &scanned.pull_request {
        Some(_) => match failure_handoff_for_requeue(rt, &task) {
            Ok((entry, _)) => Some(entry),
            // Only the authentication's own refusal is final; a remote,
            // forge or store error says nothing about the publication.
            Err(error) if error.job_validation_message().is_some() => {
                refuse_transient_infra_requeue(rt, scanned, &error.to_string())?;
                return Ok(None);
            }
            Err(error) => {
                record_transient_infra_attempt(
                    rt,
                    scanned,
                    TRANSIENT_INFRA_REQUEUE_DEFERRED_EVENT,
                    &error.to_string(),
                )?;
                return Ok(None);
            }
        },
        None if task::run_published_through_pipeline(rt, &task)? => {
            refuse_transient_infra_requeue(
                rt,
                scanned,
                "the run published through its own pipeline steps with no failure-handoff \
                 receipt to authenticate",
            )?;
            return Ok(None);
        }
        None if TaskJob(rt).unbound_publication(&task)? => {
            refuse_transient_infra_requeue(
                rt,
                scanned,
                "a pull request or preserved candidate is on record that no failure-handoff \
                 receipt binds",
            )?;
            return Ok(None);
        }
        None => None,
    };
    let mut cleared = None;
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(&scanned.task_id, &mut || {
            let Some(current) = transient_infra_block_of(rt, &scanned.task_id)? else {
                return Ok(());
            };
            if current.blocked_at != scanned.blocked_at
                || current.pull_request != scanned.pull_request
                || !current.cleared
                || current.exhausted
                || current.held.is_some()
                || task::get_task(rt.stored(), &current.task_id)?.updated_at != task.updated_at
            {
                return Ok(());
            }
            let requeue = TransientInfraRequeue {
                schema_version: 1,
                run_id: current.run_id.clone(),
                class: current.class,
                pull_request: current.pull_request.clone(),
            };
            let note = serde_json::to_string(&requeue)
                .map_err(|error| OrbitError::Execution(format!("encode infra requeue: {error}")))?;
            task::write_candidate_requeue(
                rt.stored(),
                &task,
                CandidateRequeue {
                    actor: SYSTEM_ACTOR_LABEL.to_string(),
                    status_event: INFRA_BLOCK_CLEARED_EVENT,
                    status_note: format!(
                        "transient infrastructure ({}) cleared: the probe passed, so the \
                         block recorded at {} (run_id={}) no longer reproduces; requeue {} \
                         of {}",
                        current.class.as_str(),
                        current.blocked_at.to_rfc3339(),
                        current.run_id,
                        current.requeues + 1,
                        MAX_TRANSIENT_INFRA_REQUEUES,
                    ),
                    decision: "infra_requeue",
                    comment: None,
                    preserved: preserved.clone(),
                    history: vec![
                        TaskHistoryEntry::new(
                            Utc::now(),
                            SYSTEM_ACTOR_LABEL,
                            TRANSIENT_INFRA_REQUEUED_EVENT,
                        )
                        .with_note(Some(note))
                        .with_decision(Some(TaskDecision::TransientInfraRequeue(requeue))),
                    ],
                },
            )?;
            cleared = Some(current);
            Ok(())
        })?;
    Ok(cleared)
}

/// Record, once, that the cleared-infra requeue found `scanned`'s
/// publication does not authenticate, so later ticks leave it to an
/// operator.
fn refuse_transient_infra_requeue(
    rt: &Run,
    scanned: &TransientInfraBlockedTask,
    reason: &str,
) -> Result<(), OrbitError> {
    record_transient_infra_attempt(rt, scanned, TRANSIENT_INFRA_REQUEUE_REFUSED_EVENT, reason)
}

/// The failure-handoff preservation record, or the test fault standing in
/// for an unreadable forge response.
fn failure_handoff_for_requeue(
    rt: &Run,
    task: &orbit_types::task::Task,
) -> Result<
    (
        orbit_types::task::TaskHistoryEntry,
        orbit_types::workflow::SourceRepairBinding,
    ),
    OrbitError,
> {
    #[cfg(test)]
    if let Some(message) = PRESERVATION_FAULT.with(|fault| fault.borrow_mut().take()) {
        return Err(OrbitError::Execution(message));
    }
    TaskJob(rt).failure_handoff_preservation(task)
}

/// Append `event` (a refusal or a deferral) to `scanned`'s block, while
/// it is still the block that was scanned and nothing holds it.
fn record_transient_infra_attempt(
    rt: &Run,
    scanned: &TransientInfraBlockedTask,
    event: &'static str,
    reason: &str,
) -> Result<(), OrbitError> {
    // Sibling writers (`requeue_task_as_operator`, `resolves_history_entry`)
    // redact error text before it becomes a durable note. Forge and git
    // errors can carry a remote URL with credentials.
    let reason = redact_all(reason.trim());
    tracing::warn!(
        target: "orbit.core.transient_infra",
        task_id = %scanned.task_id,
        event,
        reason,
        "a transient-infrastructure block's publication was not authenticated"
    );
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(&scanned.task_id, &mut || {
            let Some(current) = transient_infra_block_of(rt, &scanned.task_id)? else {
                return Ok(());
            };
            if current.blocked_at != scanned.blocked_at || current.held.is_some() {
                return Ok(());
            }
            rt.stored().stores().task_records().update(
                &scanned.task_id,
                StoreTaskUpdateParams {
                    actor: SYSTEM_ACTOR_LABEL.to_string(),
                    append_history: vec![
                        TaskHistoryEntry::new(Utc::now(), SYSTEM_ACTOR_LABEL, event.to_string())
                            .with_note(Some(format!("run_id={}: {reason}", scanned.run_id))),
                    ],
                    expected_status: Some(vec![TaskStatus::Blocked]),
                    ..Default::default()
                },
            )?;
            Ok(())
        })
}

/// Nobody but Orbit's automation moved the task since the block, and it
/// never left `blocked`.
fn untouched_since(after: &[TaskHistoryEntry]) -> bool {
    after.iter().all(|entry| {
        entry.to_status.is_none()
            || (entry.by == SYSTEM_ACTOR_LABEL && entry.to_status == Some(TaskStatus::Blocked))
    })
}

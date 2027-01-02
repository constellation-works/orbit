//! The operator and resident requeue entry points, their admission and the requeue write.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_store::contract::KeptClaimCandidate;
use orbit_types::task::{
    CANDIDATE_DISCARDED_EVENT, FINAL_RECOVERY_DECIDED_EVENT, RecordedFinalRecovery, Task,
    TaskComment, TaskDecision, TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::{
    HeldCandidate, SourceRepairBinding, UPGRADE_READMISSION_EXHAUSTED_EVENT,
    UPGRADE_READMISSION_RESET_EVENT, UpgradeReadmissionEpisode,
};
use serde_json::{Value, json};

use super::authentication::authenticate_operator_requeue;
use super::candidate::{
    guard_uncommitted_requeue, handoff_receipt, held_candidate_requeue, kept_claim_requeue,
    refused_pr_candidate_requeue, stopped_run_kept_this_candidate, task_has_discardable_candidate,
};
use super::{
    CandidateRequeue, DISCARDED_SUFFIX, HandoffReceipt, OPERATOR_REQUEUE_LABEL,
    OPERATOR_REQUEUED_EVENT, RESIDENT_REQUEUE_LABEL, RefusedPrCandidate,
};
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::TaskRecordUpdateParams as StoreTaskUpdateParams;
use crate::app::task::live_local_run_owning;
use crate::app::task::{TaskRecords, TaskRunReadPort};
use crate::runtime::Run;
use crate::runtime::Stored;

/// Whether an explicit operator requeue resumes a preserved candidate or
/// discards a stopped candidate so the next run implements fresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatorRequeueDisposition {
    /// Requeue a blocked task onto its published, held or kept candidate, or
    /// fresh when none is recorded.
    Resume,
    /// Discard a stopped candidate on any open task (or requeue a blocked task
    /// even without one), close undelivered Orbit pull requests, and implement
    /// fresh.
    DiscardCandidate,
}

impl OperatorRequeueDisposition {
    /// Map the public `discard_candidate` flag onto a requeue disposition.
    pub fn from_discard_candidate(discard_candidate: bool) -> Self {
        if discard_candidate {
            Self::DiscardCandidate
        } else {
            Self::Resume
        }
    }
}

/// What a requeue resumes with, as [`ResumeSource::read`] chose it.
enum ResumeSource {
    /// The operator discards any candidate, so none is read.
    Discard,
    /// A published pull request that authenticated.
    Published {
        /// The preservation record to append, unless it is already on file.
        preserved: Option<Box<TaskHistoryEntry>>,
        binding: Box<SourceRepairBinding>,
        /// Whether a failure handoff's receipt named the pull request, rather
        /// than the run's own pipeline.
        failure_handoff: bool,
    },
    /// A pushed branch whose `[BLOCKED]` pull request creation was refused.
    RefusedPr(RefusedPrCandidate),
    /// A candidate the stopped run held.
    Held {
        held: HeldCandidate,
        owner_local: bool,
    },
    /// The latest candidate a claim of the task kept.
    Claim {
        kept: Box<KeptClaimCandidate>,
        owner_local: bool,
    },
    /// No candidate is recorded.
    Fresh,
}

impl ResumeSource {
    /// Read what `task` resumes: the published pull request, the refused pull
    /// request's branch, the held candidate, then the kept claim. Each is read
    /// only when the earlier ones found nothing.
    fn read(
        rt: &Run,
        task: &Task,
        discard: bool,
        receipt: Option<&HandoffReceipt>,
    ) -> Result<Self, OrbitError> {
        if discard {
            return Ok(Self::Discard);
        }
        if let Some((preserved, binding)) = authenticate_operator_requeue(rt, task, receipt)? {
            return Ok(Self::Published {
                preserved: preserved.map(Box::new),
                binding: Box::new(binding),
                failure_handoff: receipt.is_some(),
            });
        }
        if let Some(candidate) = refused_pr_candidate_requeue(rt, task)? {
            return Ok(Self::RefusedPr(candidate));
        }
        let local = rt.stored().automation_machine_identity();
        if let Some(held) = held_candidate_requeue(rt.stored(), task)? {
            // Admission offers a held candidate on any host when it reached a
            // durable ref, and on its holding host otherwise.
            let owner_local = held.durable_ref.is_some() || held.machine_id.as_deref() == local;
            return Ok(Self::Held { held, owner_local });
        }
        if let Some(kept) = kept_claim_requeue(rt.stored(), task)? {
            // Owner-local setup follows the task's last binding. A foreign
            // binding reads the latest kept claim; a local binding can fall
            // back only to the candidate kept from that same local leaf. Claim
            // admission can still offer an older candidate after a
            // candidate-less local attempt.
            let owner_local = task.job_run_id.is_some()
                && (kept.candidate.durable() || local == Some(kept.machine_id.as_str()))
                && (task
                    .job_run_machine
                    .as_ref()
                    .is_some_and(|origin| Some(origin.machine_id.as_str()) != local)
                    || (local == Some(kept.machine_id.as_str())
                        && task.job_run_id == kept.candidate.source_run_id));
            return Ok(Self::Claim {
                kept: Box::new(kept),
                owner_local,
            });
        }
        Ok(Self::Fresh)
    }

    /// Whether the next owner-local run implements fresh without a discard, so
    /// the stopped run's uncommitted work has to be guarded.
    fn fresh_local(&self) -> bool {
        match self {
            Self::Fresh => true,
            Self::Held { owner_local, .. } | Self::Claim { owner_local, .. } => !owner_local,
            Self::Discard | Self::Published { .. } | Self::RefusedPr(_) => false,
        }
    }

    /// The run that pushed a refused pull request's branch, which no receipt
    /// names.
    fn refused_run_id(&self) -> Option<String> {
        match self {
            Self::RefusedPr(candidate) => Some(candidate.run_id.clone()),
            Self::Discard
            | Self::Published { .. }
            | Self::Held { .. }
            | Self::Claim { .. }
            | Self::Fresh => None,
        }
    }

    /// The status note, preservation record and further history the requeue of
    /// `task` writes.
    fn records(
        &self,
        task: &Task,
        actor: &str,
        now: DateTime<Utc>,
        reason: &str,
    ) -> (String, Option<TaskHistoryEntry>, Vec<TaskHistoryEntry>) {
        let mut preserved_entry = None;
        let mut history = Vec::new();
        let note = match self {
            Self::Discard => {
                let discarded = match task.job_run_id.as_deref() {
                    Some(run_id) => format!(
                        "discarded the candidate run `{run_id}` published; the next run implements fresh"
                    ),
                    None => "discarded any preserved candidate; the next run implements fresh"
                        .to_string(),
                };
                history.push(
                    TaskHistoryEntry::new(now, actor, CANDIDATE_DISCARDED_EVENT)
                        .with_note(Some(discarded)),
                );
                format!("requeued to implement fresh: {reason}")
            }
            Self::Published {
                preserved, binding, ..
            } => {
                preserved_entry = preserved.as_deref().cloned();
                format!(
                    "requeued onto the published candidate (pull request #{}, head {}): {reason}",
                    binding.pull_request, binding.head_sha
                )
            }
            Self::RefusedPr(candidate) => format!(
                "requeued onto the preserved candidate (head {} on {}): {reason}",
                candidate.head_sha, candidate.branch
            ),
            Self::Held { held, .. } => format!(
                "requeued onto the candidate its stopped run held (head {} on {}): {reason}",
                held.head_sha, held.branch
            ),
            Self::Claim { kept, owner_local } => {
                // Run ids are unique only per machine, so the note names the
                // stopped run as the keeper only when both agree. A later
                // candidate-less claim, or a colliding id on another machine,
                // is not that run.
                let whose = if stopped_run_kept_this_candidate(task, kept) {
                    "its claim kept"
                } else {
                    "an earlier claim kept"
                };
                let route = if *owner_local {
                    "requeued onto"
                } else {
                    "requeued for claimed continuation of"
                };
                format!(
                    "{route} the candidate {whose} (head {} on {}): {reason}",
                    kept.candidate.head_sha, kept.candidate.branch
                )
            }
            Self::Fresh => format!("requeued: {reason}"),
        };
        (note, preserved_entry, history)
    }

    /// The candidate the requeue reports as resumed.
    fn resumes(&self) -> Option<Value> {
        match self {
            Self::Discard | Self::Fresh => None,
            Self::Published {
                binding,
                failure_handoff,
                ..
            } => {
                let mut entry = json!({
                    // The receipt is the `[BLOCKED]` PR; without one the run's
                    // own pipeline published the PR its failure handoff kept.
                    "source": if *failure_handoff { "failure_handoff" } else { "pipeline" },
                    "pull_request": binding.pull_request,
                    "branch": binding.branch,
                    "head_sha": binding.head_sha,
                });
                if let Some(candidate_head_sha) = &binding.candidate_head_sha {
                    entry["candidate_head_sha"] = json!(candidate_head_sha);
                }
                if let Some(candidate_ref) = &binding.candidate_ref {
                    entry["candidate_ref"] = json!(candidate_ref);
                }
                Some(entry)
            }
            Self::RefusedPr(candidate) => Some(json!({
                "source": "failure_handoff",
                "pull_request": null,
                "branch": candidate.branch,
                "head_sha": candidate.head_sha,
            })),
            Self::Held { held, owner_local } => Some(json!({
                "source": "held",
                "pull_request": null,
                "branch": held.branch,
                "head_sha": held.head_sha,
                "durable_ref": held.durable_ref,
                "machine_id": held.machine_id,
                "source_run_id": held.run_id,
                "owner_local": owner_local,
                "host_local": held.durable_ref.is_none(),
            })),
            Self::Claim { kept, owner_local } => Some(json!({
                "source": "claim",
                "pull_request": kept.candidate.pull_request,
                "branch": kept.candidate.branch,
                "head_sha": kept.candidate.head_sha,
                "durable_ref": kept.candidate.durable_ref,
                "machine_id": kept.machine_id,
                "source_run_id": kept.candidate.source_run_id,
                "owner_local": owner_local,
                "host_local": !kept.candidate.durable(),
            })),
        }
    }

    /// What the next run does, in a sentence for the caller.
    fn next_step(&self) -> String {
        match self {
            Self::Discard => "The next run implements fresh.".to_string(),
            Self::Published { .. } => {
                "The next run adopts this candidate and pull request without \
                                       re-implementing, then validates it and lands it through the \
                                       normal gates. Any fresh independent review follows the next \
                                       run's selected review policy, which may be off."
                    .to_string()
            }
            Self::RefusedPr(candidate) => format!(
                "The next run continues the preserved candidate on branch `{}` at {} \
                 (blocked pull request creation was refused) without re-implementing, then \
                 validates it and lands it through the normal gates. Any fresh independent \
                 review follows the next run's selected review policy, which may be off.",
                candidate.branch, candidate.head_sha,
            ),
            Self::Held { held, owner_local } => {
                if held.durable_ref.is_some() {
                    "The next run, claimed or local, continues the candidate its stopped \
                     run held instead of implementing fresh, then validates it and lands it \
                     through the normal gates. Any fresh independent review follows the next \
                     run's selected review policy, which may be off."
                        .to_string()
                } else if *owner_local {
                    "The next run on this host continues the candidate its stopped run \
                     held instead of implementing fresh, then validates it and lands it \
                     through the normal gates. Any fresh independent review follows the next \
                     run's selected review policy, which may be off."
                        .to_string()
                } else {
                    format!(
                        "The candidate is only on {}: a run there continues the candidate \
                         its stopped run held instead of implementing fresh, and a run on \
                         another host implements fresh.",
                        held.machine_id
                            .as_deref()
                            .unwrap_or("the host that held it")
                    )
                }
            }
            Self::Claim {
                kept,
                owner_local: false,
            } => {
                let claimed = if kept.candidate.durable() {
                    "A claimed run continues".to_string()
                } else {
                    format!("A claimed run on {} continues", kept.machine_id)
                };
                format!(
                    "The next owner-local run implements fresh. {claimed} the candidate at {} \
                     kept from run '{}' on machine '{}', \
                     then validates it and lands it through the normal gates. Any fresh \
                     independent review follows the next run's selected review policy, which \
                     may be off.{}",
                    kept.candidate.head_sha,
                    kept.candidate.source_run_id.as_deref().unwrap_or("unknown"),
                    kept.machine_id,
                    if kept.candidate.durable() {
                        ""
                    } else {
                        " A claimed run on another host implements fresh."
                    }
                )
            }
            Self::Claim {
                kept,
                owner_local: true,
            } => {
                if kept.candidate.durable() {
                    "The next run, claimed or local, continues this candidate \
                     instead of implementing fresh, then validates it and lands it \
                     through the normal gates. Any fresh independent review follows \
                     the next run's selected review policy, which may be off."
                        .to_string()
                } else {
                    format!(
                        "The candidate is only on {}: a run there continues it instead of \
                         implementing fresh, and a run on another host implements fresh.",
                        kept.machine_id
                    )
                }
            }
            Self::Fresh => "The next run starts from the backlog; no published or kept candidate \
                            was recorded."
                .to_string(),
        }
    }
}

/// Return `task` to the backlog with `requeue`'s records, in one
/// compare-and-set write. Called under the task write lock. The run the
/// decision names is the task's current one.
pub(crate) fn write_candidate_requeue(
    rt: &Stored,
    task: &Task,
    requeue: CandidateRequeue,
) -> Result<Task, OrbitError> {
    // The `requeued` decision is what lets the next run resume the
    // preserved publication, and every reader takes the newest decision
    // for a run as its outcome. Without a preservation record nothing is
    // resumed, so the run's recorded escalation stands.
    let decided = requeue
        .preserved
        .as_ref()
        .and_then(|entry| super::preserved_source_run_id(entry).or_else(|| task.job_run_id.clone()))
        .map(|run_id| {
            TaskHistoryEntry::new(Utc::now(), SYSTEM_ACTOR_LABEL, FINAL_RECOVERY_DECIDED_EVENT)
                .with_note(Some(format!(
                    "{} (run_id={run_id}): outcome=requeued",
                    requeue.decision
                )))
                .with_decision(Some(TaskDecision::FinalRecovery {
                    run_id: run_id.clone(),
                    decision: requeue.decision.to_string(),
                    outcome: RecordedFinalRecovery::Requeued,
                    // A requeue judges no fault.
                    fault: Default::default(),
                    fault_evidence: String::new(),
                    fault_judged_by: None,
                }))
        });
    rt.stores().task_records().update(
        &task.id,
        StoreTaskUpdateParams {
            actor: requeue.actor.clone(),
            status: Some(TaskStatus::Backlog),
            status_event: Some(requeue.status_event.to_string()),
            status_note: Some(requeue.status_note.clone()),
            append_history: decided
                .clone()
                .into_iter()
                .chain(requeue.preserved.clone())
                .chain(requeue.history.clone())
                .collect(),
            append_comments: requeue.comment.clone().into_iter().collect(),
            expected_status: Some(vec![task.status]),
            ..Default::default()
        },
    )
}

/// Why `task`'s current run cannot be requeued yet, or `None` once it has
/// conclusively stopped. Final recovery blocks the task before the run's
/// failure handoff runs, so a requeue in that window would race the
/// handoff's publication and leave a pull request no record binds.
///
/// A claimed task's run is a follower's leaf, which this store may never
/// see and whose process no local probe can reach: an unsettled execution
/// claim (or one that cannot be read) counts as live, exactly as the PR
/// closure counts it. Once the claim is settled its leaf is fenced;
/// a foreign binding never reads a same-ID run from this store.
pub(crate) fn unsettled_run(rt: &Run, task: &Task) -> Result<Option<String>, OrbitError> {
    unsettled_run_with(rt, task, false)
}

pub(crate) fn unsettled_run_with(
    rt: &Run,
    task: &Task,
    observational: bool,
) -> Result<Option<String>, OrbitError> {
    if let Some(reason) = task::live_task_delivery_with(rt.stored(), task, observational) {
        return Ok(Some(format!(
            "{reason}, so a failure handoff may still publish a candidate"
        )));
    }
    // A settled claim fences a follower's leaf. A same-ID local run
    // cannot supply liveness or publication evidence for that leaf.
    if !rt.stored().task_run_is_local(task) {
        return Ok(None);
    }
    let Some(run_id) = task.job_run_id.as_deref() else {
        return Ok(None);
    };
    let Some(run) = TaskJob(rt).stored_job_run(run_id)? else {
        // Not in this store: a follower's leaf, fenced by its settled claim.
        return Ok(None);
    };
    let foreign = match (&run.executed_on, rt.stored().automation_machine_identity()) {
        (Some(origin), Some(local)) => origin.machine_id != local,
        _ => false,
    };
    if !run.state.is_terminal()
        || run.finished_at.is_none()
        || (!foreign && !TaskJob(rt).run_owner_stopped(&run))
    {
        return Ok(Some(format!(
            "run `{run_id}` has not conclusively stopped, so its failure handoff may still \
             publish a candidate"
        )));
    }
    Ok(None)
}

/// Requeue task `id` as an explicit operator decision.
///
/// Under [`OperatorRequeueDisposition::Resume`], only a blocked task is
/// eligible: the report names the candidate the task's stopped run published
/// through its failure handoff, held before stopping, or the latest candidate
/// a claim of the task kept. A later candidate-less claim does not replace it;
/// a later candidate-less owner-local binding makes only the next owner-local
/// run implement fresh. With neither candidate, the next run implements fresh.
///
/// Under [`OperatorRequeueDisposition::DiscardCandidate`], any open
/// (non-terminal) task carrying a stopped discardable candidate — or any
/// stopped blocked task even without a candidate — is returned to backlog, its
/// undelivered Orbit pull requests are closed, and the next run implements
/// fresh. Live local runs, unsettled claims, `done`/`archived` tasks, and
/// non-blocked tasks with no candidate are refused without changing history.
///
/// `actor` records a trusted caller label from a dedicated operator entry
/// point (such as the dashboard); `None` resolves the ambient operator
/// identity.
///
/// The publication is authenticated before the task write lock is taken,
/// since that asks the forge and the remote; under the lock only cheap
/// invariants are re-checked before the compare-and-set write.
pub fn requeue_task_as_operator(
    rt: &Run,
    id: &str,
    reason: &str,
    disposition: OperatorRequeueDisposition,
    actor: Option<&str>,
) -> Result<Value, OrbitError> {
    requeue_task_by(rt, id, reason, disposition, actor, OPERATOR_REQUEUE_LABEL)
}

/// A resident cycle's requeue. `agent_actor` is the trusted agent identity
/// of the cycle's run: the task's history entry and comment name it, never
/// the host's process actor, and the comment reads `resident requeue` so a
/// person's requeue stays distinguishable. Residents may only resume a
/// blocked task and never discard a candidate.
pub(crate) fn requeue_blocked_task_as_resident(
    rt: &Run,
    id: &str,
    reason: &str,
    agent_actor: &str,
) -> Result<Value, OrbitError> {
    requeue_task_by(
        rt,
        id,
        reason,
        OperatorRequeueDisposition::Resume,
        Some(agent_actor),
        RESIDENT_REQUEUE_LABEL,
    )
}

fn requeue_task_by(
    rt: &Run,
    id: &str,
    reason: &str,
    disposition: OperatorRequeueDisposition,
    actor: Option<&str>,
    comment_label: &str,
) -> Result<Value, OrbitError> {
    let reason = redact_all(reason.trim());
    if reason.is_empty() {
        return Err(OrbitError::RequeueReasonRequired);
    }
    let discard = disposition == OperatorRequeueDisposition::DiscardCandidate;
    rt.stored().ensure_coordination_task_write_permitted()?;
    let actor = match actor {
        Some(actor) => actor.to_string(),
        None => rt.base().actor().resolve_write_label(None, None)?,
    };
    let task = task::get_task(rt.stored(), id)?;
    ensure_requeueable(rt, &task, disposition)?;
    let receipt = handoff_receipt(rt, &task)?;
    let source = ResumeSource::read(rt, &task, discard, receipt.as_ref())?;
    let fresh_local = source.fresh_local();
    if fresh_local {
        guard_uncommitted_requeue(rt, &task)?;
    }
    let previous_status = task.status;
    let task = task::with_task_write_locked(rt.stored(), id, || {
        let current = task::get_task(rt.stored(), id)?;
        ensure_requeueable(rt, &current, disposition)?;
        if current.updated_at != task.updated_at || current.job_run_id != task.job_run_id {
            return Err(OrbitError::InvalidInput(format!(
                "{id} changed while its requeue was being authenticated; nothing was \
                 changed, so requeue it again"
            )));
        }
        if fresh_local {
            guard_uncommitted_requeue(rt, &current)?;
        }
        let now = Utc::now();
        let comment = TaskComment {
            actor: None,
            at: now,
            by: actor.clone(),
            message: format!(
                "{comment_label}{}: {reason}",
                if discard { DISCARDED_SUFFIX } else { "" }
            ),
            operation_id: None,
        };
        let reset = upgrade_readmission_reset(
            &current,
            &task::get_task_history(rt.stored(), id)?,
            &rt.base().paths().global_dir,
            comment_label,
            &actor,
            &reason,
        )?;
        let (status_note, preserved, mut history) = source.records(&current, &actor, now, &reason);
        history.extend(reset);
        let updated = write_candidate_requeue(
            rt.stored(),
            &current,
            CandidateRequeue {
                actor: actor.clone(),
                status_event: OPERATOR_REQUEUED_EVENT,
                status_note,
                decision: "operator_requeue",
                comment: Some(comment),
                preserved,
                history,
            },
        )?;
        Ok(updated)
    })?;
    // After the write, like every PR closure: a forge error leaves the
    // requeue standing and is reported instead. The same closure as
    // `orbit task update --status backlog --discard-candidate`.
    let discard_closure = discard.then(|| {
        if !orbit_types::workflow::PR_CLOSE_ON_TERMINAL {
            "disabled"
        } else if task::close_task_prs_after_requeue(
            rt.host(),
            previous_status,
            &task,
            Some(&reason),
            true,
            true,
        ) {
            "settled"
        } else {
            "incomplete"
        }
    });
    Ok(json!({
        "id": task.id,
        "status": task.status,
        "source_run_id": receipt
            .map(|receipt| receipt.run_id)
            .or_else(|| source.refused_run_id())
            .or(task.job_run_id.clone()),
        "resumes": source.resumes(),
        "candidate_discarded": discard,
        "discard_closure": discard_closure,
        "next_step": source.next_step(),
    }))
}

/// [ORB-32026] The audited reset a requeue of a task the upgrade readmission
/// breaker blocked writes beside its status change, starting a new episode.
/// Only an operator resets it, and only once no Orbit upgrade is pending: a
/// resident's requeue, or one while the upgrade has not settled, is refused
/// with nothing written. Any other blocked task needs no reset.
fn upgrade_readmission_reset(
    task: &Task,
    history: &[TaskHistoryEntry],
    global_dir: &std::path::Path,
    comment_label: &str,
    actor: &str,
    reason: &str,
) -> Result<Option<TaskHistoryEntry>, OrbitError> {
    if task.status != TaskStatus::Blocked {
        return Ok(None);
    }
    let exhausted = history
        .iter()
        .rev()
        .find(|entry| entry.to_status.is_some())
        .is_some_and(|entry| entry.event == UPGRADE_READMISSION_EXHAUSTED_EVENT);
    if !exhausted {
        return Ok(None);
    }
    if comment_label != OPERATOR_REQUEUE_LABEL {
        return Err(OrbitError::InvalidInput(format!(
            "{} was blocked after repeated Orbit upgrade refusals; only an operator can requeue \
             it. Nothing was changed.",
            task.id
        )));
    }
    if let Err(why) = task::upgrade_settled(global_dir) {
        return Err(OrbitError::InvalidInput(format!(
            "{} cannot be requeued yet: {why}. Nothing was changed; requeue it once the upgrade \
             settles.",
            task.id
        )));
    }
    let episode = UpgradeReadmissionEpisode::of(history);
    Ok(Some(
        TaskHistoryEntry::new(Utc::now(), actor, UPGRADE_READMISSION_RESET_EVENT).with_note(Some(
            format!(
                "new automatic readmission episode after attempts {}; no Orbit upgrade is \
                 pending: {reason}",
                episode.attempts.join(", ")
            ),
        )),
    ))
}

/// Refuse a requeue unless its status is eligible, its run has conclusively
/// stopped, and (for non-blocked discard) a discardable candidate exists.
fn ensure_requeueable(
    rt: &Run,
    task: &Task,
    disposition: OperatorRequeueDisposition,
) -> Result<(), OrbitError> {
    let discard = disposition == OperatorRequeueDisposition::DiscardCandidate;
    if task.status != TaskStatus::Blocked
        && (!discard || matches!(task.status, TaskStatus::Done | TaskStatus::Archived))
    {
        return Err(OrbitError::InvalidInput(
            if task.status == TaskStatus::Review {
                format!(
                    "only a blocked task can be requeued; {} is {}. Return it to backlog with \
                 `orbit task update {} --status backlog` (or append `--discard-candidate` to \
                 close its PR and start fresh)",
                    task.id, task.status, task.id
                )
            } else {
                format!(
                    "only a blocked task can be requeued; {} is {}",
                    task.id, task.status
                )
            },
        ));
    }
    if discard && let Some((run_id, state)) = live_local_run_owning(rt.stored(), &task.id)? {
        return Err(OrbitError::InvalidInput(format!(
            "{} cannot be requeued yet: run `{run_id}` is {state}. Nothing was changed; \
             requeue it once the run has stopped.",
            task.id
        )));
    }
    if let Some(reason) = unsettled_run(rt, task)? {
        return Err(OrbitError::InvalidInput(format!(
            "{} cannot be requeued yet: {reason}. Nothing was changed; requeue it once the \
             run has stopped.",
            task.id
        )));
    }
    if discard && task.status != TaskStatus::Blocked && !task_has_discardable_candidate(rt, task)? {
        return Err(OrbitError::InvalidInput(
            "the task has no candidate to discard".into(),
        ));
    }
    Ok(())
}

/// How a refused requeue offers to start over instead: the supported operator
/// CLI discard route, or the discard option of a blocked task's requeue, which
/// the dashboard and the CLI's `orbit task requeue` carry. `orbit.task.update`
/// MCP does not accept `discard_candidate`, which is CLI-only.
pub(super) fn operator_discard_hint(id: &str, status: TaskStatus) -> String {
    if status == TaskStatus::Blocked {
        format!(
            "discard the candidate with `orbit task update {id} --status backlog --discard-candidate` \
             on the operator CLI (orbit.task.update MCP does not accept `discard_candidate`), or \
             requeue the blocked task with the discard option (the dashboard's requeue, or \
             `orbit task requeue {id} --discard-candidate --reason '<why the candidate should be discarded>'`), \
             to close it and let the next run implement fresh"
        )
    } else {
        format!(
            "discard the candidate with `orbit task update {id} --status backlog --discard-candidate` \
             on the operator CLI (orbit.task.update MCP does not accept `discard_candidate`) to \
             close it and let the next run implement fresh"
        )
    }
}

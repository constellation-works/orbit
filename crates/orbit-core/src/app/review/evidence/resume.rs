use super::{
    CargoOwners, DecisionBinding, DecisionGate, DecisionRequestState, HeldReviewEvidenceDecision,
    HeldReviewEvidenceOutcome, OrbitError, OrbitEvent, OwnerQuestionEvidence,
    REVIEW_EVIDENCE_FINDINGS_EVENT, REVIEW_EVIDENCE_RECEIVED_EVENT, REVIEW_GATE_ARTIFACT,
    ReviewCertificate, ReviewEvidenceHold, ReviewGateHistoryNote, Run, Stored, TaskDecision,
    TaskRecordUpdateParams, TaskRecords, TaskReviewPort, TaskStatus, evidence_hold, evidence_only,
    evidence_ready, hold_is_current, task,
};
use crate::app::review::TaskPort;
#[cfg(feature = "test-support")]
use crate::app::review::fulfilment_test_support::before_findings_transition;
#[cfg(feature = "test-support")]
use crate::app::review::fulfilment_test_support::before_findings_write;

/// Called under the task write lock after an artifact update. All requirements
/// must match the held candidate and unchanged task meaning before requeueing.
/// This schedules another review; it never converts incomplete into accept.
/// A blocked owner-question hold requeues only once that decision is answered
/// and the host evidence is recorded [ORB-29978].
pub(crate) fn resume_evidence_hold(runtime: &Run, task_id: &str) -> Result<(), OrbitError> {
    let task = task::get_task(runtime.stored(), task_id)?;
    if task.status == TaskStatus::Blocked {
        // Evidence that arrives while the decision is open leaves the task
        // blocked. A dismiss, or a decision that has not been raised, does too.
        let ready = TaskReviewPort::owner_question_evidence(&TaskPort(runtime), task_id)?
            == OwnerQuestionEvidence::Ready;
        if !ready {
            return Ok(());
        }
        let history = task::get_task_history(runtime.stored(), task_id)?;
        let Some(episode) = history
            .iter()
            .rev()
            .find(|entry| entry.to_status == Some(TaskStatus::Blocked))
            .map(|entry| entry.at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true))
        else {
            return Ok(());
        };
        let mut open = false;
        let mut answered = false;
        for request in task::get_task_decision_requests(runtime, task_id)? {
            if request.gate != DecisionGate::BlockTriage {
                continue;
            }
            let DecisionBinding::BlockEpisode { episode: bound } = &request.binding else {
                continue;
            };
            if bound != &episode {
                continue;
            }
            match request.state {
                DecisionRequestState::Open => open = true,
                DecisionRequestState::Answered
                    if request
                        .resolution
                        .as_ref()
                        .is_some_and(|resolution| resolution.answer_id != "dismiss") =>
                {
                    answered = true;
                }
                DecisionRequestState::Answered
                | DecisionRequestState::Superseded
                | DecisionRequestState::Expired => {}
            }
        }
        if open || !answered {
            return Ok(());
        }
        let Some(hold) = evidence_hold(runtime.stored(), task_id)? else {
            return Ok(());
        };
        runtime.base().with_mutation(|| {
            let updated = runtime.stored().stores().task_records().update(
                task_id,
                TaskRecordUpdateParams {
                    actor: "system".into(),
                    status: Some(TaskStatus::Backlog),
                    status_event: Some(REVIEW_EVIDENCE_RECEIVED_EVENT.into()),
                    status_note: Some(ReviewGateHistoryNote::evidence_received_text(
                        &hold.run_id,
                        "queued for fresh review now that the owner decision is answered and the \
                         host evidence is recorded",
                    )),
                    status_decision: Some(TaskDecision::HeldReviewEvidence(
                        HeldReviewEvidenceDecision {
                            outcome: HeldReviewEvidenceOutcome::Received,
                            held_run_id: hold.run_id.clone(),
                        },
                    )),
                    expected_status: Some(vec![TaskStatus::Blocked]),
                    ..Default::default()
                },
            )?;
            Ok((updated, OrbitEvent::TaskUpdated { id: task_id.into() }))
        })?;
        return Ok(());
    }
    if task.status != TaskStatus::InProgress {
        return Ok(());
    }
    let Some(hold) = evidence_hold(runtime.stored(), task_id)? else {
        return Ok(());
    };
    let Some(artifact) = task::get_task_artifact(runtime.stored(), task_id, REVIEW_GATE_ARTIFACT)?
    else {
        return Ok(());
    };
    let Ok(certificate) = serde_json::from_slice::<ReviewCertificate>(&artifact.content) else {
        return Ok(());
    };
    if certificate.attempt_id != hold.attempt_id
        || certificate.final_candidate != hold.candidate
        || certificate.task_meaning_digest != hold.task_meaning_digest
        || !evidence_only(
            &certificate,
            &hold.requirements,
            &CargoOwners::at(
                &runtime.base().paths().repo_root,
                &certificate.final_candidate.tree,
            ),
        )
        || !hold_is_current(runtime.stored(), &task, &hold)?
        || !evidence_ready(runtime.stored(), task_id, &hold)?
    {
        return Ok(());
    }
    // A hold for owed checks only resumes the held review without a
    // reviewer when the same candidate is rebuilt on the same base.
    let next = if hold.requirements.iter().all(|required| {
        certificate.owed_evidence.iter().any(|owed| {
            owed.kind == required.kind
                && owed.command == required.command
                && owed.artifact == required.artifact
        })
    }) {
        "queued to settle the held review and resume delivery"
    } else {
        "queued for fresh review"
    };
    runtime.base().with_mutation(|| {
        let updated = runtime.stored().stores().task_records().update(
            task_id,
            TaskRecordUpdateParams {
                actor: "system".into(),
                status: Some(TaskStatus::Backlog),
                status_event: Some(REVIEW_EVIDENCE_RECEIVED_EVENT.into()),
                status_note: Some(ReviewGateHistoryNote::evidence_received_text(
                    &hold.run_id,
                    next,
                )),
                status_decision: Some(TaskDecision::HeldReviewEvidence(
                    HeldReviewEvidenceDecision {
                        outcome: HeldReviewEvidenceOutcome::Received,
                        held_run_id: hold.run_id.clone(),
                    },
                )),
                expected_status: Some(vec![TaskStatus::InProgress]),
                ..Default::default()
            },
        )?;
        Ok((updated, OrbitEvent::TaskUpdated { id: task_id.into() }))
    })?;
    Ok(())
}

/// [ORB-18660] Queue the held task to repair its kept candidate: an owner
/// evidence run reported `results` findings on it, already attached as
/// `review-evidence-findings.json`. Findings are a verdict on the candidate,
/// so waiting on the hold would only wait for an operator. Requeues only
/// while `hold` is still the persisted, current hold; returns whether it
/// did. The task write lock keeps that check and the transition atomic with
/// task edits and newer review decisions. The next run resumes the held
/// candidate for its implementer.
pub(crate) fn route_evidence_findings(
    runtime: &Stored,
    task_id: &str,
    hold: &ReviewEvidenceHold,
    results: usize,
) -> Result<bool, OrbitError> {
    #[cfg(feature = "test-support")]
    before_findings_transition();
    let mut requeued = false;
    runtime
        .stores()
        .tasks()
        .with_task_write_lock(task_id, &mut || {
            let task = task::get_task(runtime, task_id)?;
            if evidence_hold(runtime, task_id)?.as_ref() != Some(hold)
                || !hold_is_current(runtime, &task, hold)?
            {
                return Ok(());
            }
            runtime.base().with_mutation(|| {
                #[cfg(feature = "test-support")]
                before_findings_write();
                let updated = runtime.stores().task_records().update(
                    task_id,
                    TaskRecordUpdateParams {
                        actor: "system".into(),
                        status: Some(TaskStatus::Backlog),
                        status_event: Some(REVIEW_EVIDENCE_FINDINGS_EVENT.into()),
                        status_note: Some(ReviewGateHistoryNote::evidence_findings_text(
                            &hold.run_id,
                            &hold.candidate.commit,
                            results,
                        )),
                        status_decision: Some(TaskDecision::HeldReviewEvidence(
                            HeldReviewEvidenceDecision {
                                outcome: HeldReviewEvidenceOutcome::Findings,
                                held_run_id: hold.run_id.clone(),
                            },
                        )),
                        expected_status: Some(vec![TaskStatus::InProgress]),
                        ..Default::default()
                    },
                )?;
                Ok((updated, OrbitEvent::TaskUpdated { id: task_id.into() }))
            })?;
            requeued = true;
            Ok(())
        })?;
    Ok(requeued)
}

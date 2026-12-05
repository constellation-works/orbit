//! An operator accepts a published failure handoff without another execution.

use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::{
    ArtifactManifestFileV2, DecisionAction, DecisionAnswer, DecisionGate, DecisionOption,
    DecisionRequest, DecisionRequestState, DecisionResolution, DecisionRiskTier, ExternalRef, Task,
    TaskComment, TaskDecision, TaskHistoryEntry, TaskStatus, push_external_ref_if_missing,
};
use orbit_types::workflow::COMPLETION_HELD_EVENT;
use orbit_types::workflow::handoff::ExternalMergeSettlementEvidence;

use super::answering::decision_comment;
use crate::OrbitRuntime;
use crate::app::task;
use crate::app::task::EXTERNAL_MERGE_SETTLED_EVENT;
use crate::app::task::{PullRequestMergeAttribution, audited_forge_merge};
use crate::app::task::{TaskPublicationPort, TaskRecordUpdateParams, TaskRecords, TaskReviewPort};
use crate::runtime::task_pr_forge::PullRequestMergeOutcome;

/// The audit step an operator's handoff landing decision names; its row's run
/// is the run that published the handoff.
const HANDOFF_DECISION_MERGE_STEP: &str = "decision.handoff_land";

/// Derive the answer without changing old stored requests. Eligibility is
/// rechecked under the task lock when the human applies it.
pub(in crate::app::task) fn add_handoff_landing_answers_with(
    rt: &OrbitRuntime,
    task: &Task,
    requests: &mut [DecisionRequest],
    manifest: Option<&[ArtifactManifestFileV2]>,
    observational: bool,
) -> Result<(), OrbitError> {
    for request in requests {
        if request.gate != DecisionGate::BlockTriage {
            continue;
        }
        let accepted = request
            .resolution
            .as_ref()
            .is_some_and(|r| r.answer_id == "land");
        // Never offer a stored land option around the effective review policy.
        request.answers.retain(|answer| {
            !answer
                .option
                .as_ref()
                .is_some_and(|o| o.action == Some(DecisionAction::Land))
        });
        if !accepted && request.state != DecisionRequestState::Open {
            continue;
        }
        let Some(approval) = request
            .answers
            .iter()
            .find(|answer| {
                answer.option.as_ref().is_some_and(|option| {
                    option.action == Some(DecisionAction::Requeue) && option.rewrite.is_none()
                })
            })
            .cloned()
        else {
            continue;
        };
        if request.answers.iter().any(|answer| answer.id == "land") {
            continue;
        }
        if !accepted {
            // Landing merges a published failure handoff; without its receipt
            // there is no candidate to land, so no `land` answer is derived.
            let Some(receipt) = task::handoff_receipt(rt, task)? else {
                continue;
            };
            let review_ready = if observational {
                crate::app::port::TaskReview(rt).observe_handoff_landing_review_ready(
                    task,
                    Some(receipt.head_sha.as_str()),
                    manifest,
                )?
            } else {
                crate::app::port::TaskReview(rt).handoff_landing_review_ready(
                    task,
                    Some(receipt.head_sha.as_str()),
                    manifest,
                )?
            };
            if !review_ready {
                continue;
            }
        }
        let signoff = approval
            .option
            .as_ref()
            .map_or(approval.label.as_str(), |o| o.summary.as_str());
        request.answers.push(DecisionAnswer {
            id: "land".into(),
            label: "Approve and land".into(),
            consequence: format!(
                "{signoff}. Merge the green handoff pull request and complete the task."
            ),
            risk_tier: DecisionRiskTier::Irreversible,
            option: Some(DecisionOption {
                summary: signoff.to_string(),
                rewrite: None,
                action: Some(DecisionAction::Land),
            }),
        });
        request.risk_tier = request.risk_tier.max(DecisionRiskTier::Irreversible);
    }
    Ok(())
}

/// The caller holds the task lock. Every refusal precedes the merge;
/// completion, human sign-off and resolution then share one store write.
pub(super) fn land_handoff_decision(
    rt: &OrbitRuntime,
    request: &DecisionRequest,
    resolution: &DecisionResolution,
    answered: TaskHistoryEntry,
) -> Result<(), OrbitError> {
    if rt.actor().kind != crate::runtime::context::ActorKind::Human || rt.role().is_worker() {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::CallerNotAllowed,
            "only the operator may land a failure handoff; agent sessions cannot apply this answer",
        ));
    }
    let answer = request
        .answers
        .iter()
        .find(|answer| answer.id == resolution.answer_id)
        .ok_or_else(|| handoff_answer_refused("the landing option is not offered"))?;
    let approval = request
        .answers
        .iter()
        .find(|answer| {
            answer.option.as_ref().is_some_and(|option| {
                option.action == Some(DecisionAction::Requeue) && option.rewrite.is_none()
            })
        })
        .ok_or_else(|| handoff_answer_refused("no approval requeue option is offered"))?;
    let task = task::get_task(rt, &request.task_id)?;
    if request.gate != DecisionGate::BlockTriage || task.status != TaskStatus::Blocked {
        return Err(handoff_answer_refused(
            "the task is not blocked on a block decision",
        ));
    }
    if let Some(live) = task::unsettled_run(rt, &task)? {
        return Err(handoff_answer_refused(live));
    }
    let receipt = task::handoff_receipt(rt, &task)?
        .ok_or_else(|| handoff_answer_refused("no failure-handoff receipt binds a candidate"))?;
    if !task.spec_digest_matches(&receipt.task_spec_digest) {
        return Err(handoff_answer_refused(
            "the task specification changed after publication",
        ));
    }
    if task::get_task_history(rt, &task.id)?.iter().any(|entry| {
        entry.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT && entry.at >= request.raised_at
    }) {
        return Err(handoff_answer_refused("the candidate was discarded"));
    }
    if !crate::app::port::TaskReview(rt).handoff_landing_review_ready(
        &task,
        Some(&receipt.head_sha),
        None,
    )? {
        return Err(handoff_answer_refused(
            "required pre-landing review has not settled for this candidate; requeue it",
        ));
    }
    let number = receipt
        .pull_request
        .parse::<u64>()
        .map_err(|_| handoff_answer_refused("the receipt has no valid pull request number"))?;
    let repo = &rt.paths().repo_root;
    let forge = rt.task_pr_forge();
    let pull = forge
        .handoff_landing_pull_request(repo, number)
        .map_err(handoff_answer_refused)?
        .ok_or_else(|| {
            handoff_answer_refused(format!("pull request #{number} is closed or merged"))
        })?;
    if pull.draft {
        return Err(handoff_answer_refused(format!(
            "pull request #{number} is a draft"
        )));
    }
    let blockers = &pull.blockers;
    if blockers.head_sha != receipt.head_sha || blockers.pull.head_branch != receipt.branch {
        return Err(handoff_answer_refused(
            "the pull request head differs from the handoff candidate",
        ));
    }
    if blockers.conflicting {
        return Err(handoff_answer_refused(
            "the pull request conflicts with its base",
        ));
    }
    if !blockers.failed_required_checks.is_empty() || !blockers.pending_required_checks.is_empty() {
        return Err(handoff_answer_refused(format!(
            "required checks failed {:?} or are pending {:?}",
            blockers.failed_required_checks, blockers.pending_required_checks,
        )));
    }
    task::preflight_handoff_landing(rt, &task, &pull).map_err(handoff_answer_refused)?;
    // Reuse the publication authenticator without persisting a requeue:
    // immutable owner/task/checkpoint chain, exact PR, remote and candidate.
    crate::app::port::TaskJob(rt)
        .failure_handoff_preservation(&task)
        .map_err(handoff_answer_refused)?;
    let hold = orbit_engine::candidate_completion_hold(
        rt.env(),
        rt.completion_hold_rules(),
        &task,
        repo,
        &pull.base_branch,
        &receipt.head_sha,
        &receipt.run_id,
    )?;
    let message = orbit_engine::compose_squash_merge_message(
        rt.env(),
        repo,
        std::slice::from_ref(&task),
        rt.pr_config(),
        Some(&pull.base_branch),
        &receipt.head_sha,
        number,
    );
    let merge_commit = match audited_forge_merge(
        rt,
        forge,
        repo,
        number,
        &receipt.head_sha,
        &message,
        &PullRequestMergeAttribution {
            run_id: Some(&receipt.run_id),
            step: HANDOFF_DECISION_MERGE_STEP,
            task_id: Some(&task.id),
        },
    )? {
        PullRequestMergeOutcome::Merged { merge_commit } => merge_commit,
        PullRequestMergeOutcome::Refused { reason } => {
            return Err(handoff_answer_refused(reason));
        }
    };
    let actor = &resolution.answered_by;
    let mut history = vec![answered];
    if let Some(hold) = hold {
        history.push(
            TaskHistoryEntry::new(resolution.answered_at, actor.clone(), COMPLETION_HELD_EVENT)
                .with_note(Some(format!(
                    "{}; approved by the answering operator",
                    hold.summary()
                )))
                .with_operation_id(Some(request.id.clone()))
                .with_decision(Some(TaskDecision::CompletionHeld(hold))),
        );
    }
    let note = format!(
        "settled from pull request #{number}, merged into {} as {merge_commit} by owner decision",
        pull.base_branch
    );
    let comment = decision_comment(
        request,
        &answer.id,
        &answer.label,
        resolution
            .provenance
            .as_deref()
            .unwrap_or("operator surface"),
        resolution.note.as_deref(),
        &format!(
            "{}\nOriginal approval: {}\nOriginal approval consequence: {}\n{note}.",
            answer.consequence, approval.label, approval.consequence
        ),
    );
    let mut refs = task.external_refs.clone();
    push_external_ref_if_missing(&mut refs, ExternalRef::github_pr(number.to_string())?);
    let updated = rt.stores().task_records().update(
        &task.id,
        TaskRecordUpdateParams {
            actor: actor.clone(),
            execution_summary: task
                .execution_summary
                .trim()
                .is_empty()
                .then(|| format!("Delivered by {actor}: {note}.")),
            status: Some(TaskStatus::Done),
            external_refs: Some(refs.clone()),
            status_event: Some(EXTERNAL_MERGE_SETTLED_EVENT.into()),
            status_note: Some(note.clone()),
            status_decision: Some(TaskDecision::ExternalMergeSettled(
                ExternalMergeSettlementEvidence {
                    pr_number: number,
                    base_branch: pull.base_branch.clone(),
                    merge_commit: merge_commit.clone(),
                },
            )),
            append_history: history.clone(),
            append_comments: vec![TaskComment {
                at: resolution.answered_at,
                by: actor.clone(),
                message: comment.clone(),
                operation_id: Some(request.id.clone()),
            }],
            expected_status: Some(vec![TaskStatus::Blocked]),
            ..Default::default()
        },
    )?;
    task::record_resolves_side_effects(rt, task.status, &updated);
    task::close_task_prs_after_transition(rt, task.status, &updated, Some(&note));
    Ok(())
}

fn handoff_answer_refused(reason: impl std::fmt::Display) -> OrbitError {
    OrbitError::decision_refused(
        DecisionRefusalCode::AnswerNotApplicable,
        format!(
            "the handoff cannot land ({reason}); nothing was applied and the request stays open"
        ),
    )
}

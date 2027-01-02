//! Settle a candidate from its landing, and the checks a settlement write shares.

use orbit_common::OrbitError;
use orbit_store::contract::{ClaimInspection, ExecutionClaimPhase};
use orbit_types::task::{Task, TaskStatus};

use super::external_merge::write_external_merge_settlement_checked;
use super::verified_close::{observed_merge_checks, write_revoked_handoff_settlement_checked};
use super::{SettlementNote, owner_publication_revision};
use crate::app::port::TaskReview;
use crate::app::task;
use crate::app::task::TaskReviewPort;
use crate::app::task::external_merge::base_ci_scope::explain_missing_scope;
use crate::app::task::external_merge::candidate::{
    Candidate, DeliveryLanding, SettlementStage, delivery_target_branch,
};
use crate::app::task::external_merge::model::{ExternalMergeSettlement, HeadObservedEvidence};
use crate::app::task::external_merge::refusal::SweepMergeError;
use crate::app::task::external_merge::{manual_link, refusal};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::task_pr_forge::MergedPullRequest;

/// Settle `candidate` from `landing`, through its revoked handoff's claim
/// when it has one, preserving structured refusal details for the sweep.
pub(in crate::app::task::external_merge) fn write_settlement_checked(
    rt: &Run,
    candidate: &Candidate,
    landing: &DeliveryLanding,
) -> Result<ExternalMergeSettlement, SweepMergeError> {
    write_settlement_as_checked(
        rt,
        candidate,
        landing,
        None,
        &[],
        SettlementStage::PostMergeSweep,
    )
}

/// [`write_settlement_checked`] recording `actor`. `pre_merge` is post-handoff
/// evidence the caller's landing step observed on a specific pull request
/// head before it merged; settlement admits only entries matching `landing`
/// and adds the merge it verified.
pub(in crate::app::task::external_merge) fn write_settlement_as(
    rt: &Run,
    candidate: &Candidate,
    landing: &DeliveryLanding,
    actor: Option<&str>,
    pre_merge: &[HeadObservedEvidence],
) -> Result<ExternalMergeSettlement, OrbitError> {
    write_settlement_as_checked(
        rt,
        candidate,
        landing,
        actor,
        pre_merge,
        SettlementStage::PostMerge,
    )
    .map_err(|error| {
        explain_missing_scope(
            rt,
            &candidate.task.id,
            candidate.revoked.as_ref(),
            &landing.merged,
            error,
        )
    })
}

fn write_settlement_as_checked(
    rt: &Run,
    candidate: &Candidate,
    landing: &DeliveryLanding,
    actor: Option<&str>,
    pre_merge: &[HeadObservedEvidence],
    stage: SettlementStage,
) -> Result<ExternalMergeSettlement, SweepMergeError> {
    match &candidate.revoked {
        Some(revoked) => write_revoked_handoff_settlement_checked(
            rt,
            &candidate.task,
            revoked,
            &landing.merged,
            actor,
        ),
        None => {
            let observed;
            let pre_merge = if landing.head_verified {
                let history = task::get_task_history(rt.stored(), &candidate.task.id)?;
                observed = [
                    pre_merge,
                    &observed_merge_checks(rt, &history, &landing.merged),
                ]
                .concat();
                observed.as_slice()
            } else {
                pre_merge
            };
            write_external_merge_settlement_checked(
                rt,
                &candidate.task,
                &landing.merged,
                actor,
                SettlementNote::Landing {
                    delivery: landing,
                    backlog_delivery: candidate.backlog_delivery,
                },
                pre_merge,
                stage,
            )
        }
    }
}

/// The `completion.hold` rule the merged diff of `task`'s pull request
/// matches, as a refusal says it.
pub(super) fn merged_rule_hold(
    rt: &Run,
    task: &Task,
    merge: &MergedPullRequest,
) -> Result<Option<String>, OrbitError> {
    let rules = rt.base().completion_hold_rules();
    if rules.is_empty() {
        return Ok(None);
    }
    let hold = orbit_engine::merged_pull_completion_hold(
        rt.base().env(),
        rules,
        task,
        &rt.base().paths().repo_root,
        &orbit_engine::MergedPullDiff {
            head_sha: &merge.head_sha,
            merge_commit: &merge.merge_commit,
            base_branch: &merge.base_branch,
            head_branch: &merge.pull.head_branch,
            pull_request: merge.pull.number,
        },
        "external merge",
    )?;
    Ok(hold.map(|hold| hold.summary()))
}

pub(super) fn audited_rule_hold(
    rt: &Run,
    task: &Task,
    merge: &MergedPullRequest,
) -> Option<String> {
    merged_rule_hold(rt, task, merge).unwrap_or_else(|error| Some(unreadable_hold_rule(&error)))
}

pub(super) fn unreadable_hold_rule(error: &OrbitError) -> String {
    format!("could not read the merged diff's hold rule: {error}")
}

pub(super) fn check_leftover_claim(
    rt: &Stored,
    task: &Task,
    claim: &ClaimInspection,
) -> Result<(), OrbitError> {
    if let Some(live) = task::live_task_run(rt, task) {
        return Err(refusal::refused(&task.id, &live));
    }
    let now = chrono::Utc::now();
    if claim.claim.phase == ExecutionClaimPhase::HandedOff
        || claim.unresolved_merge_intent.is_some()
        || claim.fresh_leaf_observation(now).is_some()
        || chrono::DateTime::parse_from_rfc3339(&claim.claim.reservation_expires_at)
            .map_or(true, |expiry| expiry >= now)
    {
        return Err(refusal::refused(
            &task.id,
            &task::unsettled_claim_reason(claim),
        ));
    }
    Ok(())
}

pub(super) fn check_delivery_binding(
    rt: &Run,
    task: &Task,
    delivery: Option<&DeliveryLanding>,
    landing: &MergedPullRequest,
) -> Result<(), OrbitError> {
    let current = match (
        delivery,
        delivery.and_then(|delivery| delivery.owner_revision.as_ref()),
    ) {
        (Some(delivery), Some(revision)) => {
            let review = delivery
                .replacement
                .as_ref()
                .and_then(|replacement| replacement.review.as_ref());
            owner_publication_revision(rt, task, revision.publisher())?.as_ref() == Some(revision)
                && match review {
                    Some(cert) => TaskReview(rt).confirm_replacement_review(task, cert)?,
                    None => true,
                }
        }
        (Some(delivery), None) if delivery.manual_link.is_some() => {
            manual_link::standing_manual_link(rt, task)
                .map_err(|reason| refusal::refused(&task.id, &reason))?
                == delivery.manual_link
        }
        (Some(delivery), None) if delivery.handoff.is_some() => {
            task::handoff_receipt(rt, task)? == delivery.handoff
                && delivery_target_branch(rt.stored(), task) == landing.base_branch
        }
        _ => false,
    };
    if !current {
        let reason = if task.status == TaskStatus::Backlog {
            "the preserved delivery changed after the merge was matched"
        } else {
            "its verified delivery changed during settlement"
        };
        return Err(refusal::refused(&task.id, reason));
    }
    Ok(())
}

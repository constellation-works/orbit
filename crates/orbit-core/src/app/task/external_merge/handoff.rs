//! Independent head verification before settling a stopped authorized handoff,
//! and the evidence its unmet-criteria report owes on that verified merge.

use orbit_common::OrbitError;
use orbit_engine::{HandoffHeadVerificationError, PullRequestStatus};
use orbit_store::contract::{ClaimInvocation, HandoffObservation};
use orbit_types::task::Task;
use orbit_types::workflow::handoff::HandoffCandidate;
use orbit_types::workflow::{ObservedEvidence, PostHandoffEvidence, UnmetCriteriaReport};
use serde_json::json;

use super::candidate::{merged_evidence, recover_handed_off_claim_hint, settlement_hold_detail};
use super::interrupted::{merged_landing_evidence, standing_hold};
use super::refusal::{
    MergeSettlementRefusal, MergeSettlementRefusalCode, SweepMergeError, bare_reason, refused,
};
use super::{MergedPullRequest, RevokedHandoff};
use crate::app::port::TaskDistributed;
use crate::app::task;
use crate::app::task::TaskDistributedPort;
use crate::runtime::{Run, Stored};

/// Whether `landing` delivered exactly the accepted `candidate`, or a clean
/// base update of it. Fetches the landing branch, so never call it under a
/// task's write lock.
pub(super) fn verify_merged_handoff(
    rt: &Run,
    candidate: &HandoffCandidate,
    landing: &MergedPullRequest,
) -> Result<(), HandoffHeadVerificationError> {
    let status = PullRequestStatus::from_status_response(&json!({"pull_request":{
        "number":landing.pull.number,
        "url":format!("https://github.com/{}/pull/{}", candidate.repository, landing.pull.number),
        "state":"MERGED", "headRefName":landing.pull.head_branch,
        "baseRefName":landing.base_branch,"headRefOid":landing.head_sha,
        "mergeCommit":{"oid":landing.merge_commit},
    }}));
    orbit_engine::verify_handoff_pull_request_head(
        rt.base().env(),
        &rt.base().paths().repo_root,
        candidate,
        &status,
    )
}

pub(super) fn external_handoff_settlement_context(
    rt: &Run,
    handoff: &RevokedHandoff,
    landing: &MergedPullRequest,
    context: ClaimInvocation,
) -> Result<ClaimInvocation, SweepMergeError> {
    let Some(candidate) = &handoff.candidate else {
        return Ok(context);
    };
    if let Err(error) = verify_merged_handoff(rt, candidate, landing) {
        return Err(match error {
            HandoffHeadVerificationError::Mismatch(reason) => {
                let message = format!(
                    "external merge does not verify the accepted handoff: \
                     provider base update refused: {reason}; \
                     reconcile_review is required for a merged head with other changes"
                );
                SweepMergeError::refused_with_error(
                    MergeSettlementRefusal {
                        code: MergeSettlementRefusalCode::UnverifiedMergedHead,
                        pull_request: landing.pull.number,
                        head_sha: landing.head_sha.clone(),
                        merge_commit: Some(landing.merge_commit.clone()),
                        reason: message.clone(),
                    },
                    OrbitError::InvalidInput(message),
                )
            }
            HandoffHeadVerificationError::Failed(error) => SweepMergeError::other(error),
        });
    }
    let (_, accepted) = task::landing_claim(rt.stored(), &handoff.handoff_id)?;
    if accepted.handoff.candidate != *candidate {
        return Err(SweepMergeError::other(OrbitError::Execution(
            "accepted handoff changed during external merge settlement".into(),
        )));
    }
    Ok(context.with_handoff_observation(HandoffObservation {
        candidate: candidate.clone(),
        footprint_widening: accepted.handoff.footprint_widening,
        required_commands: accepted.required_commands,
        owner_completion_authority: TaskDistributed(rt.base())
            .external_merge_completion_authority(),
        review: None,
        known_red: Vec::new(),
        light_delivery: task::owner_light_delivery(rt, &accepted.handoff.task_id, candidate)?,
    }))
}

/// The fences any shortfall of a stopped handoff meets before its settlement
/// discharges it: no recorded completion hold and no open operator decision.
/// Local reads only, so the settlement repeats it under the claim's write
/// lock. A task with nothing left unmet has no shortfall and passes. A
/// shortfall reported since `evidence` was read never met the
/// `completion.hold` rules, so it is refused until the next attempt.
pub(super) fn check_shortfall_fences(
    rt: &Stored,
    id: &str,
    evidence: Option<&[ObservedEvidence]>,
) -> Result<(), OrbitError> {
    let history = task::get_task_history(rt, id)?;
    if matches!(UnmetCriteriaReport::current_unmet(&history), Ok(None)) {
        return Ok(());
    }
    if evidence.is_none() {
        return Err(refused(
            id,
            "its unmet-criteria report changed after the merge was matched",
        ));
    }
    match standing_hold(&task::get_task(rt, id)?, &history) {
        Some(hold) => Err(refused(id, &hold)),
        None => Ok(()),
    }
}

/// The post-handoff evidence `handoff`'s settlement observes on `landing`,
/// whose head the caller has verified as the accepted candidate. Reads only
/// the kinds the task's report still owes: nothing for a shortfall an
/// operator's approval accepted. `None` when there is no shortfall to
/// discharge, or revoked authority may discharge none.
///
/// A shortfall that would be discharged, by evidence or by that approval,
/// also meets the owner's `completion.hold` rules on the accepted diff: a
/// stopped landing may never have reached them. Reads git and the forge, so
/// never call it under a task's write lock.
pub(super) fn stopped_handoff_evidence(
    rt: &Run,
    observed: &Task,
    handoff: &RevokedHandoff,
    landing: &MergedPullRequest,
) -> Result<Option<Vec<ObservedEvidence>>, SweepMergeError> {
    let id = observed.id.as_str();
    let refuse = |code, reason: String| {
        SweepMergeError::refused(
            id,
            MergeSettlementRefusal {
                code,
                pull_request: landing.pull.number,
                head_sha: landing.head_sha.clone(),
                merge_commit: Some(landing.merge_commit.clone()),
                reason,
            },
        )
    };
    let Some(candidate) = &handoff.candidate else {
        return Ok(None);
    };
    let history = task::get_task_history(rt.stored(), id)?;
    let report = UnmetCriteriaReport::current_unmet(&history);
    if matches!(report, Ok(None)) {
        return Ok(None);
    }
    let task = task::get_task(rt.stored(), id)?;
    if let Some(hold) = standing_hold(&task, &history) {
        return Err(refuse(MergeSettlementRefusalCode::SettlementRefused, hold));
    }
    let rules = rt.base().completion_hold_rules();
    if !rules.is_empty()
        && let Some(hold) = orbit_engine::candidate_commit_completion_hold(
            rt.base().env(),
            rules,
            &task,
            &rt.base().paths().repo_root,
            &candidate.base.commit,
            &candidate.candidate.commit,
            &handoff.handoff_id,
        )?
    {
        return Err(refuse(
            MergeSettlementRefusalCode::SettlementRefused,
            format!(
                "{}; {}",
                hold.summary(),
                recover_handed_off_claim_hint(
                    &handoff.claim_id,
                    "done",
                    "to complete it after you review the change",
                )
            ),
        ));
    }
    let owed = match report {
        Ok(Some(report)) if !handoff.operator_approved => report.owed_kinds(),
        Ok(_) => return Ok(Some(Vec::new())),
        Err(reason) => {
            return Err(refuse(
                MergeSettlementRefusalCode::UnmetCriteriaHeld,
                format!(
                    "held for review: {reason}; {}",
                    recover_handed_off_claim_hint(
                        &handoff.claim_id,
                        "blocked",
                        "to diagnose, or `--status done` to accept it",
                    ),
                ),
            ));
        }
    };

    let mut evidence = vec![merged_evidence(landing)];
    let owes_checks = owed.iter().any(|kind| {
        matches!(
            kind,
            PostHandoffEvidence::RequiredChecks | PostHandoffEvidence::BubblewrapTests
        )
    });
    let missing = if owes_checks {
        match merged_landing_evidence(
            rt,
            &task,
            landing,
            None,
            "accept the shortfall with the `orbit task recover-claim` command above",
        ) {
            Ok(read) => {
                evidence.extend(
                    read.iter()
                        .filter(|bound| bound.matches_landing(landing))
                        .map(|bound| bound.evidence().clone()),
                );
                format!(
                    "pull request #{} reports no passing required check on {}",
                    landing.pull.number, landing.head_sha
                )
            }
            Err(error @ (OrbitError::InvalidInput(_) | OrbitError::PolicyDenied(_))) => {
                bare_reason(id, error)
            }
            Err(error) => return Err(SweepMergeError::other(error)),
        }
    } else {
        "the merge does not prove it".to_string()
    };
    match settlement_hold_detail(rt, id, task.status, Some(handoff), &evidence) {
        Some(hold) => Err(refuse(hold.code, format!("{}. {missing}", hold.message))),
        None => Ok(Some(evidence)),
    }
}

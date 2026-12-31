//! Independent head verification before settling a stopped authorized handoff,
//! and the evidence its unmet-criteria report owes on that verified merge.

use orbit_common::OrbitError;
use orbit_engine::{HandoffHeadVerificationError, PullRequestStatus};
use orbit_store::contract::{ClaimInvocation, HandoffObservation};
use orbit_types::workflow::handoff::HandoffCandidate;
use serde_json::json;

use super::refusal::{MergeSettlementRefusal, MergeSettlementRefusalCode, SweepMergeError};
use super::{MergedPullRequest, RevokedHandoff};
use crate::app::port::TaskDistributed;
use crate::app::task;
use crate::app::task::TaskDistributedPort;
use crate::runtime::Run;

/// Whether `landing` delivered exactly the accepted `candidate`, or a clean
/// base update of it. Fetches the landing branch, so never call it under a
/// task's write lock.
pub(super) fn verify_merged_handoff(
    rt: &Run,
    candidate: &HandoffCandidate,
    landing: &MergedPullRequest,
) -> Result<(), HandoffHeadVerificationError> {
    if !orbit_types::plugin::is_sha1_commit_id(&landing.head_sha)
        || !orbit_types::plugin::is_sha1_commit_id(&landing.merge_commit)
    {
        return Err(HandoffHeadVerificationError::Failed(OrbitError::Execution(
            "forge merge lacks a head or merge commit".into(),
        )));
    }
    let repository = super::manual_link::pull_request_repository(&landing.url, landing.pull.number);
    if !landing.url.starts_with("https://github.com/")
        || repository
            .as_deref()
            .is_none_or(|observed| !observed.eq_ignore_ascii_case(&candidate.repository))
    {
        return Err(HandoffHeadVerificationError::Mismatch(
            "merged pull request belongs to another repository".into(),
        ));
    }
    let status = PullRequestStatus::from_status_response(&json!({"pull_request":{
        "number":landing.pull.number,
        "url":landing.url,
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
    let candidate = &handoff.accepted.handoff.candidate;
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

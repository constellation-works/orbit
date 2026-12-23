//! Independent head verification before settling a stopped authorized handoff.

use orbit_common::OrbitError;
use orbit_engine::PullRequestStatus;
use orbit_store::contract::{ClaimInvocation, HandoffObservation};
use orbit_types::workflow::handoff::HandoffCandidate;
use serde_json::json;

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
) -> Result<(), OrbitError> {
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
) -> Result<ClaimInvocation, OrbitError> {
    let Some(candidate) = &handoff.candidate else {
        return Ok(context);
    };
    verify_merged_handoff(rt, candidate, landing)
    .map_err(|error| OrbitError::Execution(format!(
            "external merge does not verify the accepted handoff: {error}; reconcile_review is required for a merged head with other changes"
        )))?;
    let (_, accepted) = task::landing_claim(rt.stored(), &handoff.handoff_id)?;
    if accepted.handoff.candidate != *candidate {
        return Err(OrbitError::Execution(
            "accepted handoff changed during external merge settlement".into(),
        ));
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

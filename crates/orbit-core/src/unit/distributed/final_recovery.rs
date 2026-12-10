//! Owner-side application of a claimed leaf's final-recovery decision
//! [ORB-13907].
//!
//! A follower never writes its owner's task: its leaf's final recovery only
//! records a decision, and the leaf's failure settlement carries it here. The
//! owner applies it through the same deterministic applier a local run uses,
//! with its own checkout, its configured delivery base and review-level
//! completion — a claimed handoff never completes past review without the
//! owner's approval, so neither does a recovered one. PR delivery judges
//! evidence against the remote-tracking ref for the configured branch, the
//! same ref a claim-base read resolves, so a stale local branch of that name
//! is not the authority and the verifier may refresh that one ref. Local
//! delivery keeps the bare branch, which is not fetched. The owner's
//! checkout branch is never moved.

use orbit_store::contract::{
    AdmissionShipContract, ClaimFinalRecovery, ClaimMutationResult, ExecutionClaim,
    ExecutionClaimPhase,
};
use orbit_types::task::TaskStatus;
use orbit_types::workflow::FinalRecoveryDecision;

use crate::OrbitRuntime;
use crate::app::task;
use crate::app::task::{FinalRecoveryCompletion, FinalRecoveryRequest, FinalRecoveryRequeueBound};

/// Apply `final_recovery` after `result` settled `claim` as failed.
///
/// Best effort: the failure settlement already stands, and a decision this
/// cannot apply leaves the task blocked exactly as an owner without the
/// hook would. It applies only when the journal fenced the same run that
/// decided, the claim is failed and the task is still the blocked task the
/// failure left; the applier itself skips a run whose decision it already
/// applied. A replayed settlement, or one an operator has already acted
/// on, changes nothing.
pub(super) fn apply_settled_final_recovery(
    rt: &OrbitRuntime,
    claim: &ExecutionClaim,
    run_id: Option<&str>,
    result: &ClaimMutationResult,
    final_recovery: &ClaimFinalRecovery,
) {
    if let Err(error) = try_apply_settled_final_recovery(rt, claim, run_id, result, final_recovery)
    {
        tracing::warn!(
            target: "orbit.distributed.final_recovery",
            task_id = claim.task_id.as_str(),
            claim_id = claim.claim_id.as_str(),
            run_id = final_recovery.run_id.as_str(),
            error = %error,
            "claimed leaf final recovery was not applied; the task stays blocked",
        );
    }
}

fn try_apply_settled_final_recovery(
    rt: &OrbitRuntime,
    claim: &ExecutionClaim,
    run_id: Option<&str>,
    result: &ClaimMutationResult,
    final_recovery: &ClaimFinalRecovery,
) -> Result<(), orbit_common::OrbitError> {
    let fenced_run = run_id.map(str::trim) == Some(final_recovery.run_id.as_str());
    if !fenced_run
        || result.phase != ExecutionClaimPhase::Failed
        || matches!(
            final_recovery.decision,
            FinalRecoveryDecision::Resume { .. }
        )
    {
        return Ok(());
    }
    let Some(observed) = result.failure_revision.as_ref() else {
        // A legacy receipt cannot prove which failed revision it owns.
        return Ok(());
    };
    let task = task::get_task(rt.stored(), &claim.task_id)?;
    if task.status != TaskStatus::Blocked {
        return Ok(());
    }
    let ship = super::contract::owner_ship_contract(rt.host());
    let request = FinalRecoveryRequest {
        task_id: claim.task_id.clone(),
        run_id: final_recovery.run_id.clone(),
        observed: observed.clone(),
        repo_root: rt.paths().repo_root.clone(),
        base_ref: claimed_recovery_base_ref(&ship)?,
        completion: FinalRecoveryCompletion::Review,
        requeue_bound: FinalRecoveryRequeueBound::default(),
    };
    let output = final_recovery
        .decision
        .to_attributed_value(&final_recovery.fault)
        .map_err(|error| {
            orbit_common::OrbitError::Execution(format!("encode decision: {error}"))
        })?;
    let outcome = task::apply_final_recovery(rt, &request, Some(&output))?;
    tracing::info!(
        target: "orbit.distributed.final_recovery",
        task_id = claim.task_id.as_str(),
        claim_id = claim.claim_id.as_str(),
        run_id = final_recovery.run_id.as_str(),
        outcome = ?outcome,
        "claimed leaf final recovery applied",
    );
    Ok(())
}

/// The ref the shared verifier should judge this owner's evidence against.
///
/// Same spelling as a claim-base read: the remote-tracking ref
/// `refs/remotes/origin/` plus the branch when the ship contract resolves PR
/// delivery, and the bare branch for local delivery. A leading `origin/` on
/// the configured branch names that branch, not a second remote. An empty or
/// option-like branch, or a ship mode this contract does not resolve, is
/// refused here, so this caller never fetches an arbitrary ref and never
/// moves the checkout.
fn claimed_recovery_base_ref(
    ship: &AdmissionShipContract,
) -> Result<String, orbit_common::OrbitError> {
    let base = ship.base_branch.trim();
    let branch = base.strip_prefix("origin/").unwrap_or(base).trim();
    if branch.is_empty() || branch.starts_with('-') {
        return Err(orbit_common::OrbitError::Execution(format!(
            "invalid claim base branch: {base}"
        )));
    }
    match ship.mode.as_str() {
        "pr" => Ok(format!("refs/remotes/origin/{branch}")),
        "local" => Ok(branch.to_string()),
        mode => Err(orbit_common::OrbitError::Execution(format!(
            "unsupported claim ship mode: {mode}"
        ))),
    }
}

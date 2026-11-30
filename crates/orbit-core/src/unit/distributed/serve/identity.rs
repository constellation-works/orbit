use orbit_common::OrbitError;
use orbit_store::TaskCommitBoundary;
use orbit_store::contract::{AdmissionIdentity, AdmissionLookup, AdmissionReceipt, ExecutionClaim};
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_types::tool::ToolSessionContext;

use super::refusal;
use crate::OrbitRuntime;
use crate::app::task;
use crate::unit::distributed::contract::{session_machine_id, trusted_identity};

/// The receipt this owner recorded when it admitted `claim_id`'s claim.
pub(crate) fn claim_receipt(
    rt: &OrbitRuntime,
    claim_id: &str,
) -> Result<AdmissionReceipt, OrbitError> {
    let claim = current_claim(rt, claim_id)?;
    admitted_claim_receipt(&admission_boundary(rt)?, &claim)
}

/// The receipt this owner recorded when it admitted `claim`, read through
/// an already open `boundary`. A caller holding many claims from one
/// inspection uses this instead of [`claim_receipt`], which
/// re-inspects every claim and reopens the boundary on each call.
pub(crate) fn admitted_claim_receipt(
    boundary: &TaskCommitBoundary,
    claim: &ExecutionClaim,
) -> Result<AdmissionReceipt, OrbitError> {
    let AdmissionLookup::Found { receipt, .. } = boundary.lookup_admission(
        &AdmissionIdentity::trusted_local(claim.executed_on.clone()),
        &claim.request_id,
    )?
    else {
        return Err(refusal::refused("original claim receipt unavailable"));
    };
    Ok(*receipt)
}

pub(crate) fn admission_boundary(rt: &OrbitRuntime) -> Result<TaskCommitBoundary, OrbitError> {
    TaskCommitBoundary::new(
        rt.sqlite_store()?,
        TaskRegistryStore::open(&task_registry_path(&rt.global_root()))?,
        rt.workspace_id()?,
    )
}

/// The machine this session speaks for. Required: a claim is fenced on it,
/// so a session the transport could not attribute gets no admission.
pub(super) fn session_caller_machine(
    _rt: &OrbitRuntime,
    session: &ToolSessionContext,
) -> Result<String, OrbitError> {
    session_machine_id(session).ok_or_else(|| {
        OrbitError::InvalidInput(
            "no trusted caller machine on this session; a follower reaches \
                 the owner through federated SSH, which names its machine"
                .into(),
        )
    })
}

pub(super) fn session_admission_identity(
    rt: &OrbitRuntime,
    session: &ToolSessionContext,
    display_name: Option<&str>,
) -> Result<AdmissionIdentity, OrbitError> {
    let machine = session_caller_machine(rt, session)?;
    Ok(trusted_identity(&machine, session, display_name))
}

/// The claim a follower names, read from the journal. Absence is the
/// stale-attempt answer: a revoked or superseded claim is still listed, so
/// an id that resolves to nothing was never this owner's.
pub(super) fn current_claim(
    rt: &OrbitRuntime,
    claim_id: &str,
) -> Result<ExecutionClaim, OrbitError> {
    let claim_id = claim_id.trim();
    if claim_id.is_empty() {
        return Err(OrbitError::InvalidInput("`claim_id` is required".into()));
    }
    task::inspect_execution_claims(rt)?
        .into_iter()
        .map(|inspection| inspection.claim)
        .find(|claim| claim.claim_id == claim_id)
        .ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "stale_claim: claim '{claim_id}' is not held by this owner workspace"
            ))
        })
}

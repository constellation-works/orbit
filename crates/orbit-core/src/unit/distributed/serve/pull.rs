use orbit_common::OrbitError;
use orbit_store::contract::{AdmissionLookup, AdmissionRequest};
use orbit_types::tool::ToolSessionContext;

use super::model::TaskPullResponse;
use crate::OrbitRuntime;
use crate::unit::distributed::ensure_distributed_mutation_available;

/// Serve one pull admission for a caller this session speaks for.
///
/// Refusal order follows the spec: the distributed gate and destination
/// authority first, then the trusted caller identity, then the store's
/// shape/version/mode/policy ladder inside [`orbit_store::TaskCoordination::admit_task`].
/// A new request must carry the ship contract this owner resolves now — the
/// one the probe reported — because the receipt freezes it; a replay keeps
/// whatever its original request carried and is compared byte-for-byte.
pub fn serve_task_pull(
    rt: &OrbitRuntime,
    session: &ToolSessionContext,
    request: &AdmissionRequest,
) -> Result<TaskPullResponse, OrbitError> {
    ensure_distributed_mutation_available("orbit.task.pull")?;
    crate::unit::distributed::contract::ensure_distributed_owner_workspace(rt.stored())?;
    let identity = super::identity::session_admission_identity(
        rt.base(),
        session,
        request.run_context.machine_name.as_deref(),
    )?;
    let claims = super::identity::admission_claims(rt.stored())?;
    if matches!(
        claims.lookup_admission(&identity, &request.request_id)?,
        AdmissionLookup::NotFound
    ) {
        let mut owner = crate::unit::distributed::contract::owner_ship_contract_for(
            rt.host(),
            Some(&identity.location().machine_id),
        );
        crate::unit::distributed::contract::adopt_requested_review_crew(
            rt.host(),
            &mut owner,
            &request.ship,
        );
        if request.ship != owner {
            return Err(OrbitError::InvalidInput(format!(
                "ship_contract_mismatch: this owner now resolves mode '{}', base '{}', landing \
                     '{}', before-PR review {}, before-landing review {}, completion '{}' for this \
                     machine; re-read the probe before sending a new request",
                owner.mode,
                owner.base_branch,
                owner.landing_branch,
                crate::unit::distributed::contract::on_off(owner.before_pr),
                crate::unit::distributed::contract::on_off(owner.before_landing),
                owner.completion
            )));
        }
    }
    match super::admission::admit_pull_request(rt, &claims, &identity, request)? {
        AdmissionLookup::Found {
            receipt,
            current_claim,
        } => Ok(TaskPullResponse {
            receipt: *receipt,
            claim_state: current_claim.map(|claim| claim.phase),
        }),
        AdmissionLookup::Expired => Err(OrbitError::InvalidInput("request_expired".into())),
        AdmissionLookup::NotFound => Err(OrbitError::Store(
            "admission committed no receipt for this request".into(),
        )),
    }
}

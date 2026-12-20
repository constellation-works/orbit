use orbit_common::OrbitError;
use orbit_store::contract::{ClaimInvocation, ClaimMutation, ClaimMutationResult, ClaimRun};
use orbit_types::tool::ToolSessionContext;

use crate::app::task;
use crate::runtime::Host;
use crate::unit::distributed::contract::ensure_distributed_owner_workspace;
use crate::unit::distributed::ensure_distributed_mutation_available;

/// Bind the follower's one local leaf run to its claim, `claimed → running`.
///
/// Idempotent per claim: the journal replays a repeated bind of the same
/// run and refuses a different one, so a lost answer is safe to retry and a
/// second leaf can never take over the attempt.
pub fn serve_claim_bind(
    rt: &Host,
    session: &ToolSessionContext,
    claim_id: &str,
    run_id: &str,
    ship: orbit_store::contract::AdmissionShipContract,
) -> Result<ClaimMutationResult, OrbitError> {
    ensure_distributed_mutation_available("orbit.drain.claim.bind")?;
    ensure_distributed_owner_workspace(rt.stored())?;
    let machine = super::identity::session_caller_machine(rt.base(), session)?;
    let claim = super::identity::current_claim(rt.stored(), claim_id)?;
    let run_id = run_id.trim();
    if run_id.is_empty() {
        return Err(OrbitError::InvalidInput("`run_id` is required".into()));
    }
    // The invocation carries no run yet: binding is what creates that
    // association, so asserting one beforehand would fence the very
    // mutation being made.
    let context = ClaimInvocation::trusted_worker(
        claim.task_id.clone(),
        claim.claim_id.clone(),
        machine.clone(),
        None,
    );
    task::mutate_execution_claim(
        rt,
        Some(&context),
        &bind_mutation_id(&claim.claim_id),
        &ClaimMutation::Bind {
            run: ClaimRun {
                machine_id: machine,
                run_id: run_id.to_string(),
            },
            ship,
        },
    )
}

/// The mutation ids a follower's retries replay under. One per claim and
/// operation, so a lost answer retried with the same claim returns the
/// recorded outcome instead of performing the write again, and a second,
/// different run can never be bound to the same claim.
fn bind_mutation_id(claim_id: &str) -> String {
    format!("pull-bind:{claim_id}")
}

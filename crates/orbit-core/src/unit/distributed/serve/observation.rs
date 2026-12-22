//! The executing machine's report of a live claimed leaf: that its worker is
//! running, and whether it is stalled on its own memory limit. The owner holds
//! no run row for a leaf on another machine, so this report is what its
//! attention read knows about one.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::LeafObservation;
use orbit_types::tool::ToolSessionContext;
use serde::Serialize;

use crate::runtime::Stored;
use crate::unit::distributed::contract::ensure_distributed_owner_workspace;
use crate::unit::distributed::ensure_distributed_mutation_available;

/// The owner's answer to an accepted leaf observation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LeafObservationResult {
    pub claim_id: String,
    pub received_at: DateTime<Utc>,
}

/// Record that the live claim `claim_id`'s leaf `run_id` is running on the
/// session's machine, stalled on memory since `memory_stalled_since` when
/// given. Refused unless that machine runs the claim's bound leaf. Diagnostic
/// only: no claim, task, run or reservation changes.
pub fn serve_claim_observe(
    rt: &Stored,
    session: &ToolSessionContext,
    claim_id: &str,
    run_id: &str,
    memory_stalled_since: Option<DateTime<Utc>>,
) -> Result<LeafObservationResult, OrbitError> {
    ensure_distributed_mutation_available("orbit.drain.claim.observe")?;
    ensure_distributed_owner_workspace(rt)?;
    let machine_id = super::identity::session_caller_machine(rt.base(), session)?;
    let claim = super::identity::current_claim(rt, claim_id)?;
    let received_at = Utc::now();
    rt.stores().tasks().record_leaf_observation(
        &claim.claim_id,
        &LeafObservation {
            machine_id,
            run_id: run_id.trim().to_string(),
            received_at,
            // A follower's clock may run ahead; a stall never starts later
            // than the report of it.
            memory_stalled_since: memory_stalled_since.map(|since| since.min(received_at)),
        },
    )?;
    Ok(LeafObservationResult {
        claim_id: claim.claim_id,
        received_at,
    })
}

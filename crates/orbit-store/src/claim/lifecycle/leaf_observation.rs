//! The executing machine's report that a claimed leaf is alive, and whether it
//! is stalled on its own memory limit.

use orbit_common::OrbitError;

use super::codec::{CLAIM, LEAF_OBSERVATION};
use super::{decode, invalid, row};
use crate::claim::TaskCoordination;
use crate::contract::{ExecutionClaim, ExecutionClaimPhase, LeafObservation};

impl TaskCoordination {
    /// Keep `observation` as the newest report of the live claim `claim_id`'s
    /// leaf. Refused unless the claim is still claimed or running, on the
    /// reporting machine, and bound to the reported run there. It changes no
    /// claim, task, run or reservation: it is a diagnostic, never proof that
    /// renews or releases anything.
    pub fn record_leaf_observation(
        &self,
        claim_id: &str,
        observation: &LeafObservation,
    ) -> Result<(), OrbitError> {
        self.boundary.with_admission(|| {
            let claim: ExecutionClaim = self
                .boundary
                .task_coordination_row(CLAIM, claim_id)?
                .map(|row| decode(&row.payload_json))
                .transpose()?
                .ok_or_else(|| invalid("unknown claim"))?;
            if !matches!(
                claim.phase,
                ExecutionClaimPhase::Claimed | ExecutionClaimPhase::Running
            ) {
                return Err(invalid(
                    "a leaf observation is recorded only for a claimed or running claim",
                ));
            }
            let bound = self.claim_state(claim)?.bound_run.is_some_and(|bound| {
                bound.run_id == observation.run_id && bound.machine_id == observation.machine_id
            });
            if !bound {
                return Err(OrbitError::PolicyDenied(
                    "not_executing_host: only the machine running this claim's bound leaf may \
                     report on it"
                        .into(),
                ));
            }
            self.boundary.upsert_sql_task_coordination_rows(&[row(
                LEAF_OBSERVATION,
                claim_id,
                observation,
            )?])
        })
    }
}

//! Owner claim inspection: the one claim read every owner surface renders,
//! and the claim facts its render profiles project.
//!
//! The owner tool's raw recovery listing and the dashboard console both read
//! claims here, selected by an explicit [`ClaimInspectionProfile`]. Each
//! profile keeps its own wire layout; the claim values both show are taken
//! from the inspected record once, by [`ClaimFacts`]. Nothing here creates a
//! claim or a receipt, and nothing reclaims, rebinds or repairs: age,
//! reservation expiry and an absent local run are diagnostics, not proof of
//! death.

use orbit_common::OrbitError;
use orbit_store::contract::{ClaimInspection, ExecutionClaimPhase};
use orbit_types::task::ExecutionLocation;

use super::console::DistributedClaimState;
use crate::app::task;
use crate::runtime::Stored;

/// Which existing rendering an owner claim read serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaimInspectionProfile<'a> {
    /// The raw store records, for recovery, optionally narrowed to one task
    /// and a lifecycle state. Served by the owner tool and the entitled
    /// resident; unadvertised over ordinary MCP.
    RawOwnerInspection {
        task_id: Option<&'a str>,
        state: DistributedClaimState,
    },
    /// The dashboard console's bounded selection. Settled claims render as
    /// compact summaries unless `detail` is set.
    DashboardConsole {
        task_id: Option<&'a str>,
        state: DistributedClaimState,
        detail: bool,
    },
}

impl<'a> ClaimInspectionProfile<'a> {
    fn task_id(self) -> Option<&'a str> {
        match self {
            Self::RawOwnerInspection { task_id, .. } | Self::DashboardConsole { task_id, .. } => {
                task_id
            }
        }
    }

    fn state(self) -> DistributedClaimState {
        match self {
            Self::RawOwnerInspection { state, .. } | Self::DashboardConsole { state, .. } => state,
        }
    }
}

/// What an owner claim read found.
pub(crate) enum OwnerClaimRead {
    /// This checkout is the owner; the selected claims in the order the store
    /// returns them: ascending `claim_id`, which is a digest, not creation
    /// order.
    Owner(Vec<ClaimInspection>),
    /// This checkout may not serve owner claim state. The raw profile turns
    /// the refusal into an error; the console renders it.
    Replica(OrbitError),
}

/// The claim values every console rendering shows, taken from one inspected
/// claim.
pub(super) struct ClaimFacts<'a> {
    pub(super) claim_id: &'a str,
    pub(super) task_id: &'a str,
    pub(super) request_id: &'a str,
    pub(super) phase: ExecutionClaimPhase,
    pub(super) phase_label: &'static str,
    pub(super) executed_on: &'a ExecutionLocation,
    pub(super) footprint: &'a [String],
    pub(super) created_at: &'a str,
    pub(super) updated_at: &'a str,
    pub(super) reservation: ReservationFacts<'a>,
}

impl<'a> ClaimFacts<'a> {
    pub(super) fn of(claim: &'a ClaimInspection, now: chrono::DateTime<chrono::Utc>) -> Self {
        let inner = &claim.claim;
        let expires_at = chrono::DateTime::parse_from_rfc3339(&inner.reservation_expires_at)
            .ok()
            .map(|value| value.with_timezone(&chrono::Utc));
        let expired =
            inner.phase.is_unsettled() && expires_at.is_some_and(|expires_at| expires_at <= now);
        Self {
            claim_id: &inner.claim_id,
            task_id: &inner.task_id,
            request_id: &inner.request_id,
            phase: inner.phase,
            phase_label: task::execution_claim_phase_label(inner.phase),
            executed_on: &inner.executed_on,
            footprint: &inner.footprint,
            created_at: &claim.created_at,
            updated_at: &claim.updated_at,
            reservation: ReservationFacts {
                id: &inner.reservation_id,
                expires_at: &inner.reservation_expires_at,
                expired,
            },
        }
    }

    /// The executing host's display name, falling back to its machine id.
    pub(super) fn host(&self) -> &'a str {
        self.executed_on
            .machine_name
            .as_deref()
            .unwrap_or(&self.executed_on.machine_id)
    }

    pub(super) fn unsettled(&self) -> bool {
        self.phase.is_unsettled()
    }
}

/// A claim's reservation. Its expiry is a diagnostic, never revocation.
pub(super) struct ReservationFacts<'a> {
    pub(super) id: &'a str,
    pub(super) expires_at: &'a str,
    /// `true` only for an unsettled claim whose window elapsed by `now`: a
    /// settled claim's reservation is released, so its elapsed window is not
    /// an expiry worth reporting.
    pub(super) expired: bool,
}

/// Read the owner claims `profile` selects.
///
/// A task or the active state uses the store's indexed task and live-claim
/// reads; every other selection reads all claims. Read-only: no claim, no
/// receipt and no repair of an interrupted coordination commit.
pub(crate) fn inspect_owner_claims(
    rt: &Stored,
    profile: ClaimInspectionProfile<'_>,
) -> Result<OwnerClaimRead, OrbitError> {
    if let Err(error) = rt.ensure_coordination_task_write_permitted() {
        return Ok(OwnerClaimRead::Replica(error));
    }
    let task_id = profile.task_id();
    let state = profile.state();
    let inspected = match (task_id, state) {
        (Some(task_id), _) => task::inspect_task_execution_claims(rt, task_id)?,
        (None, DistributedClaimState::Active) => task::inspect_live_execution_claims(rt)?,
        (None, DistributedClaimState::Settled | DistributedClaimState::All) => {
            task::inspect_execution_claims(rt)?
        }
    };
    Ok(OwnerClaimRead::Owner(
        inspected
            .into_iter()
            .filter(|claim| {
                task_id.is_none_or(|task_id| claim.claim.task_id == task_id)
                    && match state {
                        DistributedClaimState::Active => claim.claim.phase.is_unsettled(),
                        DistributedClaimState::Settled => !claim.claim.phase.is_unsettled(),
                        DistributedClaimState::All => true,
                    }
            })
            .collect(),
    ))
}

/// The raw owner-inspection rendering of one claim: the store record as it
/// serializes, nested claim and optional evidence included.
pub(crate) fn raw_claim_json(claim: &ClaimInspection) -> Result<serde_json::Value, OrbitError> {
    serde_json::to_value(claim).map_err(|error| OrbitError::Store(error.to_string()))
}

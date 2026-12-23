//! Whether a resident cycle may recover an execution claim.
//!
//! Claim recovery stays an operator decision: no heartbeat proves an attempt
//! died. A resident cycle whose grant holds `recover` may make it only for a
//! claim the owner can show is abandoned: its reservation has expired, it
//! carries no handoff or merge intent, and the claiming host reports no live
//! run for it. A run on this machine is read from the local job store. The
//! owner has no route to ask another host about its runs, so a remote host
//! counts as unreachable unless it recently reported the bound run alive, and
//! then the claim must also have recorded no event since its reservation
//! lapsed: a live leaf that reported anything since keeps the claim. Every
//! other recovery stays the operator's.

use chrono::{DateTime, Utc};
use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_store::contract::{ClaimInspection, ExecutionClaimPhase};
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{JobRun, JobRunState};

use crate::app::task;

/// The refusal of a resident recovery whose claim may still be live.
const RESIDENT_CLAIM_LIVE: &str = "resident_claim_live";

/// The refusal of a resident recovery outside what a resident may decide.
const RESIDENT_CLAIM_RECOVERY_REFUSED: &str = "resident_claim_recovery_refused";

/// The replay namespace of a resident's claim recovery.
pub const RESIDENT_RECOVER_REPLAY_SCOPE: &str = "resident-recover";

/// What this owner can see of the run a claim is bound to.
pub enum ClaimingHostRun {
    /// Another host made the claim; this owner cannot ask it about its runs.
    Remote,
    /// This host made the claim; `None` when the claim names no run.
    Local(Option<BoundRun>),
}

impl ClaimingHostRun {
    /// Classify `claim`'s host from this machine's identity, reading a local
    /// bound run through `get_run`.
    pub fn of(
        claim: &ClaimInspection,
        machine_id: Option<&str>,
        get_run: impl FnOnce(&str) -> Result<Option<JobRun>, OrbitError>,
    ) -> Result<Self, OrbitError> {
        if machine_id != Some(claim.claim.executed_on.machine_id.as_str()) {
            return Ok(Self::Remote);
        }
        let Some(bound) = &claim.bound_run else {
            return Ok(Self::Local(None));
        };
        Ok(Self::Local(Some(BoundRun {
            run_id: bound.run_id.clone(),
            state: get_run(&bound.run_id)?.map(|run| run.state),
        })))
    }
}

/// A claim's bound run as this host's job store holds it.
pub struct BoundRun {
    /// The bound run's ID.
    pub run_id: String,
    /// The stored run's state, or `None` when the store has none.
    pub state: Option<JobRunState>,
}

/// The claim a resident asks to recover, or `stale_claim` when it is not
/// current on this owner.
pub fn current_claim(
    claims: Vec<ClaimInspection>,
    claim_id: &str,
) -> Result<ClaimInspection, OrbitError> {
    claims
        .into_iter()
        .find(|claim| claim.claim.claim_id == claim_id)
        .ok_or_else(|| OrbitError::ClaimRefused {
            kind: ClaimRefusalKind::StaleClaim,
            message: format!("no claim '{claim_id}' is current on this owner (stale_claim)"),
        })
}

/// Refuse a resident recovery's target status other than `blocked` or
/// `backlog`.
pub fn resident_recovery_target(status: TaskStatus) -> Result<(), OrbitError> {
    if matches!(status, TaskStatus::Blocked | TaskStatus::Backlog) {
        return Ok(());
    }
    Err(refused(
        RESIDENT_CLAIM_RECOVERY_REFUSED,
        format!(
            "a resident recovers a claim only to `blocked` or `backlog`, not `{status}`; any \
             other target needs an operator"
        ),
    ))
}

/// Why the owner holds `claim` abandoned at `now`, or the refusal naming what
/// may still be live. A claim already revoked is no longer live: the store
/// replays an identical request and refuses any other as stale.
pub fn abandoned_claim_evidence(
    claim: &ClaimInspection,
    host: ClaimingHostRun,
    now: DateTime<Utc>,
) -> Result<&'static str, OrbitError> {
    let claim_id = &claim.claim.claim_id;
    match claim.claim.phase {
        ExecutionClaimPhase::Revoked => return Ok("revoked"),
        ExecutionClaimPhase::Claimed | ExecutionClaimPhase::Running => {}
        phase => {
            return Err(refused(
                RESIDENT_CLAIM_RECOVERY_REFUSED,
                format!(
                    "claim '{claim_id}' is '{}'; a resident recovers only a claimed or running \
                     attempt, and this one needs an operator",
                    task::execution_claim_phase_label(phase)
                ),
            ));
        }
    }
    if claim.unresolved_merge_intent.is_some() || claim.landing_invalidated {
        return Err(refused(
            RESIDENT_CLAIM_RECOVERY_REFUSED,
            format!("claim '{claim_id}' has landing state to reconcile; it needs an operator"),
        ));
    }
    let expires_at = claim_time(&claim.claim.reservation_expires_at)?;
    if expires_at > now {
        return Err(refused(
            RESIDENT_CLAIM_LIVE,
            format!(
                "claim '{claim_id}' holds its reservation until {}; until then only an \
                 operator may recover it",
                claim.claim.reservation_expires_at
            ),
        ));
    }
    match host {
        ClaimingHostRun::Local(None) => Ok("no_bound_run"),
        ClaimingHostRun::Local(Some(BoundRun { state: None, .. })) => Ok("bound_run_absent"),
        ClaimingHostRun::Local(Some(BoundRun {
            state: Some(state), ..
        })) if state.is_terminal() => Ok("bound_run_terminal"),
        ClaimingHostRun::Local(Some(BoundRun {
            run_id,
            state: Some(state),
        })) => Err(refused(
            RESIDENT_CLAIM_LIVE,
            format!("claim '{claim_id}' is bound to run `{run_id}`, still {state} on this host"),
        )),
        // No owner route reaches another host's runs, but that host reports
        // a leaf that outlives its reservation. The report records no claim
        // event, so it is read on its own.
        ClaimingHostRun::Remote if claim.fresh_leaf_observation(now).is_some() => Err(refused(
            RESIDENT_CLAIM_LIVE,
            format!(
                "host `{}` recently reported the run of claim '{claim_id}' alive",
                claim.claim.executed_on.machine_id
            ),
        )),
        // Without a current report the claiming host is unreachable from
        // here. Anything its leaf recorded after the reservation lapsed is
        // evidence of life.
        ClaimingHostRun::Remote if claim_time(&claim.updated_at)? > expires_at => Err(refused(
            RESIDENT_CLAIM_LIVE,
            format!(
                "claim '{claim_id}' recorded `{}` at {} after its reservation expired; host \
                 `{}` may still run it",
                claim.last_event, claim.updated_at, claim.claim.executed_on.machine_id
            ),
        )),
        ClaimingHostRun::Remote => Ok("claiming_host_unreachable"),
    }
}

fn claim_time(time: &str) -> Result<DateTime<Utc>, OrbitError> {
    DateTime::parse_from_rfc3339(time)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|error| OrbitError::Store(format!("invalid claim timestamp: {error}")))
}

fn refused(code: &str, detail: impl std::fmt::Display) -> OrbitError {
    OrbitError::PolicyDenied(format!("{code}: {detail}"))
}

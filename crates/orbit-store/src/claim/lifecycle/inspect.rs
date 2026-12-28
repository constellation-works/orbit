use chrono::Utc;
use orbit_common::OrbitError;
use std::collections::BTreeMap;

use super::codec::{
    CLAIM, HANDOFF_SETTLEMENT, LATE_LEAF_CREW, LATE_LEAF_EFFORT, LATE_LEAF_MODEL, LEAF_INVOCATIONS,
    LEAF_OBSERVATION, LEAF_RUN_EVIDENCE, STATE,
};
use super::late_effort::{attach_late_leaf_crew, attach_late_leaf_effort, attach_late_leaf_model};
use super::{decode, decode_state, invalid};
use crate::Snapshot;
use crate::claim::TaskCoordination;
use crate::claim::admission::{ADMISSION_RESERVATION_TTL_SECONDS, decode_claim};
use crate::contract::*;
use crate::repository::PartitionRows;

impl TaskCoordination {
    /// Strictly read-only: an interrupted commit requires explicit journal recovery
    /// or an ordinary operational read first. Inspection never performs that repair.
    ///
    /// This and the other reads here hold the boundary only to pin a snapshot,
    /// then read and decode it with the locks released. An inspection that
    /// held them for that work kept every admission and landing of the
    /// partition waiting for as long as the work took.
    pub fn inspect_execution_claims(&self) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.states_in(&self.inspection_snapshot()?, claim_states)
    }

    /// Strictly read-only counterpart of [`Self::resolve_live_execution_claims`]:
    /// reads only claims whose phase protects a footprint, refusing if an
    /// interrupted commit is pending recovery.
    pub fn inspect_live_execution_claims(&self) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.states_in(&self.inspection_snapshot()?, live_claim_states)
    }

    /// Strictly read-only counterpart of [`Self::resolve_task_execution_claims`]:
    /// reads only one task's claims, refusing if an interrupted commit is
    /// pending recovery.
    pub fn inspect_task_execution_claims(
        &self,
        task_id: &str,
    ) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.states_in(&self.inspection_snapshot()?, |rows| {
            task_claim_states(rows, task_id)
        })
    }

    /// Observational counterpart of [`Self::inspect_task_execution_claims`]:
    /// reads one task's claims from the settled SQLite state without acquiring
    /// the task-commit boundary lock or checking pending commit recovery.
    pub fn observe_task_execution_claims(
        &self,
        task_id: &str,
    ) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.states_in(&self.boundary.snapshot()?, |rows| {
            task_claim_states(rows, task_id)
        })
    }

    /// [ORB-12575] The ordinary-participant counterpart of
    /// [`Self::inspect_execution_claims`]: the same claim states, read inside
    /// the boundary so an interrupted commit is replayed first exactly as every
    /// other runtime read does. Live commands that merely consult claims (job
    /// resume) take this route; `orbit doctor` keeps the non-repairing read.
    pub fn resolve_execution_claims(&self) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.states_in(&self.settled_snapshot()?, claim_states)
    }

    /// Ordinary-participant read of claims whose phase protects a footprint,
    /// settling any pending commit before reading the protecting-phase index.
    pub fn resolve_live_execution_claims(&self) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.states_in(&self.settled_snapshot()?, live_claim_states)
    }

    /// Ordinary-participant read of one task's claims, settling any pending
    /// commit before reading the per-task claim index.
    pub fn resolve_task_execution_claims(
        &self,
        task_id: &str,
    ) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.states_in(&self.settled_snapshot()?, |rows| {
            task_claim_states(rows, task_id)
        })
    }

    /// [ORB-15962] One claim's state, settled first like
    /// [`Self::resolve_execution_claims`]. Claim and lifecycle rows outlive
    /// the mutation receipts that settlement prunes.
    pub fn execution_claim_state(
        &self,
        claim_id: &str,
    ) -> Result<Option<ClaimInspection>, OrbitError> {
        self.states_in(&self.settled_snapshot()?, |rows| {
            rows.find(CLAIM, claim_id)?
                .map(|row| hydrated_claim_state(rows, decode(&row.payload_json)?))
                .transpose()
        })
    }

    /// Caller holds the boundary and has already settled or excluded a
    /// pending commit. Reads only footprint-protecting claims.
    pub(in crate::claim) fn live_claim_states_locked(
        &self,
    ) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.states_in(&self.boundary.snapshot()?, live_claim_states)
    }

    /// Caller holds the boundary and has already settled or excluded a
    /// pending commit.
    pub(in crate::claim) fn claim_states_locked(&self) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.states_in(&self.boundary.snapshot()?, claim_states)
    }

    pub(super) fn claim_state(&self, claim: ExecutionClaim) -> Result<ClaimInspection, OrbitError> {
        let existing = self
            .boundary
            .task_coordination_row(STATE, &claim.claim_id)?;
        claim_state_from_payload(
            claim,
            existing.as_ref().map(|row| row.payload_json.as_str()),
        )
    }

    /// The store as one inspection sees it, refused while an interrupted
    /// commit is pending. Claim mutations publish their rows in one
    /// transaction under the exclusive boundary, so a view fixed under the
    /// shared one never holds part of a mutation.
    fn inspection_snapshot(&self) -> Result<Snapshot<'_>, OrbitError> {
        self.boundary.with_inspection("inspection", || {
            if self.boundary.interrupted_commit()? {
                return Err(invalid(
                    "claim inspection unavailable until pending commit is recovered",
                ));
            }
            self.boundary.pinned_snapshot()
        })
    }

    /// [`Self::inspection_snapshot`] as an ordinary participant, which
    /// settles an interrupted commit instead of refusing.
    fn settled_snapshot(&self) -> Result<Snapshot<'_>, OrbitError> {
        self.boundary
            .enter_ordinary(|| self.boundary.pinned_snapshot())
    }

    fn states_in<T>(
        &self,
        snapshot: &Snapshot<'_>,
        read: impl FnOnce(PartitionRows<'_>) -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        #[cfg(test)]
        claim_read_checkpoint::run();
        read(snapshot.partition_rows(self.boundary.workspace_id()))
    }
}

/// Footprint-protecting claims via the v90 partial index, each hydrated with
/// its sidecar rows by `claim_id`.
fn live_claim_states(rows: PartitionRows<'_>) -> Result<Vec<ClaimInspection>, OrbitError> {
    let mut states = Vec::new();
    for row in rows.claims_protecting_footprint()? {
        let claim = decode_claim(&row.payload_json)?;
        if claim.phase.protects_footprint() {
            states.push(hydrated_claim_state(rows, claim)?);
        }
    }
    Ok(states)
}

/// One task's claims via the v90 expression index, each hydrated with its
/// sidecar rows by `claim_id`.
fn task_claim_states(
    rows: PartitionRows<'_>,
    task_id: &str,
) -> Result<Vec<ClaimInspection>, OrbitError> {
    let mut states = Vec::new();
    for row in rows.claims_for_task(task_id)? {
        let claim = decode_claim(&row.payload_json)?;
        if claim.task_id == task_id {
            states.push(hydrated_claim_state(rows, claim)?);
        }
    }
    Ok(states)
}

/// Every claim. Reads the immutable sidecars once each, rather than one query
/// per claim.
fn claim_states(rows: PartitionRows<'_>) -> Result<Vec<ClaimInspection>, OrbitError> {
    let payloads = |kind| -> Result<BTreeMap<String, String>, OrbitError> {
        Ok(rows
            .of_kind(kind)?
            .into_iter()
            .map(|row| (row.row_id, row.payload_json))
            .collect())
    };
    let attribution = payloads(HANDOFF_SETTLEMENT)?;
    let evidence = payloads(LEAF_RUN_EVIDENCE)?;
    let late_effort = payloads(LATE_LEAF_EFFORT)?;
    let late_crew = payloads(LATE_LEAF_CREW)?;
    let late_model = payloads(LATE_LEAF_MODEL)?;
    let observations = payloads(LEAF_OBSERVATION)?;
    let leaf_invocations = payloads(LEAF_INVOCATIONS)?;
    rows.of_kind_with_related(CLAIM, STATE)?
        .into_iter()
        .map(|(row, state)| {
            let claim = decode(&row.payload_json)?;
            let mut state = claim_state_from_payload(claim, state.as_deref())?;
            if let Some(payload) = attribution.get(&state.claim.claim_id) {
                attach_handoff_settlement(&mut state, payload)?;
            }
            if let Some(payload) = late_effort.get(&state.claim.claim_id) {
                attach_late_leaf_effort(&mut state, payload)?;
            }
            if let Some(payload) = late_crew.get(&state.claim.claim_id) {
                attach_late_leaf_crew(&mut state, payload)?;
            }
            if let Some(payload) = late_model.get(&state.claim.claim_id) {
                attach_late_leaf_model(&mut state, payload)?;
            }
            if let Some(payload) = evidence.get(&state.claim.claim_id) {
                state.leaf_run_evidence = Some(decode(payload)?);
            }
            if let Some(payload) = observations.get(&state.claim.claim_id) {
                state.leaf_observation = Some(decode(payload)?);
            }
            if let Some(payload) = leaf_invocations.get(&state.claim.claim_id) {
                state.leaf_invocations = Some(decode(payload)?);
            }
            Ok(state)
        })
        .collect()
}

fn hydrated_claim_state(
    rows: PartitionRows<'_>,
    claim: ExecutionClaim,
) -> Result<ClaimInspection, OrbitError> {
    let claim_id = claim.claim_id.clone();
    let payload = |kind| -> Result<Option<String>, OrbitError> {
        Ok(rows.find(kind, &claim_id)?.map(|row| row.payload_json))
    };
    let mut state = claim_state_from_payload(claim, payload(STATE)?.as_deref())?;
    if let Some(attribution) = payload(HANDOFF_SETTLEMENT)? {
        attach_handoff_settlement(&mut state, &attribution)?;
    }
    if let Some(report) = payload(LATE_LEAF_EFFORT)? {
        attach_late_leaf_effort(&mut state, &report)?;
    }
    if let Some(report) = payload(LATE_LEAF_CREW)? {
        attach_late_leaf_crew(&mut state, &report)?;
    }
    if let Some(report) = payload(LATE_LEAF_MODEL)? {
        attach_late_leaf_model(&mut state, &report)?;
    }
    state.leaf_run_evidence = payload(LEAF_RUN_EVIDENCE)?
        .map(|payload| decode(&payload))
        .transpose()?;
    state.leaf_observation = payload(LEAF_OBSERVATION)?
        .map(|payload| decode(&payload))
        .transpose()?;
    state.leaf_invocations = payload(LEAF_INVOCATIONS)?
        .map(|payload| decode(&payload))
        .transpose()?;
    Ok(state)
}

/// Projection only: mutations keep reading/writing the compatible lifecycle
/// row, and neither old nor new lifecycle rewrites can discard attribution.
fn attach_handoff_settlement(state: &mut ClaimInspection, payload: &str) -> Result<(), OrbitError> {
    let settlement: ClaimSettlementRecord = decode(payload)?;
    if settlement.kind != ClaimSettlementKind::Handoff
        || state
            .settlement
            .as_ref()
            .is_some_and(|existing| existing != &settlement)
    {
        return Err(invalid("inconsistent handoff settlement attribution"));
    }
    state.settlement = Some(settlement);
    Ok(())
}

/// Both the batched inspection and a single-claim read reconstruct legacy
/// claims without a lifecycle row and refresh the authoritative claim payload.
fn claim_state_from_payload(
    claim: ExecutionClaim,
    payload: Option<&str>,
) -> Result<ClaimInspection, OrbitError> {
    let mut state = match payload {
        Some(payload) => decode_state(payload)?,
        None => {
            let created = chrono::DateTime::parse_from_rfc3339(&claim.reservation_expires_at)
                .map_err(|e| OrbitError::Store(e.to_string()))?
                - chrono::Duration::seconds(ADMISSION_RESERVATION_TTL_SECONDS.into());
            ClaimInspection {
                claim: claim.clone(),
                bound_run: None,
                created_at: created.to_rfc3339(),
                updated_at: created.to_rfc3339(),
                last_event: "claimed".into(),
                age_seconds: None,
                unresolved_merge_intent: None,
                landing_invalidated: false,
                release: None,
                preserved_candidate: None,
                settlement: None,
                steering: None,
                leaf_run_evidence: None,
                late_leaf_effort: None,
                late_leaf_model: None,
                leaf_observation: None,
                leaf_invocations: None,
            }
        }
    };
    state.claim = claim;
    state.age_seconds = chrono::DateTime::parse_from_rfc3339(&state.created_at)
        .ok()
        .map(|created| {
            (Utc::now() - created.with_timezone(&Utc))
                .num_seconds()
                .max(0)
        });
    Ok(state)
}

/// A hook run when a claim read starts on its rows, so a test can hold the
/// read there while a writer enters the boundary.
#[cfg(test)]
pub(crate) mod claim_read_checkpoint {
    use std::cell::RefCell;

    thread_local! {
        static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    /// Run `hook` once, in the next claim read on this thread.
    pub(crate) fn set(hook: impl FnOnce() + 'static) {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    pub(super) fn run() {
        if let Some(hook) = HOOK.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
    }
}

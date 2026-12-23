use chrono::Utc;
use orbit_common::OrbitError;

use super::codec::{
    CLAIM, HANDOFF_SETTLEMENT, LATE_LEAF_CREW, LATE_LEAF_EFFORT, LATE_LEAF_MODEL, LEAF_OBSERVATION,
    LEAF_RUN_EVIDENCE, STATE,
};
use super::late_effort::{attach_late_leaf_crew, attach_late_leaf_effort, attach_late_leaf_model};
use super::{decode, decode_state, invalid};
use crate::claim::TaskCoordination;
use crate::claim::admission::decode_claim;
use crate::contract::*;

impl TaskCoordination {
    /// Strictly read-only: an interrupted commit requires explicit journal recovery
    /// or an ordinary operational read first. Inspection never performs that repair.
    pub fn inspect_execution_claims(&self) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.inspect_locked(|| self.claim_states_locked())
    }

    /// Strictly read-only counterpart of [`Self::resolve_live_execution_claims`]:
    /// reads only claims whose phase protects a footprint, refusing if an
    /// interrupted commit is pending recovery.
    pub fn inspect_live_execution_claims(&self) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.inspect_locked(|| self.live_claim_states_locked())
    }

    /// Strictly read-only counterpart of [`Self::resolve_task_execution_claims`]:
    /// reads only one task's claims, refusing if an interrupted commit is
    /// pending recovery.
    pub fn inspect_task_execution_claims(
        &self,
        task_id: &str,
    ) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.inspect_locked(|| self.task_claim_states_locked(task_id))
    }

    /// Observational counterpart of [`Self::inspect_task_execution_claims`]:
    /// reads one task's claims from the settled SQLite state without acquiring
    /// the task-commit boundary lock or checking pending commit recovery.
    pub fn observe_task_execution_claims(
        &self,
        task_id: &str,
    ) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.task_claim_states_locked(task_id)
    }

    /// [ORB-12575] The ordinary-participant counterpart of
    /// [`Self::inspect_execution_claims`]: the same claim states, read inside
    /// the boundary so an interrupted commit is replayed first exactly as every
    /// other runtime read does. Live commands that merely consult claims (job
    /// resume) take this route; `orbit doctor` keeps the non-repairing read.
    pub fn resolve_execution_claims(&self) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.boundary.enter_ordinary(|| self.claim_states_locked())
    }

    /// Ordinary-participant read of claims whose phase protects a footprint,
    /// settling any pending commit before reading the protecting-phase index.
    pub fn resolve_live_execution_claims(&self) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.boundary
            .enter_ordinary(|| self.live_claim_states_locked())
    }

    /// Ordinary-participant read of one task's claims, settling any pending
    /// commit before reading the per-task claim index.
    pub fn resolve_task_execution_claims(
        &self,
        task_id: &str,
    ) -> Result<Vec<ClaimInspection>, OrbitError> {
        self.boundary
            .enter_ordinary(|| self.task_claim_states_locked(task_id))
    }

    /// [ORB-15962] One claim's state, read inside the boundary like
    /// [`Self::resolve_execution_claims`]. Claim and lifecycle rows outlive
    /// the mutation receipts that settlement prunes.
    pub fn execution_claim_state(
        &self,
        claim_id: &str,
    ) -> Result<Option<ClaimInspection>, OrbitError> {
        self.boundary.enter_ordinary(|| {
            self.boundary
                .task_coordination_row(CLAIM, claim_id)?
                .map(|row| self.hydrated_claim_state(decode(&row.payload_json)?))
                .transpose()
        })
    }

    /// Caller holds the boundary and has already settled or excluded a
    /// pending commit. Reads only footprint-protecting claims via the v90
    /// partial index and hydrates each claim's sidecar rows by `claim_id`.
    pub(in crate::claim) fn live_claim_states_locked(
        &self,
    ) -> Result<Vec<ClaimInspection>, OrbitError> {
        let mut states = Vec::new();
        for row in self.boundary.execution_claim_rows_protecting_footprint()? {
            let claim = decode_claim(&row.payload_json)?;
            if claim.phase.protects_footprint() {
                states.push(self.hydrated_claim_state(claim)?);
            }
        }
        Ok(states)
    }

    /// Caller holds the boundary and has already settled or excluded a
    /// pending commit. Reads only one task's claims via the v90 expression
    /// index and hydrates each claim's sidecar rows by `claim_id`.
    pub(in crate::claim) fn task_claim_states_locked(
        &self,
        task_id: &str,
    ) -> Result<Vec<ClaimInspection>, OrbitError> {
        let mut states = Vec::new();
        for row in self.boundary.execution_claim_rows_for_task(task_id)? {
            let claim = decode_claim(&row.payload_json)?;
            if claim.task_id == task_id {
                states.push(self.hydrated_claim_state(claim)?);
            }
        }
        Ok(states)
    }

    /// Caller holds the boundary and has already settled or excluded a
    /// pending commit.
    pub(in crate::claim) fn claim_states_locked(&self) -> Result<Vec<ClaimInspection>, OrbitError> {
        // Read the immutable sidecars once, rather than one query per claim.
        let attribution: std::collections::BTreeMap<_, _> = self
            .boundary
            .task_coordination_rows(self.boundary.workspace_id(), HANDOFF_SETTLEMENT)?
            .into_iter()
            .map(|row| (row.row_id, row.payload_json))
            .collect();
        let evidence: std::collections::BTreeMap<_, _> = self
            .boundary
            .task_coordination_rows(self.boundary.workspace_id(), LEAF_RUN_EVIDENCE)?
            .into_iter()
            .map(|row| (row.row_id, row.payload_json))
            .collect();
        let late_effort: std::collections::BTreeMap<_, _> = self
            .boundary
            .task_coordination_rows(self.boundary.workspace_id(), LATE_LEAF_EFFORT)?
            .into_iter()
            .map(|row| (row.row_id, row.payload_json))
            .collect();
        let late_crew: std::collections::BTreeMap<_, _> = self
            .boundary
            .task_coordination_rows(self.boundary.workspace_id(), LATE_LEAF_CREW)?
            .into_iter()
            .map(|row| (row.row_id, row.payload_json))
            .collect();
        let late_model: std::collections::BTreeMap<_, _> = self
            .boundary
            .task_coordination_rows(self.boundary.workspace_id(), LATE_LEAF_MODEL)?
            .into_iter()
            .map(|row| (row.row_id, row.payload_json))
            .collect();
        let observations: std::collections::BTreeMap<_, _> = self
            .boundary
            .task_coordination_rows(self.boundary.workspace_id(), LEAF_OBSERVATION)?
            .into_iter()
            .map(|row| (row.row_id, row.payload_json))
            .collect();
        self.boundary
            .task_coordination_rows_with_related_payload(CLAIM, STATE)?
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
                Ok(state)
            })
            .collect()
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

    fn inspect_locked<T>(
        &self,
        op: impl FnOnce() -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        self.boundary.with_inspection("inspection", || {
            if self.boundary.interrupted_commit()? {
                return Err(invalid(
                    "claim inspection unavailable until pending commit is recovered",
                ));
            }
            op()
        })
    }

    fn hydrated_claim_state(&self, claim: ExecutionClaim) -> Result<ClaimInspection, OrbitError> {
        let claim_id = claim.claim_id.clone();
        let mut state = self.claim_state(claim)?;
        if let Some(attribution) = self
            .boundary
            .task_coordination_row(HANDOFF_SETTLEMENT, &claim_id)?
        {
            attach_handoff_settlement(&mut state, &attribution.payload_json)?;
        }
        if let Some(report) = self
            .boundary
            .task_coordination_row(LATE_LEAF_EFFORT, &claim_id)?
        {
            attach_late_leaf_effort(&mut state, &report.payload_json)?;
        }
        if let Some(report) = self
            .boundary
            .task_coordination_row(LATE_LEAF_CREW, &claim_id)?
        {
            attach_late_leaf_crew(&mut state, &report.payload_json)?;
        }
        if let Some(report) = self
            .boundary
            .task_coordination_row(LATE_LEAF_MODEL, &claim_id)?
        {
            attach_late_leaf_model(&mut state, &report.payload_json)?;
        }
        state.leaf_run_evidence = self
            .boundary
            .task_coordination_row(LEAF_RUN_EVIDENCE, &claim_id)?
            .map(|row| decode(&row.payload_json))
            .transpose()?;
        state.leaf_observation = self
            .boundary
            .task_coordination_row(LEAF_OBSERVATION, &claim_id)?
            .map(|row| decode(&row.payload_json))
            .transpose()?;
        Ok(state)
    }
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
                - chrono::Duration::seconds(
                    crate::claim::admission::ADMISSION_RESERVATION_TTL_SECONDS.into(),
                );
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

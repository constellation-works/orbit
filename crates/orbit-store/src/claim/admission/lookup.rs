//! Receipt and execution-claim reads, and the admission lookup built on them.

use orbit_common::OrbitError;

use super::{RECEIPT_KIND, StoredReceipt, receipt_key};
use crate::claim::TaskCoordination;
use crate::claim::lifecycle::codec;
use crate::contract::*;

impl<B: std::ops::Deref<Target = crate::boundary::TaskCommitBoundary>> TaskCoordination<B> {
    /// Narrow in SQL by the indexed task id before decoding; keep the exact
    /// task and phase checks because a payload may mention the task in
    /// another field as well, and a settled claim shares the id.
    pub(crate) fn protecting_claim_for_task(
        &self,
        task_id: &str,
    ) -> Result<Option<ExecutionClaim>, OrbitError> {
        for row in self
            .boundary
            .enter_ordinary(|| self.boundary.execution_claim_rows_for_task(task_id))?
        {
            let claim: ExecutionClaim = decode_claim(&row.payload_json)?;
            if claim.task_id == task_id && claim.phase.protects_footprint() {
                return Ok(Some(claim));
            }
        }
        Ok(None)
    }
}

impl TaskCoordination {
    pub(super) fn receipt_row(
        &self,
        machine: &str,
        request: &str,
    ) -> Result<Option<TaskCoordinationRow>, OrbitError> {
        let key = receipt_key(machine, request)?;
        self.boundary.coordination_row(RECEIPT_KIND, &key)
    }

    pub fn execution_claims(&self) -> Result<Vec<ExecutionClaim>, OrbitError> {
        self.boundary.enter_ordinary(|| {
            self.boundary
                .coordination_rows(codec::CLAIM)?
                .iter()
                .map(|row| codec::decode(&row.payload_json))
                .collect()
        })
    }

    /// Claims whose phase protects a footprint, in `row_id` order.
    ///
    /// The statement reads the v90 protecting-phase index. Every caller
    /// re-checks [`ExecutionClaimPhase::protects_footprint`] after decode;
    /// census then keeps only `Claimed` and `Running`.
    pub(crate) fn footprint_protecting_claims(&self) -> Result<Vec<ExecutionClaim>, OrbitError> {
        self.boundary.enter_ordinary(|| {
            Ok(self
                .boundary
                .execution_claim_rows_protecting_footprint()?
                .iter()
                .map(|row| decode_claim(&row.payload_json))
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .filter(|claim| claim.phase.protects_footprint())
                .collect())
        })
    }

    /// Protecting claims for this partition (for workspace-local footprint
    /// guards) together with protecting claims across all partitions on this
    /// host (for machine-wide perf-lane serialization), each claim decoded once.
    pub(crate) fn partition_and_host_protecting_claims(
        &self,
    ) -> Result<(Vec<ExecutionClaim>, Vec<ExecutionClaim>), OrbitError> {
        self.boundary.enter_ordinary(|| {
            let mut local = Vec::new();
            let mut host = Vec::new();
            for (workspace_id, row) in self
                .boundary
                .host_execution_claim_rows_protecting_footprint()?
            {
                let claim: ExecutionClaim = decode_claim(&row.payload_json)?;
                if !claim.phase.protects_footprint() {
                    continue;
                }
                if workspace_id == self.boundary.workspace_id() {
                    local.push(claim.clone());
                }
                host.push(claim);
            }
            Ok((local, host))
        })
    }

    /// One claim by its indexed identity, after settling any pending commit.
    fn execution_claim(&self, claim_id: &str) -> Result<Option<ExecutionClaim>, OrbitError> {
        self.boundary
            .coordination_row(codec::CLAIM, claim_id)?
            .map(|row| codec::decode(&row.payload_json))
            .transpose()
    }

    /// Reconciliation does not reapply old binary or ship compatibility checks.
    /// The caller must authenticate and authorize the identity on every call.
    ///
    /// A pure read, so it shares the boundary with ordinary participants: a
    /// receipt and its claim are published together by an admission, which
    /// excludes this read until both have landed.
    pub fn lookup_admission(
        &self,
        identity: &AdmissionIdentity,
        request_id: &str,
    ) -> Result<AdmissionLookup, OrbitError> {
        self.boundary.enter_ordinary(|| {
            let Some(row) = self.receipt_row(&identity.location().machine_id, request_id)? else {
                return Ok(AdmissionLookup::NotFound);
            };
            match codec::decode::<StoredReceipt>(&row.payload_json)? {
                StoredReceipt::Tombstone { .. } => Ok(AdmissionLookup::Expired),
                StoredReceipt::Full { receipt } => {
                    let current_claim = match &receipt.claim {
                        None => None,
                        Some(original) => self.execution_claim(&original.claim_id)?,
                    };
                    Ok(AdmissionLookup::Found {
                        receipt,
                        current_claim: current_claim.map(Box::new),
                    })
                }
            }
        })
    }
}

/// Decode one execution-claim payload. The indexed claim reads go through
/// here, so a test can count what one task write or footprint guard decodes.
pub(in super::super) fn decode_claim(payload: &str) -> Result<ExecutionClaim, OrbitError> {
    #[cfg(test)]
    CLAIM_DECODES.with(|decodes| decodes.set(decodes.get() + 1));
    codec::decode(payload)
}

#[cfg(test)]
thread_local! {
    static CLAIM_DECODES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Execution-claim payloads decoded on this thread by the indexed claim reads.
#[cfg(test)]
pub(crate) fn claim_decodes() -> u64 {
    CLAIM_DECODES.with(|decodes| decodes.get())
}

/// Zero [`claim_decodes`] for the next measured call.
#[cfg(test)]
pub(crate) fn reset_claim_decodes() {
    CLAIM_DECODES.with(|decodes| decodes.set(0));
}

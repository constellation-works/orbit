//! Explicit admission receipt maintenance; tombstone identities never expire.

use orbit_common::OrbitError;
use std::collections::BTreeSet;

use super::{RECEIPT_KIND, StoredReceipt, TaskCoordination, digest};
use crate::claim::lifecycle::codec;
use crate::contract::{AdmissionReceiptMaintenance, AdmissionReceiptStorage, ExecutionClaimPhase};
use crate::repository::PartitionRows;

impl TaskCoordination {
    /// Read logical receipt counts and bytes without recovering interrupted
    /// commits. Like claim inspection, this diagnostic never repairs state and
    /// reads its rows from a snapshot with the locks released.
    pub fn inspect_admission_receipt_storage(&self) -> Result<AdmissionReceiptStorage, OrbitError> {
        let snapshot = self.boundary.with_inspection("receipt inspection", || {
            if self.boundary.interrupted_commit()? {
                return Err(OrbitError::Store(
                    "receipt inspection unavailable until pending commit is recovered".into(),
                ));
            }
            self.boundary.pinned_snapshot()
        })?;
        admission_receipt_storage(snapshot.partition_rows(self.boundary.workspace_id()))
    }

    /// Compact idle and settled receipts that no longer authorize a kept PR,
    /// atomically with admission and claim mutations. No identity is deleted.
    pub fn compact_admission_receipts(&self) -> Result<AdmissionReceiptMaintenance, OrbitError> {
        self.boundary.with_admission(|| {
            // Read lifecycle state under the same boundary as receipt updates.
            // Failed/revoked claims still need their original ship contract to
            // authorize external settlement of a PR they kept, even without an
            // accepted handoff. Malformed state fails before any compaction.
            let compactable_claims: BTreeSet<_> = self
                .claim_states_locked()?
                .into_iter()
                .filter(|state| {
                    !state.claim.phase.is_unsettled()
                        && !(matches!(
                            state.claim.phase,
                            ExecutionClaimPhase::Failed | ExecutionClaimPhase::Revoked
                        ) && state
                            .preserved_candidate
                            .as_ref()
                            .is_some_and(|kept| kept.candidate.pull_request.is_some()))
                })
                .map(|state| state.claim.claim_id)
                .collect();
            let mut compacted = Vec::new();
            for existing in self
                .boundary
                .task_coordination_rows(self.boundary.workspace_id(), RECEIPT_KIND)?
            {
                let StoredReceipt::Full { receipt } = codec::decode(&existing.payload_json)? else {
                    continue;
                };
                if let Some(original) = &receipt.claim {
                    // Missing is not proof of settlement.
                    if !compactable_claims.contains(&original.claim_id) {
                        continue;
                    }
                }
                let tombstone = StoredReceipt::Tombstone {
                    machine_id: receipt.machine_id,
                    request_id: receipt.request.request_id.clone(),
                    input_digest: digest(&receipt.request)?,
                };
                compacted.push(codec::row(RECEIPT_KIND, &existing.row_id, &tombstone)?);
            }
            self.boundary
                .upsert_sql_task_coordination_rows(&compacted)?;
            Ok(AdmissionReceiptMaintenance {
                compacted_receipts: compacted.len() as u64,
                storage: admission_receipt_storage(
                    self.boundary
                        .snapshot()?
                        .partition_rows(self.boundary.workspace_id()),
                )?,
            })
        })
    }
}

fn admission_receipt_storage(
    rows: PartitionRows<'_>,
) -> Result<AdmissionReceiptStorage, OrbitError> {
    let mut usage = AdmissionReceiptStorage::default();
    for row in rows.of_kind(RECEIPT_KIND)? {
        let category = match codec::decode::<StoredReceipt>(&row.payload_json)? {
            StoredReceipt::Full { .. } => &mut usage.full_receipts,
            StoredReceipt::Tombstone { .. } => &mut usage.tombstones,
        };
        category.count += 1;
        category.logical_payload_bytes += row.payload_json.len() as u64;
    }
    for row in rows.of_kind(codec::RECEIPT)? {
        usage.claim_mutation_receipts.count += 1;
        usage.claim_mutation_receipts.logical_payload_bytes += row.payload_json.len() as u64;
    }
    Ok(usage)
}

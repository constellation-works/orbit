//! CI observations retained under the claim commit boundary.
//!
//! The current claim check and queue-or-retain decision run in one exclusive
//! section. A protecting claim queues the receipt for settlement. Otherwise
//! the artifact commits through the claim boundary (and marks any row queued
//! earlier applied), even if settlement finished after the sweep observed the
//! claim but before it submitted the receipt.

use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_types::task::TaskArtifact;

use super::TaskCommitBoundary;
use crate::contract::{
    BranchObservationOutcome, ClaimCommitEffects, ClaimEvidence, DEFERRED_BRANCH_OBSERVATION_KIND,
    DeferredBranchObservation, TaskCoordinationCommitOutcome, TaskCoordinationCommitParams,
    TaskCoordinationRow,
};
use crate::repository::task_bundle::normalize_v2_artifact_path;

// Owner writes that skip `update_task` (ORB-15295). The claim commit path keeps
// the manifest entry and blob, the envelope rewrite and `updated_at`, and the
// task index replacement. Not carried over, because an observation of an
// artifact and optionally a comment does not need them:
// - lexical search refresh at this layer: the core seam that retains a
//   receipt refreshes the index (artifact paths and comments are indexed
//   fields); a receipt deferred to claim settlement lands inside that
//   settlement's claim commit, and the core claim seam re-indexes the
//   task from its settled row before the settlement returns;
// - history entries and status-transition effects: `update_task` adds none
//   without a status or field change;
// - `resume_evidence_hold`: only System or Operator writers satisfy review
//   evidence, and an observation carries neither;
// - the in-memory `TaskUpdated` event: read only by session event listings.
// Differences that remain are the blob layout and the recorded creator/origin.

impl TaskCommitBoundary {
    /// Queue or retain one observation under the same exclusive boundary as
    /// claim settlement. Retries retain one artifact. Only a deferred receipt
    /// owns a coordination row.
    pub(crate) fn record_deferred_branch_observation(
        &self,
        observation: &DeferredBranchObservation,
    ) -> Result<BranchObservationOutcome, OrbitError> {
        orbit_types::task::validate_orb_task_id(&observation.task_id)?;
        if observation.content.is_empty() {
            return Err(OrbitError::InvalidInput(
                "deferred branch observation requires content".into(),
            ));
        }
        let mut stored = observation.clone();
        stored.schema_version = 1;
        stored.applied = false;
        stored.artifact_path = normalize_v2_artifact_path(&observation.artifact_path)?;
        self.with_admission(|| {
            let protecting = self.protecting_claim_for_task(&stored.task_id)?;
            stored.claiming_run_id = protecting
                .as_ref()
                .map(|claim| claim.run_context.run_id.clone());
            let digest = sha256_hex(stored.content.as_bytes());
            let mut row = TaskCoordinationRow {
                kind: DEFERRED_BRANCH_OBSERVATION_KIND.to_string(),
                row_id: format!("{}:{digest}", stored.task_id),
                payload_json: String::new(),
            };
            if let Some(claim) = protecting {
                row.payload_json = encode_observation(&stored)?;
                self.insert_or_revive(&row)?;
                return Ok(BranchObservationOutcome::Deferred {
                    claiming_run_id: claim.run_context.run_id,
                });
            }

            let existing =
                self.store
                    .task_coordination_row(&self.workspace_id, &row.kind, &row.row_id)?;
            let recorded = self.artifact_recorded(&stored.task_id, &stored.artifact_path)?;
            let comment_recorded = self.comment_recorded(&stored)?;
            let queued_unapplied = match &existing {
                Some(row) => {
                    !serde_json::from_str::<DeferredBranchObservation>(&row.payload_json)
                        .map_err(|error| OrbitError::Store(error.to_string()))?
                        .applied
                }
                None => false,
            };
            if recorded && comment_recorded && !queued_unapplied {
                return Ok(BranchObservationOutcome::Retained);
            }
            // The content-addressed artifact path is the idempotence key for a
            // direct retention, so only a previously queued row is marked
            // applied; a fresh receipt leaves no row to grow with history.
            let params = TaskCoordinationCommitParams {
                task_id: stored.task_id.clone(),
                actor: "system:ci_failure_sweep".into(),
                ..Default::default()
            };
            let mut effects = ClaimCommitEffects::default();
            if !comment_recorded {
                effects.observation_comments.extend(stored.comment.clone());
            }
            if let Some(existing) = existing {
                stored.applied = true;
                row.payload_json = encode_observation(&stored)?;
                effects.replacements.push((existing, row));
            }
            let evidence = ClaimEvidence {
                artifacts: if recorded {
                    Vec::new()
                } else {
                    vec![TaskArtifact::from_text(
                        stored.artifact_path,
                        stored.content,
                    )]
                },
                ..Default::default()
            };
            match self.commit_locked_effects(
                &params,
                &mut |_| Ok(params.rows.clone()),
                &effects,
                &evidence,
                None,
            )? {
                TaskCoordinationCommitOutcome::Committed(_) => {
                    Ok(BranchObservationOutcome::Retained)
                }
                outcome => Err(OrbitError::Store(format!(
                    "CI observation retention did not commit: {outcome:?}"
                ))),
            }
        })
    }

    /// Copy this task's unapplied observations onto `evidence` and mark those
    /// rows applied. Caller holds the admission section and commits `effects`
    /// with `evidence` in the same claim mutation.
    pub(crate) fn attach_deferred_branch_observations(
        &self,
        task_id: &str,
        evidence: &mut ClaimEvidence,
        effects: &mut ClaimCommitEffects,
    ) -> Result<(), OrbitError> {
        let rows = self.store.task_coordination_rows_with_prefix(
            &self.workspace_id,
            DEFERRED_BRANCH_OBSERVATION_KIND,
            &format!("{task_id}:"),
        )?;
        for row in rows {
            let observation: DeferredBranchObservation = serde_json::from_str(&row.payload_json)
                .map_err(|error| OrbitError::Store(error.to_string()))?;
            if observation.applied || observation.task_id != task_id {
                continue;
            }
            let path = normalize_v2_artifact_path(&observation.artifact_path)?;
            let content = observation.content.clone();
            let conflicts = evidence.artifacts.iter().any(|artifact| {
                artifact.path == path && artifact.content.as_slice() != content.as_bytes()
            });
            if conflicts {
                orbit_common::tracing::warn!(
                    task_id,
                    path = %path,
                    "deferred CI observation conflicts with claim evidence; left unapplied"
                );
                continue;
            }
            let present = evidence
                .artifacts
                .iter()
                .any(|artifact| artifact.path == path);
            if !present {
                evidence
                    .artifacts
                    .push(TaskArtifact::from_text(path, content));
            }
            if !self.comment_recorded(&observation)? {
                effects
                    .observation_comments
                    .extend(observation.comment.clone());
            }
            let mut applied = observation;
            applied.applied = true;
            let payload = serde_json::to_string(&applied)
                .map_err(|error| OrbitError::Store(error.to_string()))?;
            effects.replacements.push((
                row.clone(),
                TaskCoordinationRow {
                    kind: row.kind,
                    row_id: row.row_id,
                    payload_json: payload,
                },
            ));
        }
        Ok(())
    }

    /// Caller holds the exclusive admission section, so no settlement or
    /// receipt insertion can change this row between its read and write.
    fn insert_or_revive(&self, incoming: &TaskCoordinationRow) -> Result<(), OrbitError> {
        let Some(existing) = self.store.task_coordination_row(
            &self.workspace_id,
            &incoming.kind,
            &incoming.row_id,
        )?
        else {
            return self
                .store
                .insert_task_coordination_row(&self.workspace_id, incoming, None);
        };
        let observation: DeferredBranchObservation =
            serde_json::from_str(&existing.payload_json)
                .map_err(|error| OrbitError::Store(error.to_string()))?;
        let incoming_observation: DeferredBranchObservation =
            serde_json::from_str(&incoming.payload_json)
                .map_err(|error| OrbitError::Store(error.to_string()))?;
        if !observation.applied
            || (self.artifact_recorded(&observation.task_id, &observation.artifact_path)?
                && self.comment_recorded(&incoming_observation)?)
        {
            return Ok(());
        }
        if self.store.replace_task_coordination_payload(
            &self.workspace_id,
            &existing,
            &incoming.payload_json,
        )? {
            Ok(())
        } else {
            Err(OrbitError::Store(
                "deferred branch observation changed inside the commit boundary".into(),
            ))
        }
    }

    /// Comments are append-only, so one present once stays recorded. Rows in a
    /// settlement carry different receipts and so different comments.
    fn comment_recorded(
        &self,
        observation: &DeferredBranchObservation,
    ) -> Result<bool, OrbitError> {
        let Some(message) = &observation.comment else {
            return Ok(true);
        };
        let bundle = match self
            .bundle_store
            .read_bundle_lightweight(&observation.task_id)
        {
            Ok(bundle) => bundle,
            Err(OrbitError::NotFound { .. }) => return Ok(false),
            Err(error) => return Err(error),
        };
        Ok(bundle.comments.iter().any(|row| row.body == *message))
    }

    fn artifact_recorded(&self, task_id: &str, path: &str) -> Result<bool, OrbitError> {
        let bundle = match self.bundle_store.read_bundle_lightweight(task_id) {
            Ok(bundle) => bundle,
            Err(OrbitError::NotFound { .. }) => return Ok(false),
            Err(error) => return Err(error),
        };
        let Some(manifest) = bundle.artifact_manifest else {
            return Ok(false);
        };
        let path = normalize_v2_artifact_path(path)?;
        Ok(manifest.files.iter().any(|file| {
            normalize_v2_artifact_path(&file.path).ok().as_deref() == Some(path.as_str())
        }))
    }
}

fn encode_observation(observation: &DeferredBranchObservation) -> Result<String, OrbitError> {
    serde_json::to_string(observation).map_err(|error| OrbitError::Store(error.to_string()))
}

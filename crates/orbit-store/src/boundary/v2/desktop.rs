//! Desktop mutations share the existing task bundle journal and commit point.

use orbit_types::task::{CrewSource, DesktopMutationReceipt, TaskDecision};

use super::*;
use crate::contract::{AtomicTaskMutationOutcome, DesktopTaskMutationParams};
use crate::driver::file::task_bundle::PendingWriteGuard;

impl TaskV2Store {
    pub fn read_desktop_task(
        &self,
        id: &str,
    ) -> Result<crate::contract::DesktopTaskRead, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        self.ensure_recovered()?;
        let bundle = self.read_existing_bundle(id)?;
        let revision = revision(&bundle)?;
        let comments = bundle
            .comments
            .iter()
            .cloned()
            .map(super::sidecars::task_comment_from_row)
            .collect();
        let history = super::sidecars::task_history_from_events(bundle.events.clone());
        let artifacts = bundle
            .artifact_manifest
            .as_ref()
            .map(|manifest| manifest.files.clone())
            .unwrap_or_default();
        let task = super::task_from_bundle(bundle);
        let readonly = self.registry.is_read_only()?
            || fs::metadata(self.bundle_store.bundle_path(id)?)?
                .permissions()
                .readonly();
        let write_disabled_reason = if readonly {
            Some("task storage is read-only".into())
        } else if let Some(boundary) = &self.coordination {
            match boundary.inspect_task_execution_claims(id) {
                Ok(claims) => claims
                    .iter()
                    .find(|claim| claim.claim.phase.protects_footprint())
                    .map(|claim| active_claim_reason(&claim.claim)),
                Err(error) => Some(error.to_string()),
            }
        } else {
            None
        };
        Ok(crate::contract::DesktopTaskRead {
            write_disabled_reason,
            task,
            revision,
            comments,
            history,
            artifacts,
        })
    }

    pub fn desktop_task_revision(&self, id: &str) -> Result<String, OrbitError> {
        self.ensure_recovered()?;
        revision(&self.read_existing_bundle(id)?)
    }
    pub fn apply_desktop_task_mutation(
        &self,
        id: &str,
        p: &DesktopTaskMutationParams,
    ) -> Result<AtomicTaskMutationOutcome, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        if self.registry.is_read_only()?
            || fs::metadata(self.bundle_store.bundle_path(id)?)?
                .permissions()
                .readonly()
        {
            return Err(OrbitError::Store(
                "desktop task storage is read-only".into(),
            ));
        }
        if p.actor.trim().is_empty()
            || p.request_id.is_empty()
            || p.request_id.len() > 128
            || !p
                .request_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            || p.payload_digest.len() != 64
        {
            return Err(OrbitError::InvalidInput(
                "invalid desktop request identity".into(),
            ));
        }
        reject_forged_grant(&p.append_history)?;
        self.with_task_lock(id, || {
            let mut b = self.read_existing_bundle(id)?;
            let history = super::sidecars::task_history_from_events(b.events.clone());
            for entry in history.iter().filter(|h| h.event == "desktop_mutation") {
                if let Some(receipt) = DesktopMutationReceipt::from_entry(entry, &p.request_id)
                    .map_err(|e| OrbitError::InvalidInput(e.to_string()))?
                {
                    if receipt.payload_digest != p.payload_digest {
                        return Err(OrbitError::InvalidInput(
                            "request identity reused with a different payload".into(),
                        ));
                    }
                    return Ok(AtomicTaskMutationOutcome::AlreadyApplied);
                }
            }
            if revision(&b)? != p.expected_revision {
                return Ok(AtomicTaskMutationOutcome::Stale);
            }
            let old_status = b.envelope.status;
            if let Some(v) = &p.fields.title {
                b.envelope.title = v.clone();
            }
            if let Some(v) = p.fields.priority {
                b.envelope.priority = v;
            }
            if let Some(v) = &p.fields.crew {
                b.envelope.crew = (!v.is_empty()).then(|| v.clone());
                b.envelope.crew_source = b.envelope.crew.as_ref().map(|_| CrewSource::Explicit);
            }
            if let Some(source) = &p.crew_source {
                b.envelope.crew_source = source.clone();
            }
            if let Some(v) = p.status {
                b.envelope.status = v;
            }
            let mut pending = PendingWriteGuard::begin(&self.bundle_store.bundle_path(id)?)?;
            if let Some(v) = &p.fields.description {
                self.bundle_store
                    .rewrite_document(id, TaskDocumentV2::Description, v)?;
            }
            if let Some(v) = &p.fields.acceptance_criteria {
                self.bundle_store.rewrite_document(
                    id,
                    TaskDocumentV2::Acceptance,
                    &render_acceptance(v),
                )?;
            }
            let now = Utc::now();
            let mut pending_events: Vec<TaskEventRowV2> = Vec::new();
            let mut pending_comments: Vec<TaskCommentRowV2> = Vec::new();
            if let Some(v) = &p.comment {
                pending_comments.push(TaskCommentRowV2 {
                    schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                    comment_id: format!("C-{:04}", next_sequence(&b.comments, "C-")),
                    at: now,
                    by: p.actor.clone(),
                    body: v.clone(),
                    operation_id: None,
                });
            }
            let approval =
                old_status == TaskStatus::Proposed && b.envelope.status == TaskStatus::Backlog;
            if approval {
                let approval = TaskEventRowV2 {
                    schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                    event_id: next_event_id(&b.events),
                    at: now,
                    by: p.actor.clone(),
                    event_type: "proposal_approved".into(),
                    note: None,
                    from_status: Some(old_status),
                    to_status: Some(b.envelope.status),
                    operation_id: None,
                    decision: None,
                    surface: None,
                    caller: None,
                };
                pending_events.push(approval.clone());
                b.events.push(approval);
            }
            for entry in &p.append_history {
                let event = TaskEventRowV2 {
                    schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                    event_id: next_event_id(&b.events),
                    at: entry.at,
                    by: entry.by.clone(),
                    event_type: entry.event.clone(),
                    note: entry.note.clone(),
                    from_status: entry.from_status,
                    to_status: entry.to_status,
                    operation_id: None,
                    decision: entry.decision.clone(),
                    surface: entry.surface,
                    caller: entry.caller.clone(),
                };
                pending_events.push(event.clone());
                b.events.push(event);
            }
            let event = TaskEventRowV2 {
                schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                event_id: next_event_id(&b.events),
                at: now,
                by: p.actor.clone(),
                event_type: "desktop_mutation".into(),
                note: Some(format!(
                    "desktop_request={} digest={}",
                    p.request_id, p.payload_digest
                )),
                from_status: (!approval && old_status != b.envelope.status).then_some(old_status),
                to_status: (!approval && old_status != b.envelope.status)
                    .then_some(b.envelope.status),
                operation_id: None,
                decision: Some(TaskDecision::DesktopMutation(DesktopMutationReceipt {
                    request_id: p.request_id.clone(),
                    payload_digest: p.payload_digest.clone(),
                })),
                surface: None,
                caller: None,
            };
            pending_events.push(event.clone());
            b.events.push(event);
            let context_files = b.envelope.context_files.clone();
            let creation_sealed_at = append_creation_grant(
                &mut b,
                &context_files,
                &[],
                &p.actor,
                now,
                &mut pending_events,
            )?;
            stamp_pending_events(
                &mut b.events,
                &mut pending_events,
                p.write_provenance.as_ref(),
            );
            self.bundle_store.append_events(id, &pending_events)?;
            self.bundle_store.append_comments(id, &pending_comments)?;
            b.envelope.updated_at = now;
            b.envelope.context_creation_sealed_at = creation_sealed_at;
            self.bundle_store.rewrite_envelope(id, &b.envelope)?;
            pending.finish();
            self.publish_task_index_and_lease_notices(&b.envelope, "desktop task mutation")?;
            Ok(AtomicTaskMutationOutcome::Applied)
        })
    }
}
fn revision(bundle: &TaskBundleV2) -> Result<String, OrbitError> {
    let bytes = serde_json::to_vec(&(
        &bundle.envelope,
        &bundle.description,
        &bundle.acceptance,
        &bundle.plan,
        &bundle.execution_summary,
        &bundle.events,
        &bundle.comments,
        &bundle.artifact_manifest,
    ))
    .map_err(|e| OrbitError::Store(e.to_string()))?;
    Ok(sha256_hex(&bytes))
}

/// Why an active claim refuses desktop writes, and the supported way out: a
/// claim-scoped mutation, never a status change. The task and claiming run are
/// named so a refusal can be traced without a second lookup.
pub(crate) fn active_claim_reason(claim: &crate::contract::ExecutionClaim) -> String {
    let identity = format!(
        " (task {}, run {})",
        claim.task_id, claim.run_context.run_id
    );
    match claim.phase {
        crate::contract::ExecutionClaimPhase::HandedOff => format!(
            "active execution claim requires a claim-scoped mutation{identity}: its handoff \
             awaits the owner's completion authority; land it through that authority, or revoke \
             the handoff and recover the claim from the owner's operator console"
        ),
        crate::contract::ExecutionClaimPhase::RepairPending => format!(
            "active execution claim requires a claim-scoped mutation{identity}: its landing \
             stopped on its base and an automatic repair is pending; let the repair re-hand it \
             off, or recover the claim from the owner's operator console"
        ),
        _ => format!(
            "active execution claim requires a claim-scoped mutation{identity}: its run is still \
             executing; wait for it to settle, or recover the claim from the owner's operator \
             console"
        ),
    }
}

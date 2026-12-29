//! Desktop mutations share the existing task bundle journal and commit point.

use orbit_types::task::{
    CrewSource, DesktopMutationReceipt, REVIEW_VERDICT_RECORDED_EVENT, TaskDecision,
};

use super::*;
use crate::claim::active_claim_reason;
use crate::contract::{AtomicTaskMutationOutcome, DesktopTaskMutationParams};
use crate::repository::task_bundle::{StatusWrite, history_entry_row};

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
            .map(super::task_comment_from_row)
            .collect();
        let history = super::task_history_from_events(bundle.events.clone());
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
        } else {
            match self.coordination.inspect_task_execution_claims(id) {
                Ok(claims) => claims
                    .iter()
                    .find(|claim| claim.claim.phase.protects_footprint())
                    .map(|claim| active_claim_reason(&claim.claim)),
                Err(error) => Some(error.to_string()),
            }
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
        self.apply_desktop(id, p, false)
    }

    /// [`Self::apply_desktop_task_mutation`] for a review verdict recorded
    /// while a `handed_off` claim protects the task: its comment and history
    /// only, never a field or a status.
    pub fn apply_claimed_desktop_review(
        &self,
        id: &str,
        p: &DesktopTaskMutationParams,
    ) -> Result<AtomicTaskMutationOutcome, OrbitError> {
        let fields = &p.fields;
        let edits = fields.title.is_some()
            || fields.description.is_some()
            || fields.acceptance_criteria.is_some()
            || fields.priority.is_some()
            || fields.crew.is_some()
            || fields.status.is_some();
        if edits
            || p.status.is_some()
            || p.crew_source.is_some()
            || p.append_history
                .iter()
                .any(|entry| entry.event != REVIEW_VERDICT_RECORDED_EVENT)
        {
            return Err(OrbitError::InvalidInput(
                "only a review verdict may be recorded under an execution claim".into(),
            ));
        }
        self.apply_desktop(id, p, true)
    }

    fn apply_desktop(
        &self,
        id: &str,
        p: &DesktopTaskMutationParams,
        claimed_review: bool,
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
        let apply = || {
            let mut b = self.read_existing_bundle(id)?;
            let history = super::task_history_from_events(b.events.clone());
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
            let status = StatusWrite::To {
                stored: &b,
                to: p.status.unwrap_or(old_status),
                answers_reopening: false,
            };
            let mut pending = self.bundle_store.begin_pending_write(id, status)?;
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
                    actor: p
                        .write_provenance
                        .as_ref()
                        .and_then(|write| write.actor.clone()),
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
                    actor: None,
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
                let event = history_entry_row(next_event_id(&b.events), entry, &entry.by);
                pending_events.push(event.clone());
                b.events.push(event);
            }
            let event = TaskEventRowV2 {
                actor: None,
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
            self.bundle_store
                .publish_pending_envelope(&mut pending, id, &b.envelope)?;
            pending.finish()?;
            self.publish_task_index(&b.envelope, "desktop task mutation")?;
            Ok(AtomicTaskMutationOutcome::Applied)
        };
        if claimed_review {
            self.with_task_handed_off_comment_lock(id, |_| apply())
        } else {
            self.with_task_lock(id, apply)
        }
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

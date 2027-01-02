use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{
    TASK_ARTIFACT_SCHEMA_VERSION, TaskCommentRowV2, TaskEventRowV2, TaskHistoryEntry, TaskHold,
    TaskHoldInput, TaskRelation, TaskRelationType, TaskStatus, normalize_task_tags,
    validate_os_tags,
};

use super::field::{
    DocumentOriginals, apply_envelope_fields, guard_claimed_hold, is_operator_hold_change,
};
use super::history::{
    OperatorClaimComment, append_comment_rows, append_history_entries, append_status_event,
    classify_operator_claim_comment, guard_claimed_post_deploy_owed, guard_expected_status,
    record_agent_attribution, record_document_events, record_event, starts_ordinary_work,
};
#[cfg(test)]
use super::pending_document_write_checkpoint;
use crate::contract::{
    AtomicTaskMutationOutcome, AtomicTaskMutationParams, TaskDocumentUpdateParams,
    TaskHistoryUpdateParams,
};
use crate::repository::task_bundle::{
    StatusWrite, TaskBundleV2, TaskDocumentV2, creation_state, event_row, history_entry_row,
    next_event_id, next_sequence, pending_done_resolves, render_acceptance, tags_changed_event,
};
use crate::task::creation_grant::{append_creation_grant, reject_forged_grant};
use crate::task::{TaskV2Store, stamp_pending_events};

impl TaskV2Store {
    pub(crate) fn record_merge_settlement_refusal(
        &self,
        id: &str,
        status: TaskStatus,
        note: String,
    ) -> Result<(), OrbitError> {
        let fields = TaskHistoryUpdateParams {
            actor: "system".into(),
            append_history: vec![
                TaskHistoryEntry::new(Utc::now(), "system", "merge_settlement_refused")
                    .with_note(Some(note)),
            ],
            expected_status: Some(vec![status]),
            ..Default::default()
        };
        self.with_task_comment_lock(id, |claimed| {
            self.write_task_history(id, &fields, None, claimed, None)
                .map(|_| ())
        })
    }

    pub fn apply_atomic_task_mutation(
        &self,
        id: &str,
        fields: &AtomicTaskMutationParams,
    ) -> Result<AtomicTaskMutationOutcome, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        if fields.actor.trim().is_empty()
            || fields.operation_id.trim().is_empty()
            || fields.event_type.trim().is_empty()
            || fields.history_summary.trim().is_empty()
            || fields.history_summary.chars().any(char::is_control)
            || fields.audit_note.trim().is_empty()
        {
            return Err(OrbitError::InvalidInput(
                "atomic task mutation requires actor, operation id, event type, a single-line history summary, and audit note"
                    .to_string(),
            ));
        }

        reject_forged_grant(&fields.append_history)?;
        self.with_task_lock(id, || {
            let mut bundle = self.read_existing_bundle(id)?;
            if bundle.events.iter().any(|event| {
                event.event_type == fields.event_type
                    && event.receipt() == Some(fields.operation_id.as_str())
            }) {
                return Ok(AtomicTaskMutationOutcome::AlreadyApplied);
            }
            if bundle.envelope.context_files != fields.expected_context_files
                || bundle.envelope.status != fields.expected_status
                || bundle.envelope.complexity != fields.expected_complexity
                || bundle.envelope.crew != fields.expected_crew
                || bundle.envelope.crew_source != fields.expected_crew_source
                || creation_state(&bundle).identity() != fields.expected_context_creation
            {
                return Ok(AtomicTaskMutationOutcome::Stale);
            }

            let tags = (!fields.add_tags.is_empty())
                .then(|| {
                    let mut tags = bundle.envelope.tags.clone();
                    tags.extend(fields.add_tags.iter().cloned());
                    let tags = normalize_task_tags(tags);
                    validate_os_tags(&tags).map(|()| tags)
                })
                .transpose()?;

            let status = StatusWrite::To {
                stored: &bundle,
                to: fields.status,
                answers_reopening: false,
            };
            let mut pending = self.bundle_store.begin_pending_write(id, status)?;
            let mut pending_events: Vec<TaskEventRowV2> = Vec::new();
            let mut pending_comments: Vec<TaskCommentRowV2> = Vec::new();
            let now = Utc::now();
            for entry in &fields.append_history {
                let event = TaskEventRowV2 {
                    from_status: None,
                    to_status: None,
                    surface: None,
                    caller: None,
                    ..history_entry_row(next_event_id(&bundle.events), entry, &fields.actor)
                };
                record_event(&mut bundle, &mut pending_events, event);
            }
            let status_changed = fields.status != bundle.envelope.status;
            let event = TaskEventRowV2 {
                from_status: status_changed.then_some(bundle.envelope.status),
                to_status: status_changed.then_some(fields.status),
                operation_id: Some(fields.operation_id.clone()),
                decision: fields.decision.clone(),
                ..event_row(
                    next_event_id(&bundle.events),
                    now,
                    &fields.actor,
                    fields.event_type.clone(),
                    Some(fields.history_summary.clone()),
                )
            };
            record_event(&mut bundle, &mut pending_events, event);
            let comment = TaskCommentRowV2 {
                actor: None,
                schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                comment_id: format!("C-{:04}", next_sequence(&bundle.comments, "C-")),
                at: now,
                by: fields.actor.clone(),
                body: fields.audit_note.clone(),
                operation_id: Some(fields.operation_id.clone()),
            };
            pending_comments.push(comment);
            let creation_sealed_at = append_creation_grant(
                &mut bundle,
                &fields.context_files,
                &[],
                &fields.actor,
                now,
                &mut pending_events,
            )?;
            bundle.envelope.context_files = fields.context_files.clone();
            for target in &fields.add_dependencies {
                let relation = TaskRelation {
                    relation_type: TaskRelationType::BlockedBy,
                    target: target.clone(),
                    regression: None,
                };
                if !bundle.envelope.relations.contains(&relation) {
                    bundle.envelope.relations.push(relation);
                }
            }
            if let Some(tags) = tags {
                if tags != bundle.envelope.tags {
                    let event = tags_changed_event(
                        &bundle,
                        &fields.actor,
                        now,
                        bundle.envelope.tags.clone(),
                        tags.clone(),
                    );
                    record_event(&mut bundle, &mut pending_events, event);
                }
                bundle.envelope.tags = tags;
            }
            self.bundle_store.append_events(id, &pending_events)?;
            self.bundle_store.append_comments(id, &pending_comments)?;
            bundle.envelope.status = fields.status;
            bundle.envelope.complexity = Some(fields.complexity);
            bundle.envelope.crew = fields.crew.clone();
            bundle.envelope.crew_source = fields.crew_source.clone();
            bundle.envelope.updated_at = now;
            bundle.envelope.context_creation_sealed_at = creation_sealed_at;
            self.bundle_store
                .publish_pending_envelope(&mut pending, id, &bundle.envelope)?;
            pending.finish()?;
            self.publish_task_index(&bundle.envelope, &fields.event_note)?;
            Ok(AtomicTaskMutationOutcome::Applied)
        })
    }

    /// Rewrite the task's stored pre-family tool names (`required_tools`,
    /// `granted_tools`) to family actions [ORB-23552], recording one
    /// `tool_names_migrated` history event. The rewrite names the same
    /// operations, so it is a migration rather than an edit: `updated_at`, the
    /// creation grant and every other field stay as they were. Returns whether
    /// anything changed; a task already holding family actions is untouched.
    pub(crate) fn migrate_task_tool_names(
        &self,
        id: &str,
        actor: &str,
    ) -> Result<bool, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        if actor.trim().is_empty() {
            return Err(OrbitError::InvalidInput(
                "task actor must not be empty".to_string(),
            ));
        }
        self.with_task_lock(id, || {
            let mut bundle = self.read_existing_bundle(id)?;
            let required =
                orbit_types::tool::family_action_tool_names(&bundle.envelope.required_tools);
            let granted =
                orbit_types::tool::family_action_tool_names(&bundle.envelope.granted_tools);
            if required.is_none() && granted.is_none() {
                return Ok(false);
            }
            let mut pending = self
                .bundle_store
                .begin_pending_write(id, StatusWrite::Kept)?;
            let mut changes = Vec::new();
            if let Some(after) = &required {
                changes.push((
                    "required_tools",
                    bundle.envelope.required_tools.as_slice(),
                    after.as_slice(),
                ));
            }
            if let Some(after) = &granted {
                changes.push((
                    "granted_tools",
                    bundle.envelope.granted_tools.as_slice(),
                    after.as_slice(),
                ));
            }
            let event = event_row(
                next_event_id(&bundle.events),
                Utc::now(),
                actor,
                orbit_types::task::TOOL_NAMES_MIGRATED_EVENT,
                Some(orbit_types::task::tool_names_migrated_note(&changes)),
            );
            self.bundle_store
                .append_events(id, std::slice::from_ref(&event))?;
            bundle.events.push(event);
            if let Some(after) = required {
                bundle.envelope.required_tools = after;
            }
            if let Some(after) = granted {
                bundle.envelope.granted_tools = after;
            }
            self.bundle_store
                .publish_pending_envelope(&mut pending, id, &bundle.envelope)?;
            pending.finish()?;
            self.publish_task_index(&bundle.envelope, "task tool names migration")?;
            Ok(true)
        })
    }

    pub(crate) fn update_task_document(
        &self,
        id: &str,
        fields: &TaskDocumentUpdateParams,
    ) -> Result<crate::contract::TaskRow, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        if fields.actor.trim().is_empty() {
            return Err(OrbitError::InvalidInput(
                "task actor must not be empty".to_string(),
            ));
        }
        if is_operator_hold_change(fields) {
            self.with_task_comment_lock(id, |claimed| self.write_task_document(id, fields, claimed))
        } else {
            self.with_task_lock(id, || self.write_task_document(id, fields, false))
        }
    }

    /// Pre-flight form of the work-start guard in [`Self::update_task_history`]:
    /// same target/event classification and same claim check, evaluated
    /// against the footprint the combined write would start work on.
    pub(crate) fn check_ordinary_work_start_footprint(
        &self,
        id: &str,
        status: Option<TaskStatus>,
        status_event: Option<&str>,
        context_files: Option<&[String]>,
        tags: Option<&[String]>,
    ) -> Result<(), OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        if !starts_ordinary_work(status_event) {
            return Ok(());
        }
        self.with_task_read_lock(id, || {
            let bundle = self.read_existing_bundle(id)?;
            let target_status = status.unwrap_or(bundle.envelope.status);
            if target_status != TaskStatus::InProgress {
                return Ok(());
            }
            let effective_files: Vec<String> = match context_files {
                Some(files) => files.to_vec(),
                None => bundle.envelope.context_files.clone(),
            };
            let effective_tags = tags.unwrap_or(&bundle.envelope.tags);
            if !orbit_types::task::is_no_diff_expected(effective_tags) {
                self.coordination
                    .guard_ordinary_footprint(target_status, &effective_files)?;
            }
            Ok(())
        })
    }

    /// One history write: its events, its comments and any envelope change.
    ///
    /// A comment with a nonblank `operation_id` replays as a no-op when this
    /// task's own comment log already holds that ID, including an earlier
    /// comment of the same call. The check runs under the task's bundle write
    /// lock, so racing writers with one ID append it once, and the row keeps
    /// the ID for later replays. A comment without an ID, or with a blank one,
    /// always appends. Another task's comment with the same ID never matches.
    pub(crate) fn update_task_history(
        &self,
        id: &str,
        fields: &TaskHistoryUpdateParams,
    ) -> Result<crate::contract::TaskRow, OrbitError> {
        self.update_task_history_with_status_followup(id, fields, None)
    }

    pub(crate) fn update_task_history_with_status_followup(
        &self,
        id: &str,
        fields: &TaskHistoryUpdateParams,
        status_followup: Option<&TaskHistoryEntry>,
    ) -> Result<crate::contract::TaskRow, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        if fields.actor.trim().is_empty() {
            return Err(OrbitError::InvalidInput(
                "task actor must not be empty".to_string(),
            ));
        }

        reject_forged_grant(&fields.append_history)?;
        if let Some(entry) = status_followup {
            if fields.status_event.is_none() {
                return Err(OrbitError::InvalidInput(
                    "task status follow-up requires an explicit status event".to_string(),
                ));
            }
            reject_forged_grant(std::slice::from_ref(entry))?;
        }
        if status_followup.is_none()
            && let Some(claim_comment) = classify_operator_claim_comment(fields)
        {
            match claim_comment {
                OperatorClaimComment::CommentOnly => self.with_task_comment_lock(id, |claimed| {
                    self.write_task_history(id, fields, None, claimed, None)
                }),
                OperatorClaimComment::PostDeployRecord { criterion } => self
                    .with_task_handed_off_comment_lock(id, |claimed| {
                        self.write_task_history(
                            id,
                            fields,
                            None,
                            claimed,
                            claimed.then_some(criterion),
                        )
                    }),
            }
        } else {
            self.with_task_lock(id, || {
                self.write_task_history(id, fields, status_followup, false, None)
            })
        }
    }

    /// One document write under the lock its caller took. `claimed` is true
    /// only for an operator's hold change admitted under an execution claim.
    fn write_task_document(
        &self,
        id: &str,
        fields: &TaskDocumentUpdateParams,
        claimed: bool,
    ) -> Result<crate::contract::TaskRow, OrbitError> {
        let mut bundle = self.read_existing_bundle(id)?;
        let originals = DocumentOriginals::capture(&bundle);
        let mut pending = self
            .bundle_store
            .begin_pending_write(id, StatusWrite::Kept)?;
        #[cfg(test)]
        pending_document_write_checkpoint::run();
        let mut pending_events: Vec<TaskEventRowV2> = Vec::new();
        let updated_at = Utc::now();
        let edits = apply_envelope_fields(&mut bundle, fields, updated_at, &mut pending_events)?;
        if claimed {
            // No event is appended yet, so this is the hold the claim found.
            let held = TaskHold::from_events(&originals.envelope.tags, &bundle.events);
            guard_claimed_hold(
                fields.hold.as_ref(),
                held.as_ref(),
                &originals.envelope.tags,
                &bundle.envelope.tags,
            )?;
        }
        if fields.dependencies.is_some()
            || fields.source_task_id.is_some()
            || fields.relations.is_some()
        {
            self.registry.validate_task_relations(
                &self.workspace_id,
                id,
                &bundle.envelope.relations,
            )?;
        }
        self.write_document_bodies(id, &mut bundle, fields)?;
        record_document_events(
            &mut bundle,
            fields,
            &originals,
            edits.previous_title,
            updated_at,
            &mut pending_events,
        );

        let publishes_envelope = edits.changed
            || matches!(fields.hold, Some(TaskHoldInput::Set(_)))
            || fields.description.is_some()
            || fields.acceptance_criteria.is_some()
            || fields.plan.is_some()
            || fields.execution_summary.is_some();
        let sealed_at = if publishes_envelope {
            Some(match edits.creation_sealed_at {
                Some(sealed_at) => sealed_at,
                // A claimed task's creation grant is the claim's to keep: it
                // stays as current as it was, and nothing is recorded.
                None if claimed => bundle.envelope.context_creation_sealed_at.map(|sealed| {
                    if sealed == originals.envelope.updated_at {
                        updated_at
                    } else {
                        sealed
                    }
                }),
                None => {
                    let context_files = bundle.envelope.context_files.clone();
                    append_creation_grant(
                        &mut bundle,
                        &context_files,
                        &[],
                        &fields.actor,
                        updated_at,
                        &mut pending_events,
                    )?
                }
            })
        } else {
            None
        };
        stamp_pending_events(
            &mut bundle.events,
            &mut pending_events,
            fields.write_provenance.as_ref(),
        );
        self.bundle_store.append_events(id, &pending_events)?;
        if let Some(sealed_at) = sealed_at {
            bundle.envelope.updated_at = updated_at;
            bundle.envelope.context_creation_sealed_at = sealed_at;
            self.bundle_store
                .publish_pending_envelope(&mut pending, id, &bundle.envelope)?;
            pending.finish()?;
            self.publish_task_index(&bundle.envelope, "task document update")?;
        } else {
            pending.finish()?;
        }
        // The in-memory bundle is the post-write row. Callers answer from
        // it instead of reading the bundle they just published.
        self.row_from_bundle(bundle)
    }

    /// Publish the body documents. They are separate files, and the post-write
    /// row is the in-memory bundle, so it has to carry the same bytes just
    /// published or a caller would observe the pre-write description,
    /// criteria, plan or execution summary.
    fn write_document_bodies(
        &self,
        id: &str,
        bundle: &mut TaskBundleV2,
        fields: &TaskDocumentUpdateParams,
    ) -> Result<(), OrbitError> {
        if let Some(value) = &fields.description {
            self.bundle_store
                .rewrite_document(id, TaskDocumentV2::Description, value)?;
            bundle.description = value.clone();
        }
        if let Some(value) = &fields.acceptance_criteria {
            let rendered = render_acceptance(value);
            self.bundle_store
                .rewrite_document(id, TaskDocumentV2::Acceptance, &rendered)?;
            bundle.acceptance = rendered;
        }
        if let Some(value) = &fields.plan {
            self.bundle_store
                .rewrite_document(id, TaskDocumentV2::Plan, value)?;
            bundle.plan = value.clone();
        }
        if let Some(value) = &fields.execution_summary {
            self.bundle_store
                .rewrite_document(id, TaskDocumentV2::ExecutionSummary, value)?;
            bundle.execution_summary = value.clone();
        }
        Ok(())
    }

    /// One history write under the lock its caller took. `claimed` is true
    /// only for an operator comment or post-deploy record admitted under an
    /// execution claim.
    fn write_task_history(
        &self,
        id: &str,
        fields: &TaskHistoryUpdateParams,
        status_followup: Option<&TaskHistoryEntry>,
        claimed: bool,
        claimed_post_deploy_criterion: Option<usize>,
    ) -> Result<crate::contract::TaskRow, OrbitError> {
        let mut bundle = self.read_existing_bundle(id)?;
        let current_status = bundle.envelope.status;
        // A refused write begins nothing, so it records no step.
        guard_expected_status(id, fields.expected_status.as_deref(), current_status)?;
        if let Some(criterion) = claimed_post_deploy_criterion {
            guard_claimed_post_deploy_owed(id, &bundle, criterion)?;
        }
        let status = StatusWrite::To {
            stored: &bundle,
            to: fields.status.unwrap_or(current_status),
            answers_reopening: fields.answers_reopening,
        };
        let mut pending = self.bundle_store.begin_pending_write(id, status)?;
        let mut pending_events: Vec<TaskEventRowV2> = Vec::new();
        let mut pending_comments: Vec<TaskCommentRowV2> = Vec::new();
        let now = Utc::now();
        let target_status = fields.status.unwrap_or(current_status);
        self.guard_work_start(&bundle, target_status, fields.status_event.as_deref())?;
        let status_transition =
            (target_status != current_status).then_some((current_status, target_status));
        let creation_sealed_at =
            record_agent_attribution(&mut bundle, fields, claimed, now, &mut pending_events)?;
        // Retry work commits ahead of the transition into done, so no
        // crash or later read failure can leave done without it.
        let pending_resolves =
            pending_done_resolves(&bundle, &fields.actor, now, status_transition);
        append_history_entries(
            &mut bundle,
            fields.append_history.iter().chain(&pending_resolves),
            &mut pending_events,
        );
        // These rows are published by the same status write. Use its event
        // sequence as a task-local link, leaving supplied receipts intact.
        let operation_id = match fields.append_comments.as_slice() {
            [comment]
                if (status_transition.is_some() || fields.status_event.is_some())
                    && comment.by == fields.actor
                    && comment.operation_id.is_none() =>
            {
                Some(format!("status-comment-{}", next_event_id(&bundle.events)))
            }
            _ => None,
        };
        append_comment_rows(
            &mut bundle,
            &fields.append_comments,
            &mut pending_comments,
            fields.write_provenance.as_ref(),
            operation_id.as_deref(),
        );
        append_status_event(
            &mut bundle,
            fields,
            status_transition,
            status_followup.map_or(now, |entry| entry.at),
            &mut pending_events,
            operation_id,
        );
        // The caller stamped the follow-up before this commit, perhaps long
        // before. Stamp its row now, so a reader matching `updated_at` to the
        // newest attributed row finds this write and not an unrecorded edit.
        let followup = status_followup.map(|entry| TaskHistoryEntry {
            at: entry.at.max(now),
            ..entry.clone()
        });
        append_history_entries(&mut bundle, followup.iter(), &mut pending_events);

        let publishes_envelope = !fields.append_history.is_empty()
            || !pending_comments.is_empty()
            || fields.status.is_some()
            || fields.status_event.is_some()
            || fields.status_note.is_some();
        // A claimed task's creation grant is the claim's to keep: a comment
        // admitted under it records no new grant.
        if publishes_envelope && !claimed {
            let sealed_at = match creation_sealed_at {
                Some(sealed_at) => sealed_at,
                None => {
                    let context_files = bundle.envelope.context_files.clone();
                    append_creation_grant(
                        &mut bundle,
                        &context_files,
                        &[],
                        &fields.actor,
                        now,
                        &mut pending_events,
                    )?
                }
            };
            bundle.envelope.context_creation_sealed_at = sealed_at;
        }
        stamp_pending_events(
            &mut bundle.events,
            &mut pending_events,
            fields.write_provenance.as_ref(),
        );
        self.bundle_store.append_events(id, &pending_events)?;
        self.bundle_store.append_comments(id, &pending_comments)?;
        if publishes_envelope {
            bundle.envelope.status = target_status;
            bundle.envelope.updated_at = now;
            self.bundle_store
                .publish_pending_envelope(&mut pending, id, &bundle.envelope)?;
            pending.finish()?;
            self.publish_task_index(&bundle.envelope, "task history update")?;
        } else {
            pending.finish()?;
        }
        // Same post-write row as a document update: history runs after
        // the document commit, so this bundle includes both.
        self.row_from_bundle(bundle)
    }

    /// Refuse a write that starts ordinary work on a footprint the
    /// coordination boundary rejects.
    fn guard_work_start(
        &self,
        bundle: &TaskBundleV2,
        target_status: TaskStatus,
        status_event: Option<&str>,
    ) -> Result<(), OrbitError> {
        if target_status == TaskStatus::InProgress
            && starts_ordinary_work(status_event)
            && !orbit_types::task::is_no_diff_expected(&bundle.envelope.tags)
        {
            self.coordination
                .guard_ordinary_footprint(target_status, &bundle.envelope.context_files)?;
        }
        Ok(())
    }
}

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{
    CrewSource, NO_DRAIN_TAG, TaskDocumentKind, TaskEnvelopeV2, TaskEventRowV2, TaskHold,
    TaskHoldInput, TaskRelation, TaskRelationType, normalize_task_tags, validate_os_tags,
};

use crate::contract::TaskDocumentUpdateParams;
use crate::repository::task_bundle::{TaskBundleV2, render_acceptance};
use crate::task::creation_grant::append_creation_grant;
use crate::task::relations::replace_relations;

/// What a document update compares its result against to decide which
/// history rows it owes.
pub(super) struct DocumentOriginals {
    pub(super) envelope: TaskEnvelopeV2,
    pub(super) description: String,
    pub(super) acceptance: String,
    pub(super) plan: String,
    pub(super) execution_summary: String,
}

impl DocumentOriginals {
    pub(super) fn capture(bundle: &TaskBundleV2) -> Self {
        Self {
            envelope: bundle.envelope.clone(),
            description: bundle.description.clone(),
            acceptance: bundle.acceptance.clone(),
            plan: bundle.plan.clone(),
            execution_summary: bundle.execution_summary.clone(),
        }
    }
}

/// What [`apply_envelope_fields`] learned while editing the envelope.
pub(super) struct EnvelopeEdits {
    /// Whether any envelope field was addressed by the update.
    pub(super) changed: bool,
    /// The title the update replaced, when it changed it.
    pub(super) previous_title: Option<String>,
    /// The grant seal, when the update carried `context_files`.
    pub(super) creation_sealed_at: Option<Option<chrono::DateTime<Utc>>>,
}

/// Apply every envelope field the update addresses, in the order their
/// refusals are reported.
pub(super) fn apply_envelope_fields(
    bundle: &mut TaskBundleV2,
    fields: &TaskDocumentUpdateParams,
    updated_at: chrono::DateTime<Utc>,
    pending_events: &mut Vec<TaskEventRowV2>,
) -> Result<EnvelopeEdits, OrbitError> {
    let mut edits = EnvelopeEdits {
        changed: false,
        previous_title: None,
        creation_sealed_at: None,
    };
    if let Some(value) = &fields.title {
        if value.trim().is_empty() {
            return Err(OrbitError::InvalidInput(
                "task title must not be empty".to_string(),
            ));
        }
        if *value != bundle.envelope.title {
            edits.previous_title = Some(bundle.envelope.title.clone());
        }
        bundle.envelope.title = value.clone();
        edits.changed = true;
    }
    if let Some(value) = &fields.tags {
        let tags = normalize_task_tags(value.clone());
        validate_os_tags(&tags)?;
        bundle.envelope.tags = tags;
        edits.changed = true;
    }
    match &fields.hold {
        Some(TaskHoldInput::Set(hold)) => {
            hold.validate()?;
            require_hold_tag(&bundle.envelope.tags)?;
        }
        Some(TaskHoldInput::Release) if require_hold_tag(&bundle.envelope.tags).is_ok() => {
            return Err(OrbitError::InvalidInput(
                "hold release conflicts with no-drain in tags".into(),
            ));
        }
        Some(TaskHoldInput::Release) | None => {}
    }
    if let Some(value) = &fields.granted_tools {
        bundle.envelope.granted_tools = orbit_types::task::normalize_required_tools(value.clone());
        edits.changed = true;
    }
    if let Some(value) = &fields.requires_labels {
        bundle.envelope.requires_labels = orbit_types::task::normalize_host_labels(
            value.clone(),
            orbit_types::task::REQUIRES_LABELS_FIELD,
        )?;
        edits.changed = true;
    }
    if let Some(value) = fields.not_before {
        bundle.envelope.not_before = value;
        edits.changed = true;
    }
    if let Some(value) = &fields.context_files {
        edits.creation_sealed_at = Some(append_creation_grant(
            bundle,
            value,
            &fields.context_creation,
            &fields.actor,
            updated_at,
            pending_events,
        )?);
        bundle.envelope.context_files = value.clone();
        edits.changed = true;
    } else if !fields.context_creation.is_empty() {
        return Err(OrbitError::InvalidInput(
            "creation authorization requires the context_files it applies to".to_string(),
        ));
    }
    edits.changed |= apply_attribution_fields(&mut bundle.envelope, fields);
    edits.changed |= apply_relation_fields(&mut bundle.envelope, fields);
    edits.changed |= apply_job_run_binding(&mut bundle.envelope, fields)?;
    edits.changed |= apply_assignment_fields(&mut bundle.envelope, fields);
    Ok(edits)
}

/// Whether the write is an operator's hold change and addresses no other field.
/// It is the only document write an execution claim admits.
pub(super) fn is_operator_hold_change(fields: &TaskDocumentUpdateParams) -> bool {
    let TaskDocumentUpdateParams {
        operator_hold,
        hold,
        // Judged under the lock by `guard_claimed_hold`.
        tags: _,
        actor: _,
        write_provenance: _,
        title,
        description,
        acceptance_criteria,
        dependencies,
        relations,
        granted_tools,
        requires_labels,
        not_before,
        plan,
        execution_summary,
        context_files,
        created_by,
        planned_by,
        implemented_by,
        priority,
        complexity,
        task_type,
        external_refs,
        pr_status,
        source_task_id,
        job_run_id,
        job_run_machine,
        crew,
        crew_source,
        orchestrator,
        origin,
        context_creation,
    } = fields;
    *operator_hold
        && hold.is_some()
        && title.is_none()
        && description.is_none()
        && acceptance_criteria.is_none()
        && dependencies.is_none()
        && relations.is_none()
        && granted_tools.is_none()
        && requires_labels.is_none()
        && not_before.is_none()
        && plan.is_none()
        && execution_summary.is_none()
        && context_files.is_none()
        && created_by.is_none()
        && planned_by.is_none()
        && implemented_by.is_none()
        && priority.is_none()
        && complexity.is_none()
        && task_type.is_none()
        && external_refs.is_none()
        && pr_status.is_none()
        && source_task_id.is_none()
        && job_run_id.is_none()
        && job_run_machine.is_none()
        && crew.is_none()
        && crew_source.is_none()
        && orchestrator.is_none()
        && origin.is_none()
        && context_creation.is_empty()
}

/// Under the task's lock: a hold change admitted under an execution claim
/// leaves every tag but `no-drain` as the claim found it, and a release ends a
/// recorded hold. A bare `no-drain` tag is no hold, so the claim keeps it.
pub(super) fn guard_claimed_hold(
    change: Option<&TaskHoldInput>,
    held: Option<&TaskHold>,
    before: &[String],
    after: &[String],
) -> Result<(), OrbitError> {
    if matches!(change, Some(TaskHoldInput::Release)) && held.is_none() {
        return Err(OrbitError::InvalidInput(
            "the task has no recorded hold to release".into(),
        ));
    }
    let others = |tags: &[String]| -> std::collections::BTreeSet<String> {
        tags.iter()
            .filter(|tag| *tag != NO_DRAIN_TAG)
            .cloned()
            .collect()
    };
    if others(before) == others(after) {
        Ok(())
    } else {
        Err(OrbitError::InvalidInput(
            "a hold change under an execution claim changes no other tag".into(),
        ))
    }
}

pub(in crate::task) fn require_hold_tag(tags: &[String]) -> Result<(), OrbitError> {
    if tags.iter().any(|tag| tag == NO_DRAIN_TAG) {
        Ok(())
    } else {
        Err(OrbitError::InvalidInput(
            "hold requires the no-drain tag".into(),
        ))
    }
}

/// Authorship, ranking and PR fields; returns whether any was addressed.
fn apply_attribution_fields(
    envelope: &mut TaskEnvelopeV2,
    fields: &TaskDocumentUpdateParams,
) -> bool {
    let mut changed = false;
    if let Some(value) = &fields.created_by {
        envelope.created_by = value.clone();
        changed = true;
    }
    if let Some(value) = &fields.planned_by {
        envelope.planned_by = value.clone();
        changed = true;
    }
    if let Some(value) = &fields.implemented_by {
        envelope.implemented_by = value.clone();
        changed = true;
    }
    if let Some(value) = fields.priority {
        envelope.priority = value;
        changed = true;
    }
    if let Some(value) = fields.complexity {
        envelope.complexity = Some(value);
        changed = true;
    }
    if let Some(value) = fields.task_type {
        envelope.task_type = value;
        changed = true;
    }
    if let Some(value) = &fields.pr_status {
        envelope.pr_status = value.clone();
        changed = true;
    }
    changed
}

/// Dependency, regression-source and whole-list relation rewrites; returns
/// whether any was addressed.
fn apply_relation_fields(envelope: &mut TaskEnvelopeV2, fields: &TaskDocumentUpdateParams) -> bool {
    let mut changed = false;
    if let Some(value) = &fields.dependencies {
        replace_relations(
            &mut envelope.relations,
            TaskRelationType::BlockedBy,
            value.iter().cloned().map(|target| TaskRelation {
                relation_type: TaskRelationType::BlockedBy,
                target,
                regression: None,
            }),
        );
        changed = true;
    }
    if let Some(value) = &fields.source_task_id {
        // Re-setting the same culprit keeps the link's classification,
        // including its recorded sites.
        let replacements = value
            .iter()
            .cloned()
            .map(|target| {
                let regression = envelope
                    .relations
                    .iter()
                    .find(|relation| {
                        relation.relation_type == TaskRelationType::RegressionFrom
                            && relation.target == target
                    })
                    .and_then(|relation| relation.regression.clone());
                TaskRelation {
                    relation_type: TaskRelationType::RegressionFrom,
                    target,
                    regression,
                }
            })
            .collect::<Vec<_>>();
        replace_relations(
            &mut envelope.relations,
            TaskRelationType::RegressionFrom,
            replacements,
        );
        changed = true;
    }
    if let Some(value) = &fields.relations {
        envelope.relations = value.clone();
        changed = true;
    }
    changed
}

/// The run binding and its immutable execution location; returns whether the
/// update addressed it.
fn apply_job_run_binding(
    envelope: &mut TaskEnvelopeV2,
    fields: &TaskDocumentUpdateParams,
) -> Result<bool, OrbitError> {
    let Some(value) = &fields.job_run_id else {
        return Ok(false);
    };
    if value != &envelope.job_run_id {
        envelope.job_run_machine = fields.job_run_machine.clone().flatten();
    } else if let Some(location) = &fields.job_run_machine
        && location != &envelope.job_run_machine
    {
        return Err(OrbitError::InvalidInput(
            "execution location is immutable for a run binding".into(),
        ));
    }
    if value.is_none() {
        envelope.job_run_machine = None;
    }
    envelope.job_run_id = value.clone();
    Ok(true)
}

/// Crew, orchestrator, origin and external references; returns whether any
/// was addressed.
fn apply_assignment_fields(
    envelope: &mut TaskEnvelopeV2,
    fields: &TaskDocumentUpdateParams,
) -> bool {
    let mut changed = false;
    if let Some(value) = &fields.crew {
        envelope.crew = value.clone();
        // A crew replacement without provenance is an explicit pin.
        envelope.crew_source = value.as_ref().map(|_| CrewSource::Explicit);
        changed = true;
    }
    if let Some(value) = &fields.crew_source {
        envelope.crew_source = value.clone();
        changed = true;
    }
    if let Some(value) = &fields.orchestrator {
        envelope.orchestrator = value.clone();
        changed = true;
    }
    if let Some(value) = fields.origin {
        envelope.origin = Some(value);
        changed = true;
    }
    if let Some(value) = &fields.external_refs {
        envelope.external_refs = value.clone();
        changed = true;
    }
    changed
}

/// Whether the envelope changed in a way no earlier row of this update
/// already records.
///
/// Drain approval snapshots use task history to distinguish a real operator
/// edit from the creation-grant row that merely re-seals unchanged intent.
/// Record content and scope changes alongside the document write so the grant
/// row cannot hide them.
pub(super) fn unrecorded_envelope_changed(
    bundle: &TaskBundleV2,
    fields: &TaskDocumentUpdateParams,
    originals: &DocumentOriginals,
) -> bool {
    let mut prior = originals.envelope.clone();
    prior.title = bundle.envelope.title.clone();
    prior.crew = bundle.envelope.crew.clone();
    prior.crew_source = bundle.envelope.crew_source.clone();
    if fields.source_task_id.is_some() && fields.relations.is_none() {
        prior
            .relations
            .retain(|relation| relation.relation_type != TaskRelationType::RegressionFrom);
        prior.relations.extend(
            bundle
                .envelope
                .relations
                .iter()
                .filter(|relation| relation.relation_type == TaskRelationType::RegressionFrom)
                .cloned(),
        );
    }
    prior != bundle.envelope
}

/// The body documents whose content the update actually changed.
pub(super) fn changed_document_kinds(
    fields: &TaskDocumentUpdateParams,
    originals: &DocumentOriginals,
) -> Vec<TaskDocumentKind> {
    [
        (
            TaskDocumentKind::Description,
            fields
                .description
                .as_ref()
                .is_some_and(|value| value != &originals.description),
        ),
        (
            TaskDocumentKind::AcceptanceCriteria,
            fields
                .acceptance_criteria
                .as_ref()
                .is_some_and(|value| render_acceptance(value) != originals.acceptance),
        ),
        (
            TaskDocumentKind::Plan,
            fields
                .plan
                .as_ref()
                .is_some_and(|value| value != &originals.plan),
        ),
        (
            TaskDocumentKind::ExecutionSummary,
            fields
                .execution_summary
                .as_ref()
                .is_some_and(|value| value != &originals.execution_summary),
        ),
    ]
    .into_iter()
    .filter_map(|(document, changed)| changed.then_some(document))
    .collect()
}

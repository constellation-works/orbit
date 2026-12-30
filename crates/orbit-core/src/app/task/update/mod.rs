mod artifacts;
mod entry;
mod field;
mod grant_window;
mod hold_notice;
mod locked;

pub(crate) use artifacts::{admit_agent_artifact, admit_task_artifact};
pub(crate) use entry::TaskFieldWriter;
pub(crate) use entry::task_field_writer;
pub(crate) use entry::update_task_as_human_deferring_effects;
pub(crate) use entry::{
    AppliedTaskUpdate, update_task, update_task_as_decision_automation, update_task_as_precedent,
    update_task_as_system, update_task_for_process, update_task_with_owner,
    update_task_with_owner_observed,
};
pub(super) use entry::{
    comment_from_dashboard, force_update_task_with_identity_and_note_applied,
    force_update_task_with_identity_and_note_observed, update_task_internal_with_identity,
    update_task_with_identity_and_note_observed,
};
pub use entry::{update_task_as_human, update_task_from_activity};
pub(crate) use field::{
    refuse_unauthorized_stable_tier_breaking_release, validate_and_normalize_task_field_edits,
};
pub(super) use hold_notice::task_hold_notice;
pub(in crate::app::task) use locked::human_crew_close_refusal;
pub(crate) use locked::{
    DeferredTaskUpdateEffects, ensure_seat_admitted, may_publish_live_mandate,
    run_deferred_task_update_effects,
};

#[cfg(feature = "test-support")]
pub use entry::{force_update_task_with_identity, update_task_with_identity};

/// Apply the normalized fields covered by publication authentication.
pub(super) fn publication_preview(
    task: &orbit_types::task::Task,
    params: &super::TaskUpdateParams,
    crew_source: &Option<Option<orbit_types::task::CrewSource>>,
) -> orbit_types::task::Task {
    let mut preview = task.clone();
    if let Some(value) = &params.title {
        preview.title.clone_from(value);
    }
    if let Some(value) = &params.description {
        preview.description.clone_from(value);
    }
    if let Some(value) = &params.acceptance_criteria {
        preview.acceptance_criteria.clone_from(value);
    }
    if let Some(value) = &params.plan {
        preview.plan.clone_from(value);
    }
    if let Some(value) = &params.context_files {
        preview.context_files.clone_from(value);
    }
    if let Some(value) = &params.tags {
        preview.tags.clone_from(value);
    }
    if let Some(value) = &params.relations {
        preview.relations.clone_from(value);
    }
    if let Some(value) = params.task_type {
        preview.task_type = value;
    }
    if let Some(value) = &params.crew {
        preview.crew.clone_from(value);
    }
    if let Some(value) = crew_source {
        preview.crew_source.clone_from(value);
    }
    if let Some(value) = params.complexity {
        preview.complexity = Some(value);
    }
    preview
}

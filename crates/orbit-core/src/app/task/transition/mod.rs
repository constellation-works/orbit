mod admission;
mod approve;
mod close;
mod lifecycle;
mod listed;
mod reject;
mod reopen;
mod requeue;
mod start;

use orbit_common::security::redaction::redact_all;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::identity::is_valid_friction_id;
use orbit_types::task::{
    Task, TaskDecision, TaskRelationType, TaskStatus, unmet_task_dependencies,
};

use super::update::admit_task_artifact;
use crate::app::task::{
    SYSTEM_ACTOR_LABEL, TaskAttributionInput, TaskRecordUpdateParams as StoreTaskUpdateParams,
    TaskRecords, TaskUpdateParams, assemble_task_attribution, build_task_comments,
    crew_assigned_history, effective_actor_label, implementation_label,
};
use crate::runtime::stored::friction::WorkspaceFrictions;
use lifecycle::{RunOwnershipRecovery, run_ownership_recovery_for_identity};

pub(crate) use admission::{
    admit_task_for_workflow_as_system, ensure_task_can_enter_workflow_as_system,
    ensure_task_can_enter_workflow_honouring_schedule, workflow_admissible_statuses,
};
pub(crate) use approve::{DeferredApprovalEffects, approve_with_history};
pub(crate) use approve::{
    approve_task_for_dashboard, approve_task_guarded_deferring_effects,
    approve_task_guarding_run_ownership, approve_task_with_decision,
    ensure_resolves_are_workspace_local, guard_open_approval_decision,
    run_deferred_approval_effects, transition_task_to_backlog_with_identity,
};
pub use close::DashboardClose;
pub(super) use close::close_from_dashboard;
pub(crate) use close::{ensure_task_not_closing, task_close_in_progress};
pub use lifecycle::EXTERNAL_MERGE_SETTLED_EVENT;
pub(super) use lifecycle::{
    FORCED_STATUS_EVENT, HUMAN_CREW_BYPASS_NOTE, ensure_status_change_not_run_owned,
    run_ownership_recovery_for_caller,
};
pub(crate) use lifecycle::{
    claim_recovery_targets, ensure_claim_recovery_target, ensure_completion_gates,
    ensure_completion_run_stopped, ensure_post_deploy_criteria_met, ensure_status_change_allowed,
    ensure_task_has_execution_plan, has_execution_plan, in_progress_transition_requires_plan,
    is_operator_rescue_close, live_local_run_owning, live_local_run_owning_except,
    task_status_transition_allowed, task_status_transition_required_field,
};
pub(super) use listed::admit_listed;
pub(crate) use listed::may_start_in_a_list;
pub use listed::{ListedAnswer, ListedTask};
pub(in crate::app::task) use reject::archive_task_with_identity;
pub use reject::{delete_task_guarded, reject_task};
pub(crate) use reject::{reject_task_for_decision, reject_task_with_identity};
pub(super) use reopen::reopen_from_dashboard;
pub(crate) use requeue::INFRA_BLOCK_CLEARED_EVENT;
pub use requeue::InfraBlockedTask;
pub(crate) use requeue::{
    infra_blocked_in_rows, infra_blocked_tasks, requeue_cleared_infra_blocked_tasks,
    requeue_cleared_infra_blocks_among,
};
pub use start::TaskStartRequest;
pub use start::start_task_with_identity_and_crew;

#[cfg(feature = "test-support")]
pub use approve::approve_task;
#[cfg(feature = "test-support")]
pub use reject::{archive_task_as_operator, delete_task};
#[cfg(feature = "test-support")]
pub use start::start_task;

/// The history event that records a proposal's approval.
pub(super) const PROPOSAL_APPROVED_EVENT: &str = "proposal_approved";

/// Refuse a resident record sent with an approval: it is its own
/// comment-only write.
pub(super) fn refuse_resident_comment_in_transition(
    comment: Option<&str>,
) -> Result<(), OrbitError> {
    if comment.is_some_and(orbit_types::workflow::ResidentComment::is_resident_comment) {
        return Err(OrbitError::InvalidInput(
            "append resident records using a comment-only task update, \
                separately from lifecycle transitions"
                .into(),
        ));
    }
    Ok(())
}

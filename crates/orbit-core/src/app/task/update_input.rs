//! Shared task update input and `TaskUpdateParams` assembly.
//!
//! Direct updates from `PATCH /api/tasks/{id}`, native `orbit task update`,
//! `orbit.task.update`, and routed tool destinations parse surface syntax into
//! [`TaskUpdateInput`], pair it with an explicit [`TaskUpdateCaller`]
//! describing what that caller is authorized to supply, and normalize it into
//! [`AssembledTaskUpdate`] via [`assemble_task_update_params`] before the
//! screened update write.

use orbit_common::OrbitError;
use orbit_types::task::{
    ExecutionLocation, TaskArtifact, TaskComplexity, TaskOrigin, TaskPriority, TaskRelation,
    TaskStatus, TaskType,
};
use serde_json::Value;

use crate::app::task::input::{parse_task_hold, parse_update_not_before};
use crate::app::task::{
    ContextCreationAuthorization, ManualDeliveryBind, TaskUpdateAuthority, TaskUpdateParams,
};

/// Surface-parsed fields for a partial task update, before assessed-complexity,
/// `force`-requires-`status`, schedule, and hold normalization.
#[derive(Debug, Clone, Default)]
pub struct TaskUpdateInput {
    /// Replacement title.
    pub title: Option<String>,
    /// Replacement markdown description.
    pub description: Option<String>,
    /// Replacement acceptance criteria.
    pub acceptance_criteria: Option<Vec<String>>,
    /// Replacement prerequisite task IDs.
    pub dependencies: Option<Vec<String>>,
    /// Replacement typed task relations.
    pub relations: Option<Vec<TaskRelation>>,
    /// Replacement tags.
    pub tags: Option<Vec<String>>,
    /// Optional raw JSON hold value (`{reason, until}` sets; `{}` releases).
    pub hold: Option<Value>,
    /// Optional raw RFC 3339 schedule; empty/whitespace string clears, `None` preserves.
    pub not_before: Option<String>,
    /// Replacement plan.
    pub plan: Option<String>,
    /// Replacement execution summary.
    pub execution_summary: Option<String>,
    /// Comment to append.
    pub comment: Option<String>,
    /// Requested target status.
    pub status: Option<TaskStatus>,
    /// Why the task closes from review as done although nothing landed.
    pub lands_nothing: Option<String>,
    /// Operator override of the lifecycle table; requires `status`.
    pub force: bool,
    /// Replacement dispatch priority.
    pub priority: Option<TaskPriority>,
    /// Replacement complexity; must be assessed (not [`TaskComplexity::Unassessed`]).
    pub complexity: Option<TaskComplexity>,
    /// Replacement task type.
    pub task_type: Option<TaskType>,
    /// Replacement pull-request decision (`Some(None)` clears).
    pub pr_status: Option<Option<String>>,
    /// Replacement execution crew (`Some(None)` clears).
    pub crew: Option<Option<String>>,
    /// Replacement orchestration attribution crew (`Some(None)` clears).
    pub orchestrator: Option<Option<String>>,
    /// Replacement filing origin.
    pub origin: Option<TaskOrigin>,
    /// Replacement context selectors.
    pub context_files: Option<Vec<String>>,
    /// Permit replacing tags with a list that drops system identity tags.
    pub allow_drop_system_tags: bool,
}

/// Tool/CLI-only update inputs admitted by the tool chokepoint or CLI options.
#[derive(Debug, Clone, Default)]
pub(crate) struct TaskToolUpdateCaller {
    /// Replacement operator-granted tools.
    pub(crate) granted_tools: Option<Vec<String>>,
    /// Replacement host capability labels.
    pub(crate) requires_labels: Option<Vec<String>>,
    /// Replacement source task ID.
    pub(crate) source_task_id: Option<Option<String>>,
    /// Replacement planning attribution.
    pub(crate) planned_by: Option<Option<String>>,
    /// Replacement implementation attribution.
    pub(crate) implemented_by: Option<Option<String>>,
    /// Replacement bound job run ID.
    pub(crate) job_run_id: Option<Option<String>>,
    /// Inline artifacts (`orbit task update --artifact`).
    pub(crate) upsert_artifacts: Vec<TaskArtifact>,
    /// Discard a preserved candidate (`orbit task update --discard-candidate`).
    pub(crate) discard_candidate: bool,
    /// Link a manually opened delivery pull request (`delivery_pr` and
    /// `delivery_head`), for a caller admitted to the link operation.
    pub(crate) manual_delivery: Option<ManualDeliveryBind>,
    /// Trusted artifact origin derived from the tool session.
    pub(crate) trusted_artifact_origin: Option<ExecutionLocation>,
    /// Resident-cycle shortfall acceptance record.
    pub(crate) shortfall_acceptance: Option<String>,
}

/// Caller-authorized update inputs that only the tool/CLI entry may supply.
///
/// Direct dashboard HTTP updates (`PATCH /api/tasks/{id}`) construct
/// [`TaskUpdateCaller::Web`], which cannot set grants, host labels, or
/// internal attribution/lifecycle overrides.
#[derive(Debug, Clone)]
pub(crate) enum TaskUpdateCaller {
    /// Native CLI `orbit task update`, direct `orbit.task.update`, or a routed tool destination.
    Tool(Box<TaskToolUpdateCaller>),
    /// Direct dashboard HTTP update (`PATCH /api/tasks/{id}`).
    Web,
}

/// Normalized update parameters and status-transition authority returned by
/// [`assemble_task_update_params`].
pub(crate) struct AssembledTaskUpdate {
    /// Normalized parameters ready for the task update write.
    pub(crate) params: TaskUpdateParams,
    /// Status-transition authority derived from `force`.
    pub(crate) authority: TaskUpdateAuthority,
}

/// Normalize a task update input and caller policy into [`AssembledTaskUpdate`].
pub(crate) fn assemble_task_update_params(
    input: TaskUpdateInput,
    caller: TaskUpdateCaller,
) -> Result<AssembledTaskUpdate, OrbitError> {
    if input.force && input.status.is_none() {
        return Err(OrbitError::InvalidInput(
            "`force` overrides the lifecycle table for a status change, so it requires \
             `status`; send the target status or drop `force`"
                .to_string(),
        ));
    }
    let authority = if input.force {
        TaskUpdateAuthority::Forced
    } else {
        TaskUpdateAuthority::Lifecycle
    };
    let complexity = input
        .complexity
        .map(TaskComplexity::require_assessed)
        .transpose()?;
    let not_before = parse_update_not_before(input.not_before)?;
    let hold = parse_task_hold(input.hold.as_ref())?;

    let tool = match caller {
        TaskUpdateCaller::Tool(tool) => *tool,
        TaskUpdateCaller::Web => TaskToolUpdateCaller::default(),
    };

    let params = TaskUpdateParams {
        trusted_artifact_origin: tool.trusted_artifact_origin,
        title: input.title,
        description: input.description,
        acceptance_criteria: input.acceptance_criteria,
        dependencies: input.dependencies,
        relations: input.relations,
        tags: input.tags,
        hold,
        granted_tools: tool.granted_tools,
        requires_labels: tool.requires_labels,
        not_before,
        plan: input.plan,
        execution_summary: input.execution_summary,
        comment: input.comment,
        review_settlement: None,
        status: input.status,
        priority: input.priority,
        complexity,
        task_type: input.task_type,
        source_task_id: tool.source_task_id,
        planned_by: tool.planned_by,
        implemented_by: tool.implemented_by,
        pr_status: input.pr_status,
        job_run_id: tool.job_run_id,
        crew: input.crew,
        orchestrator: input.orchestrator,
        origin: input.origin,
        context_files: input.context_files,
        // Derived from the core's selector screening, never from caller input.
        context_creation: ContextCreationAuthorization::default(),
        upsert_artifacts: tool.upsert_artifacts,
        discard_candidate: tool.discard_candidate,
        manual_delivery: tool.manual_delivery,
        lands_nothing: input.lands_nothing,
        // Accepting findings is recorded only by the derived decision answer,
        // never from task-update input.
        finding_acceptance: None,
        shortfall_acceptance: tool.shortfall_acceptance,
        allow_drop_system_tags: input.allow_drop_system_tags,
    };

    Ok(AssembledTaskUpdate { params, authority })
}

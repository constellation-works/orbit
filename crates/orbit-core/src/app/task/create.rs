//! Shared direct task creation input and `TaskAddParams` assembly.
//!
//! Direct creation from `POST /api/tasks`, native `orbit task add`,
//! `orbit.task.add`, and routed tool destinations parses surface syntax into
//! [`TaskCreateInput`], pairs it with an explicit [`TaskCreateCaller`]
//! describing what that caller is authorized to supply, and normalizes it into
//! [`TaskAddParams`] via [`assemble_task_add_params`] before
//! [`super::add_task_screened`].

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::identity::OrbitId;
use orbit_types::task::{
    ExternalRef, NO_DRAIN_TAG, TaskComplexity, TaskCreateStatus, TaskHoldInput, TaskOrigin,
    TaskPriority, TaskRelation, TaskStatus, TaskType, normalize_task_tags, parse_not_before,
};
use orbit_types::tool::WorkerInvocation;

use crate::app::task::{ContextCreationAuthorization, TaskAddParams, parse_task_status};

/// Default dispatch priority applied to direct task creation when omitted.
pub(crate) const DEFAULT_TASK_CREATE_PRIORITY: TaskPriority = TaskPriority::Medium;

/// Default initial status applied to direct task creation when omitted.
pub(crate) const DEFAULT_TASK_CREATE_STATUS: TaskCreateStatus = TaskCreateStatus::Proposed;

/// Surface-parsed fields for direct task creation, before domain defaults,
/// schedule normalization, hold-tag resolution and screened persistence.
#[derive(Debug, Clone)]
pub struct TaskCreateInput {
    /// Optional parent task ID.
    pub parent_id: Option<OrbitId>,
    /// Task title.
    pub title: String,
    /// Task markdown description.
    pub description: String,
    /// Observable acceptance criteria.
    pub acceptance_criteria: Vec<String>,
    /// Prerequisite task IDs.
    pub dependencies: Vec<OrbitId>,
    /// Typed task relations.
    pub relations: Vec<TaskRelation>,
    /// Explicit tags before hold-tag merging.
    pub tags: Vec<String>,
    /// Optional hold input; [`TaskHoldInput::Release`] is refused on creation.
    pub hold: Option<TaskHoldInput>,
    /// Additional baseline tools required by the task.
    pub required_tools: Vec<String>,
    /// Optional raw RFC 3339 schedule; absent or blank means unscheduled.
    pub not_before: Option<String>,
    /// Optional initial plan.
    pub plan: String,
    /// Context selectors.
    pub context_files: Vec<String>,
    /// Optional priority; defaults to [`TaskPriority::Medium`].
    pub priority: Option<TaskPriority>,
    /// Complexity; must be assessed (not [`TaskComplexity::Unassessed`]).
    pub complexity: TaskComplexity,
    /// Optional task type.
    pub task_type: Option<TaskType>,
    /// Optional initial status; defaults to [`TaskCreateStatus::Proposed`].
    pub status: Option<TaskCreateStatus>,
    /// External tracker references.
    pub external_refs: Vec<ExternalRef>,
    /// Introducing source task ID for bug tasks.
    pub source_task_id: Option<String>,
    /// Explicit execution crew.
    pub crew: Option<String>,
    /// Explicit orchestration attribution crew.
    pub orchestrator: Option<String>,
    /// Explicit orchestrator model override.
    pub orchestrator_model: Option<String>,
    /// Optional filing origin.
    pub origin: Option<TaskOrigin>,
}

/// Caller-authorized creation inputs and provenance rules.
///
/// Only the tool/CLI entry (whose chokepoint authorizes `granted_tools` and
/// carries claimed-worker bindings) constructs [`TaskCreateCaller::Tool`].
/// HTTP creates construct [`TaskCreateCaller::Web`], which cannot carry
/// grants or host labels.
#[derive(Debug, Clone)]
pub(crate) enum TaskCreateCaller<'a> {
    /// Native CLI `orbit task add`, direct `orbit.task.add`, or a routed tool destination.
    Tool {
        /// Operator-authorized tool grants admitted by the tool chokepoint.
        granted_tools: Vec<String>,
        /// Host capability labels required to run the task.
        requires_labels: Vec<String>,
        /// Claim provenance when a claimed worker filed the task.
        worker_invocation: Option<&'a WorkerInvocation>,
    },
    /// Direct dashboard HTTP creation (`POST /api/tasks`).
    Web {
        /// Whether the request carried the retired `comment` key to ignore with a warning.
        ignored_legacy_comment: bool,
    },
}

/// Parse a wire status string into an allowed direct-creation status.
pub(crate) fn parse_task_create_status(value: &str) -> Result<TaskCreateStatus, OrbitError> {
    let status = parse_task_status("status", value)?;
    validate_task_create_status(status)
}

/// Validate that a parsed [`TaskStatus`] is allowed for direct task creation.
pub(crate) fn validate_task_create_status(
    status: TaskStatus,
) -> Result<TaskCreateStatus, OrbitError> {
    match status {
        TaskStatus::Proposed => Ok(TaskCreateStatus::Proposed),
        TaskStatus::Backlog => Ok(TaskCreateStatus::Backlog),
        TaskStatus::Someday => Ok(TaskCreateStatus::Someday),
        _ => Err(OrbitError::InvalidInput(format!(
            "a task cannot be created in status '{status}'; use proposed, backlog or someday"
        ))),
    }
}

/// Normalize a direct-creation input and caller policy into [`TaskAddParams`].
pub(crate) fn assemble_task_add_params(
    input: TaskCreateInput,
    caller: TaskCreateCaller<'_>,
) -> Result<TaskAddParams, OrbitError> {
    let complexity = input.complexity.require_assessed()?;
    let not_before = normalize_create_not_before(input.not_before)?;
    let mut tags = normalize_task_tags(input.tags);
    let hold = match input.hold {
        Some(TaskHoldInput::Set(text)) => {
            text.validate()?;
            if !tags.iter().any(|tag| tag == NO_DRAIN_TAG) {
                tags.push(NO_DRAIN_TAG.into());
            }
            Some(text)
        }
        Some(TaskHoldInput::Release) => {
            return Err(OrbitError::InvalidInput(
                "hold must supply reason and until when creating a task".into(),
            ));
        }
        None => None,
    };
    let priority = input.priority.unwrap_or(DEFAULT_TASK_CREATE_PRIORITY);
    let status = Some(TaskStatus::from(
        input.status.unwrap_or(DEFAULT_TASK_CREATE_STATUS),
    ));
    let (granted_tools, requires_labels, comment) = match caller {
        TaskCreateCaller::Tool {
            granted_tools,
            requires_labels,
            worker_invocation,
        } => (
            granted_tools,
            requires_labels,
            worker_invocation.map(claimed_worker_create_comment),
        ),
        TaskCreateCaller::Web {
            ignored_legacy_comment,
        } => {
            if ignored_legacy_comment {
                tracing::warn!(
                    target: "orbit.dashboard.tasks",
                    field = "comment",
                    "ignored retired POST /api/tasks field; comment with POST /api/tasks/:id/comments"
                );
            }
            (Vec::new(), Vec::new(), None)
        }
    };

    Ok(TaskAddParams {
        parent_id: input.parent_id,
        title: input.title,
        description: input.description,
        acceptance_criteria: input.acceptance_criteria,
        dependencies: input.dependencies,
        relations: input.relations,
        tags,
        hold,
        required_tools: input.required_tools,
        granted_tools,
        requires_labels,
        not_before,
        plan: input.plan,
        comment,
        context_files: input.context_files,
        priority,
        complexity,
        task_type: input.task_type,
        status,
        system_created: false,
        external_refs: input.external_refs,
        source_task_id: input.source_task_id,
        crew: input.crew,
        crew_source: None,
        orchestrator: input.orchestrator,
        orchestrator_model: input.orchestrator_model,
        origin: input.origin,
        rule_fingerprint: None,
        context_creation: ContextCreationAuthorization::default(),
        creation_decision: None,
        initial_artifacts: Vec::new(),
    })
}

/// Normalize an optional creation-time `not_before` instant.
/// Absent or blank text means unscheduled; anything else must be RFC 3339 with an offset.
fn normalize_create_not_before(raw: Option<String>) -> Result<Option<DateTime<Utc>>, OrbitError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(parse_not_before(&raw)?))
}

/// First comment recording the claim and run that filed a task from a claimed worker [ORB-14792].
fn claimed_worker_create_comment(binding: &WorkerInvocation) -> String {
    format!(
        "Filed by a claimed worker: claim {}, run {} on machine {}.",
        binding.claim_id, binding.bound_run_id, binding.execution.machine_id
    )
}

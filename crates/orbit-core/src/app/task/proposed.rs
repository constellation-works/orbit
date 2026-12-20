//! Guarded proposed-task capture shared by HTTP proposal capture and MCP
//! desktop creation.

use orbit_common::OrbitError;
use orbit_common::governance::authorization::{
    CallerCapabilities, CallerEnvelope, DESKTOP_TASK_EDIT, authorize,
};
use orbit_common::security::redaction::redact_all;
use orbit_common::security::release::sha256_hex;
use orbit_types::desktop::{DesktopTaskOperation, DesktopTaskRequest};
use orbit_types::task::{TaskComplexity, TaskPriority, TaskStatus, TaskType};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workspace::WorkspaceCheckoutRole;
use serde::{Deserialize, Serialize};

use super::{TaskAddParams, effective_actor_label};
use crate::ActorIdentity;
use crate::app::exec::Session;
use crate::app::task;
use crate::app::task::TaskWriteScreen;
use crate::app::task::bounded_text;
use crate::app::task::criteria;
use crate::runtime::Run;

/// Maximum serialized payload size (256 KiB) for guarded proposal capture.
const PROPOSAL_PAYLOAD_LIMIT: usize = 262_144;

/// Strict input for a retryable human proposal. Authority is supplied by the
/// surface, never by these fields. `binding` identifies its frozen destination.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedTaskInput {
    pub request_id: String,
    pub binding: String,
    pub title: String,
    pub description: String,
    pub complexity: TaskComplexity,
    pub acceptance_criteria: Vec<String>,
    #[serde(default = "default_priority")]
    pub priority: TaskPriority,
    #[serde(default)]
    pub task_type: Option<TaskType>,
}

/// Caller authority context for guarded proposal capture.
pub(crate) enum ProposalCaptureCaller<'a> {
    /// Authenticated dashboard HTTP session (`POST /api/tasks/create`).
    /// Requires a bound owner checkout and returns typed
    /// [`OrbitError::AuthorizationDenied`] on missing caller authority.
    Dashboard(Session),
    /// MCP / tool session (`orbit.desktop.task` create). Returns
    /// [`OrbitError::CapabilityDenied`] on missing caller authority.
    Mcp(&'a ToolSessionContext),
    /// Internal already-authorized operator workflow (e.g. experiment
    /// conclusion promotion).
    InternalOperator,
}

impl ProposalCaptureCaller<'_> {
    fn authorize(&self) -> Result<(), OrbitError> {
        match self {
            Self::Dashboard(session) => authorize(&DESKTOP_TASK_EDIT, &session.capabilities())
                .map_err(|denial| OrbitError::AuthorizationDenied(Box::new(denial))),
            Self::Mcp(session) => authorize(
                &DESKTOP_TASK_EDIT,
                &CallerCapabilities::resolve(&CallerEnvelope::mcp_session(session)),
            )
            .map_err(|denial| OrbitError::CapabilityDenied(denial.to_string())),
            Self::InternalOperator => {
                let mut session = ToolSessionContext::default();
                session
                    .effective_capabilities
                    .insert(McpCapability::Operator);
                authorize(
                    &DESKTOP_TASK_EDIT,
                    &CallerCapabilities::resolve(&CallerEnvelope::mcp_session(&session)),
                )
                .map_err(|denial| OrbitError::CapabilityDenied(denial.to_string()))
            }
        }
    }

    fn requires_bound_owner(&self) -> bool {
        matches!(self, Self::Dashboard(_))
    }
}

/// Guarded proposal fields validated by the shared capture admission.
struct ProposalCaptureFields<'a> {
    request_id: &'a str,
    title: &'a str,
    description: &'a str,
    acceptance_criteria: &'a [String],
    payload_too_large_message: &'static str,
}

/// Validate the caller-supplied idempotency key for guarded task writes and
/// proposal capture.
pub(crate) fn validate_request_id(request_id: &str) -> Result<(), OrbitError> {
    if request_id.is_empty()
        || request_id.len() > 128
        || !request_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(OrbitError::InvalidInput(
            "request_id must contain 1 to 128 ASCII letters, digits, dots, underscores or hyphens"
                .into(),
        ));
    }
    Ok(())
}

/// Enforce the workspace owner-host rule for guarded proposal capture:
/// coordination task writes must be permitted on this checkout, and when a
/// workspace binding is present (or required by the caller) the checkout must
/// be registered as `Owner` whose `owner_machine_id` matches both this
/// runtime's automation machine identity and the live machine identity on disk.
fn ensure_owner_host(rt: &Run, require_binding: bool) -> Result<(), OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let Some(binding) = rt.base().workspace_runtime_binding() else {
        if require_binding {
            return Err(OrbitError::CapabilityRefused(
                "task creation requires the workspace owner host".into(),
            ));
        }
        return Ok(());
    };
    let automation_machine = rt.stored().automation_machine_identity();
    let machine = orbit_registry::load_machine_identity(&rt.base().global_root())?;
    if binding.checkout_role != Some(WorkspaceCheckoutRole::Owner)
        || binding.owner_machine_id.is_none()
        || binding.owner_machine_id.as_deref() != automation_machine
        || binding.owner_machine_id.as_deref() != Some(machine.id.as_str())
    {
        return Err(OrbitError::CapabilityRefused(
            "task creation requires the workspace owner host".into(),
        ));
    }
    Ok(())
}

/// Shared guarded proposal-capture admission for HTTP and MCP creation:
/// authorizes `DESKTOP_TASK_EDIT`, enforces the owner-host rule, validates
/// `request_id` and task text/criteria bounds, builds the canonical redacted
/// payload, enforces the 256 KiB payload bound, and returns its SHA-256 digest.
fn admit_proposal_capture(
    rt: &Run,
    caller: ProposalCaptureCaller<'_>,
    fields: &ProposalCaptureFields<'_>,
    build_payload: impl FnOnce() -> Result<Vec<u8>, OrbitError>,
) -> Result<String, OrbitError> {
    caller.authorize()?;
    ensure_owner_host(rt, caller.requires_bound_owner())?;
    validate_request_id(fields.request_id)?;
    bounded_text(fields.title, true)?;
    bounded_text(fields.description, false)?;
    criteria(fields.acceptance_criteria)?;
    let payload = build_payload()?;
    if payload.len() > PROPOSAL_PAYLOAD_LIMIT {
        return Err(OrbitError::InvalidInput(
            fields.payload_too_large_message.into(),
        ));
    }
    Ok(sha256_hex(&payload))
}

/// Capture a human proposal through the shared proposal-capture admission.
/// Returns only the immutable task ID; mutable projections and sidecars cannot
/// change the creation receipt.
pub(crate) fn create_proposed_task(
    rt: &Run,
    caller: ProposalCaptureCaller<'_>,
    mut input: ProposedTaskInput,
) -> Result<String, OrbitError> {
    let request_id = input.request_id.clone();
    let title = input.title.clone();
    let description = input.description.clone();
    let acceptance_criteria = input.acceptance_criteria.clone();
    let fields = ProposalCaptureFields {
        request_id: &request_id,
        title: &title,
        description: &description,
        acceptance_criteria: &acceptance_criteria,
        payload_too_large_message: "proposal exceeds 256 KiB",
    };
    let digest = admit_proposal_capture(rt, caller, &fields, || {
        input
            .complexity
            .require_assessed()
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        if !orbit_types::identity::is_sha256_hex(&input.binding) {
            return Err(OrbitError::InvalidInput(
                "a workspace binding is required".into(),
            ));
        }
        input.title = redact_all(input.title.trim());
        input.description = redact_all(&input.description);
        for criterion in &mut input.acceptance_criteria {
            *criterion = redact_all(criterion.trim());
        }
        // Normalize defaults before digesting, independent of JSON field order.
        input.task_type = Some(input.task_type.unwrap_or(TaskType::Chore));
        serde_json::to_vec(&input).map_err(|error| OrbitError::InvalidInput(error.to_string()))
    })?;
    let key = format!("dashboard-create:{}", input.request_id);
    if let Some(id) = rt
        .stored()
        .stores()
        .tasks()
        .lookup_committed_creation_id(&key, &digest)?
    {
        return Ok(id);
    }
    let human = crate::runtime::with_actor(rt.clone(), ActorIdentity::human("human"));
    match task::add_task_screened_guarded(
        &human,
        TaskAddParams {
            title: input.title,
            description: input.description,
            acceptance_criteria: input.acceptance_criteria,
            priority: input.priority,
            complexity: input.complexity,
            task_type: input.task_type,
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
        &TaskWriteScreen::unbound(false),
        None,
        None,
        Some(&key),
        Some(&digest),
    ) {
        Ok(written) => {
            for warning in written.warnings {
                tracing::warn!(task_id = %written.task.id, %warning, "proposal creation advisory");
            }
            Ok(written.task.id)
        }
        // The existing guarded store has committed, even if subsequent
        // provenance/projection work failed. Its receipt remains valid.
        Err(OrbitError::DesktopWriteAccepted { task_id, .. }) => Ok(task_id),
        Err(error) => Err(error),
    }
}

/// Capture a guarded proposed task from MCP (`orbit.desktop.task` create)
/// through the shared proposal-capture admission. Returns `(task_id, replayed)`.
pub(crate) fn create_desktop_proposed_task(
    rt: &Run,
    mut request: DesktopTaskRequest,
    agent: Option<String>,
    model: Option<String>,
    session: &ToolSessionContext,
) -> Result<(String, bool), OrbitError> {
    let DesktopTaskOperation::Create {
        title,
        description,
        acceptance_criteria,
        ..
    } = &request.operation
    else {
        return Err(OrbitError::Execution(
            "expected desktop create operation for proposal capture".into(),
        ));
    };
    let request_id = request.request_id.clone();
    let title = title.clone();
    let description = description.clone();
    let acceptance_criteria = acceptance_criteria.clone();
    let fields = ProposalCaptureFields {
        request_id: &request_id,
        title: &title,
        description: &description,
        acceptance_criteria: &acceptance_criteria,
        payload_too_large_message: "desktop request exceeds 256 KiB",
    };
    let digest = admit_proposal_capture(rt, ProposalCaptureCaller::Mcp(session), &fields, || {
        // Redact before digesting and durably writing; retries bind to the
        // safe persisted payload.
        if let DesktopTaskOperation::Create {
            title,
            description,
            acceptance_criteria,
            ..
        } = &mut request.operation
        {
            *title = redact_all(title);
            *description = redact_all(description);
            for criterion in acceptance_criteria {
                *criterion = redact_all(criterion);
            }
        }
        serde_json::to_vec(&request).map_err(|error| OrbitError::InvalidInput(error.to_string()))
    })?;
    let (agent, model) = rt
        .base()
        .try_canonical_agent_model_identity(agent.as_deref(), model.as_deref())?;
    let _actor =
        effective_actor_label(&rt.base().actor().label, agent.as_deref(), model.as_deref())?;
    let DesktopTaskOperation::Create {
        title,
        description,
        acceptance_criteria,
        priority,
        crew,
    } = request.operation
    else {
        unreachable!()
    };
    let key = format!("desktop-create:{}", request.request_id);
    if let Some(task) = rt
        .stored()
        .stores()
        .tasks()
        .lookup_desktop_creation(&key, &digest)?
    {
        return Ok((task.id, true));
    }
    let (task, _) = task::add_task_with_options(
        rt,
        TaskAddParams {
            title,
            description,
            acceptance_criteria,
            priority,
            status: Some(TaskStatus::Proposed),
            crew,
            ..Default::default()
        },
        task::TaskAddOptions {
            agent,
            model,
            action_key: Some(&key),
            request_digest: Some(&digest),
        },
    )?;
    Ok((task.id, false))
}

fn default_priority() -> TaskPriority {
    TaskPriority::Medium
}

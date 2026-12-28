//! Authorization policy data, caller capability resolution, and execution policy bundle.

use orbit_common::governance::authorization::{
    CallerCapabilities, CallerEnvelope, CallerProvenance,
};
use orbit_config::{CodexExecutionPolicy, ExecutionEnvPolicy};
use orbit_policy::PolicyEngine;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::ResidentRight;
use std::collections::BTreeSet;

use crate::base::managed_env;

/// Canonical tool name of the delegated-human decision submission, named once for its admission.
pub(crate) const DECISION_SUBMIT_OPERATION_ID: &str = "orbit.decision.submit";

/// Canonical tool name of the decision digest. It shares the submission's
/// callback admission: the row exists for the registered channel's plugin,
/// which holds a callback session rather than a capability.
pub(crate) const DECISION_DIGEST_OPERATION_ID: &str = "orbit.decision.digest";

/// Canonical tool name of a decision answer. Agents reach it only as a
/// resident cycle's brokered `answer_triage` call.
pub(crate) const DECISION_ANSWER_OPERATION_ID: &str = "orbit.decision.answer";

/// Canonical tool name of the explicit ship submission, named once for its admission.
pub(crate) const WORKFLOW_SHIP_OPERATION_ID: &str = "orbit.workflow.ship";

/// Canonical tool name of a delivery pull request's landing.
pub(crate) const WORKFLOW_LAND_OPERATION_ID: &str = "orbit.workflow.land";

/// Canonical tool name of a delivery pull request's base-branch refresh.
pub(crate) const WORKFLOW_REFRESH_OPERATION_ID: &str = "orbit.workflow.refresh";

/// Canonical tool name of `orbit.task.recover` action `repilot`.
pub(crate) const TASK_REPILOT_OPERATION_ID: &str = "orbit.task.repilot";

/// Canonical tool name of `orbit.task.recover` action `requeue`.
pub(crate) const TASK_REQUEUE_OPERATION_ID: &str = "orbit.task.requeue";

/// Canonical tool name of `orbit.task.recover` action `resume_delivery`.
pub(crate) const TASK_RESUME_DELIVERY_OPERATION_ID: &str = "orbit.task.resume_delivery";

/// Canonical tool name of `orbit.task.recover` action `recover_claim`.
pub(crate) const TASK_RECOVER_CLAIM_OPERATION_ID: &str = "orbit.task.recover_claim";

/// Canonical tool name of the owner's execution-claim inspection.
pub(crate) const DRAIN_CLAIMS_OPERATION_ID: &str = "orbit.drain.claims";

/// Canonical tool name of the resident configuration write.
pub(crate) const CONFIG_SET_OPERATION_ID: &str = "orbit.config.set";

/// The operator-row tools a resident cycle reaches through its mandate's
/// rights instead: ship, re-pilot and requeue under `dispatch`, land under
/// `merge`, refresh under `refresh`, delivery recovery and the recovery of an
/// expired claim with no live run under `recover`, and a qualifying
/// final-recovery triage answer under `answer_triage`. Cross-workspace
/// writes are listed in `resident_workspace_write_right`.
const RESIDENT_CYCLE_RIGHT_GATED_OPERATIONS: &[&str] = &[
    WORKFLOW_SHIP_OPERATION_ID,
    WORKFLOW_LAND_OPERATION_ID,
    WORKFLOW_REFRESH_OPERATION_ID,
    TASK_REPILOT_OPERATION_ID,
    TASK_REQUEUE_OPERATION_ID,
    TASK_RECOVER_CLAIM_OPERATION_ID,
    DECISION_ANSWER_OPERATION_ID,
];

/// Policy engine and child-execution policies held by [`crate::base::Base`].
#[derive(Clone)]
pub(crate) struct OrbitPolicyContext {
    pub(crate) policy: PolicyEngine,
    pub(crate) execution_env_policy: ExecutionEnvPolicy,
    pub(crate) codex_execution_policy: CodexExecutionPolicy,
}

impl OrbitPolicyContext {
    pub(crate) fn new(
        policy: PolicyEngine,
        execution_env_policy: ExecutionEnvPolicy,
        codex_execution_policy: CodexExecutionPolicy,
    ) -> Self {
        Self {
            policy,
            execution_env_policy,
            codex_execution_policy,
        }
    }
}

/// Identity facts retained after operator admission.
#[derive(Debug)]
pub struct OperatorAuthorizer {
    pub provenance: CallerProvenance,
    /// Caller label an SSH-originated MCP session forwarded, for attribution
    /// in the durable admission. Never a grant [ORB-12564].
    pub remote_caller_machine_id: Option<String>,
}

/// Whether `tool` is an operator-row tool a resident cycle reaches through
/// its mandate's rights rather than the operator capability.
pub fn is_resident_cycle_right_gated_operation(tool: &str) -> bool {
    RESIDENT_CYCLE_RIGHT_GATED_OPERATIONS.contains(&tool)
        || resident_workspace_write_right(tool).is_some()
}

/// The read-only workflow status call a live resident may use in scope.
pub fn is_resident_drain_status_call(tool: &str, input: &serde_json::Value) -> bool {
    tool == "orbit.workflow.auto"
        && input
            .get("action")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|action| action.trim() == "status")
}

/// The operator-row reads a live resident cycle may make in scope without the
/// operator capability: drain status, and the owner's claim inspection, which
/// the cycle's guard holds to the `recover` right.
pub fn is_resident_drain_observation_call(tool: &str, input: &serde_json::Value) -> bool {
    tool == DRAIN_CLAIMS_OPERATION_ID || is_resident_drain_status_call(tool, input)
}

/// Whether `tool` is the owner's claim inspection.
pub fn is_drain_claims_read(tool: &str) -> bool {
    tool == DRAIN_CLAIMS_OPERATION_ID
}

/// The grant needed for a brokered write that can target another workspace.
pub fn resident_workspace_write_right(tool: &str) -> Option<ResidentRight> {
    match tool {
        TASK_RESUME_DELIVERY_OPERATION_ID => Some(ResidentRight::Recover),
        "orbit.pipeline.invoke" | "orbit.pipeline.cancel" => Some(ResidentRight::Jobs),
        _ => None,
    }
}

/// Whether `tool` is a write a resident cycle raises as an `orbit` act
/// instead of calling: a configuration key and an auto-task definition. A
/// cycle's direct call still reaches its broker, so the cycle guard refuses
/// it naming that route.
pub fn is_resident_act_route_operation(tool: &str) -> bool {
    matches!(
        tool,
        CONFIG_SET_OPERATION_ID | "orbit.auto_task.add" | "orbit.auto_task.update"
    )
}

/// Route a cross-workspace write through the resident's home broker so it
/// can authenticate the cycle and verify coverage before opening the target.
pub fn route_resident_workspace_write_to_broker(env: &orbit_common::Env, tool: &str) -> bool {
    (resident_workspace_write_right(tool).is_some() || is_resident_act_route_operation(tool))
        && env.orbit_plugin_broker().is_some()
        && managed_env::managed_run_context_run_id_from_env(env).is_some()
}

/// The signals that decide who made a call under `session`.
///
/// A worker's session is the run dispatcher's and counts alone. A call this
/// host answers for a plugin backend's child is the child's: this process's
/// operator override, terminal and agent envelope are the spawning caller's
/// and never decide it, and the routed session carries no grant, so plugin
/// tool authorization alone names its caller an agent. Every other call is
/// decided by the grants its session asserts, and by this process's envelope
/// only when it asserts none.
pub(crate) fn caller_envelope(
    env: &orbit_common::Env,
    session: &ToolSessionContext,
) -> CallerEnvelope {
    if session.worker_invocation.is_some() {
        CallerEnvelope::mcp_session(session)
    } else if orbit_tools::plugin::answering_host_routed_callback() {
        CallerEnvelope::routed_plugin_callback(session)
    } else {
        CallerEnvelope::from_process_env(env, session)
    }
}

/// Who made a call under `session`, and what that caller holds.
///
/// A handler that has to draw one more distinction *inside* an authorized call
/// asks here instead of reading `effective_capabilities` off the session. A
/// session's asserted set is not where every surface keeps its authority:
/// `orbit tool run` builds a session with no capabilities at all and expresses
/// the caller's authority in the process envelope, so a raw session read
/// refuses the owner on the owner's own machine [ORB-12582].
///
/// The resolution is the shared one, in the shared order: a session that
/// asserts grants is taken at its word, and the process envelope is consulted
/// only for a session that asserts nothing. An MCP session is therefore never
/// widened by whatever process happens to host its server — and a session that
/// asserts nothing does not reach a handler that calls this, because the
/// governed floor on that handler's tool refused it first.
pub fn resolved_caller(
    env: &orbit_common::Env,
    session: &ToolSessionContext,
) -> CallerCapabilities {
    CallerCapabilities::resolve(&caller_envelope(env, session))
}

/// The grants of [`resolved_caller`].
pub fn resolved_caller_capabilities(
    env: &orbit_common::Env,
    session: &ToolSessionContext,
) -> BTreeSet<McpCapability> {
    resolved_caller(env, session).grants().clone()
}

//! Shared entry adapter for CLI, Web, tool-host, and engine-host tool calls.

use orbit_common::OrbitError;
use orbit_common::security::redaction::{redact_all_error, redact_sensitive_env_response_json};
use orbit_tools::ToolContext;
use orbit_types::record::OrbitEvent;
use serde_json::Value;
use std::path::Path;

use crate::adapter::command::ToolEntryPoint::Mcp;
use crate::adapter::command::{
    ensure_tool_agent_facing_with_context, execute_named_repository_read,
    execute_tool_command_dispatch_with_session_context, execute_tool_command_with_session_context,
    run_tool_dry_run_with_session_context, stamp_plugin_call_binding,
    stamp_registered_tool_denial_liveness,
};
use crate::app::resident;
use crate::app::run::{ensure_run_not_terminal, plugin_call_binding};
use crate::app::tool_call::ToolAdmission;
use crate::app::tool_call::ToolInvocationPort;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::tool_exec::{
    CapabilityEnforcement, check_activity_tool_policy, corrupted_drain_identity,
    populate_filesystem_policy_context, resolve_task_id_from_context,
};
use crate::runtime::{check_worker_host_input, is_coordination_tool};

/// Application use cases reach tool execution through this port [ORB-22004].
/// Each method delegates to the inherent entry point of the same behaviour, so
/// audit rows and capability checks are unchanged.
impl ToolInvocationPort for Run {
    fn run_tool_command_with_session(
        &self,
        name: &str,
        input: Value,
        agent_override: Option<String>,
        model_override: Option<String>,
        session_context: orbit_types::tool::ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        execute_tool_command_with_session_context(
            self,
            name,
            input,
            agent_override,
            model_override,
            session_context,
        )
    }

    fn run_named_repository_read(
        &self,
        name: &str,
        input: Value,
        session_context: orbit_types::tool::ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        execute_named_repository_read(self, name, input, session_context)
    }

    fn run_tool_with_context(
        &self,
        name: &str,
        input: Value,
        tool_context: ToolContext,
    ) -> Result<Value, OrbitError> {
        run_tool_with_context(self, name, input, tool_context)
    }

    fn run_tool_with_enforcement(
        &self,
        name: &str,
        input: Value,
        tool_context: ToolContext,
        enforcement: CapabilityEnforcement,
    ) -> Result<Value, OrbitError> {
        run_tool_with_context_and_capability(self, name, input, tool_context, enforcement)
    }

    fn dry_run_tool(
        &self,
        name: &str,
        input: &Value,
        session_context: orbit_types::tool::ToolSessionContext,
    ) -> Result<ToolAdmission, OrbitError> {
        run_tool_dry_run_with_session_context(self.host(), name, input, session_context).map(
            |found| ToolAdmission {
                allowed: found.policy_allowed,
                denial: found.policy_denial_reason,
                missing: found.missing_params,
            },
        )
    }

    fn authorize_tool(
        &self,
        name: &str,
        input: &Value,
        tool_context: &ToolContext,
        enforcement: CapabilityEnforcement,
    ) -> Result<(), OrbitError> {
        authorize_registered_tool(self.host(), name, input, tool_context, enforcement)
    }
}

/// In-process owner transport. The accepting runtime still applies the
/// worker session's transaction fence; only execution-host routing is removed.
pub fn execute_owner_coordination(
    rt: &Run,
    name: &str,
    input: Value,
    mut session: orbit_types::tool::ToolSessionContext,
) -> Result<Value, OrbitError> {
    let binding = session
        .worker_invocation
        .as_ref()
        .ok_or_else(|| OrbitError::PolicyDenied("worker context required".into()))?;
    if rt.stored().automation_machine_identity() != Some(binding.owner_machine_id.as_str()) {
        return Err(OrbitError::PolicyDenied(
            "owner process identity mismatch".into(),
        ));
    }
    let owner = rt.without_worker_routing();
    session.process_machine_id = rt.stored().automation_machine_identity().map(str::to_owned);
    session
        .effective_capabilities
        .remove(&orbit_types::tool::McpCapability::Operator);
    // The worker routes the operation it resolved; the owner's dispatch
    // takes the family call a caller makes.
    let (name, input) = orbit_types::tool::tool_family_call(name, input);
    execute_tool_command_dispatch_with_session_context(
        &owner, &name, input, None, None, Mcp, session,
    )
    .map(|outcome| outcome.value)
}

pub(crate) fn execute_worker_projection(
    rt: &Run,
    name: &str,
    input: &Value,
    session: &orbit_types::tool::ToolSessionContext,
) -> Result<Option<Value>, OrbitError> {
    super::tool_host::worker_tools::execute(
        rt,
        session,
        orbit_tools::OrbitBuiltinAction::Task(match name {
            "orbit.task.update" => orbit_common::governance::task::TaskVerb::Update,
            "orbit.task.artifact.get" => orbit_common::governance::task::TaskVerb::ArtifactGet,
            _ => orbit_common::governance::task::TaskVerb::Show,
        }),
        input,
    )
}

pub fn run_tool(rt: &Run, name: &str, input: Value) -> Result<Value, OrbitError> {
    run_tool_with_context(rt, name, input, ToolContext::default())
}

/// Run a registered tool for a human-operated in-process adapter.
/// The trusted label lives in `ToolContext`, never in agent-controlled
/// input, so the ordinary public tool path remains family-validated.
pub fn run_tool_as_human(rt: &Run, name: &str, input: Value) -> Result<Value, OrbitError> {
    run_tool_with_context(
        rt,
        name,
        input,
        ToolContext {
            trusted_actor_label: Some("human".to_string()),
            ..Default::default()
        },
    )
}

pub(crate) fn run_tool_with_context(
    rt: &Run,
    name: &str,
    input: Value,
    tool_context: ToolContext,
) -> Result<Value, OrbitError> {
    run_tool_with_context_and_capability(
        rt,
        name,
        input,
        tool_context,
        CapabilityEnforcement::Enforce,
    )
}

pub(crate) fn run_tool_with_context_and_capability(
    rt: &Run,
    name: &str,
    input: Value,
    mut tool_context: ToolContext,
    capability_enforcement: CapabilityEnforcement,
) -> Result<Value, OrbitError> {
    rt.stored()
        .bind_worker_session(&mut tool_context.session_context)?;
    if !rt.host().tool_registry().has(name) {
        ensure_tool_agent_facing_with_context(rt.host(), name, &tool_context)?;
    }
    if tool_context.orbit_host.is_none() {
        let task_id = resolve_task_id_from_context(rt.base(), &tool_context)?;
        tool_context.orbit_host = Some(super::tool_host::build_orbit_tool_host(
            crate::Core::within_tool_entry(rt.clone()),
            task_id,
            super::tool_host::ToolHostRun::InProcess(tool_context.activity_binding.clone()),
            tool_context.session_context.clone(),
        ));
    }
    execute_registered_tool(rt, name, input, tool_context, capability_enforcement)
}

/// Admission shared by dispatch and dry-run, including input-dependent
/// capability floors. This never invokes a tool implementation.
pub(crate) fn authorize_registered_tool(
    rt: &Host,
    name: &str,
    input: &Value,
    tool_context: &ToolContext,
    capability_enforcement: CapabilityEnforcement,
) -> Result<(), OrbitError> {
    let resident_drain_status = match rt.admit_registered_tool(name, input, tool_context)? {
        Some(run_id) => {
            resident::resident_cycle_drain_status_allowed(rt.stored(), &run_id, name, input)?
        }
        None => false,
    };
    rt.authorize_admitted_tool(
        name,
        input,
        tool_context,
        capability_enforcement,
        resident_drain_status,
    )
}

/// Registered tool dispatch: routes a claimed worker's coordination call
/// through the owner coordinator and dispatches local registry
/// executions.
fn execute_registered_tool(
    rt: &Run,
    name: &str,
    input: Value,
    tool_context: ToolContext,
    capability_enforcement: CapabilityEnforcement,
) -> Result<Value, OrbitError> {
    // The host is already built, and this call does not replace it.
    // Read liveness before the context moves into the checked path.
    let live = resident_cycle_liveness_passed(rt.stored(), &tool_context);
    let result =
        execute_registered_tool_checked(rt, name, input, tool_context, capability_enforcement);
    if result.is_err() {
        // Admission reads liveness from this host's run id. Record the
        // same answer for the denial row, including when the call was
        // not a drain-status read and the exemption never ran.
        stamp_registered_tool_denial_liveness(live);
    }
    result
}

fn execute_registered_tool_checked(
    rt: &Run,
    name: &str,
    input: Value,
    mut tool_context: ToolContext,
    capability_enforcement: CapabilityEnforcement,
) -> Result<Value, OrbitError> {
    // Every check below keys on the operation a family call reaches.
    let (operation, input) = if orbit_types::tool::tool_family(name).is_some() {
        rt.host().tool_registry().resolve_tool_call(name, input)?
    } else {
        (name.to_string(), input)
    };
    let name = operation.as_str();
    // Before any projection, callback mint or owner-route shortcut.
    let plugin = rt.host().tool_registry().plugin_binding(name);
    tool_context.run_binding = None;
    tool_context.run_role = None;
    tool_context.run_binding_invocation = None;
    if let Some((binding, role)) = plugin_call_binding(
        rt,
        tool_context.activity_binding.as_ref(),
        plugin.as_ref().map(|p| p.provenance.name.as_str()),
        name,
        stamp_plugin_call_binding,
    )? {
        if let (Some(activity), Some(plugin_binding)) =
            (tool_context.activity_binding.as_ref(), plugin.as_ref())
        {
            let invocation_id = orbit_common::security::token::random_hex(32)?;
            tool_context.run_binding_invocation = Some(orbit_types::workflow::BoundRunInvocation {
                invocation_id,
                run_id: activity.job_run_id.clone(),
                plugin: plugin_binding.provenance.name.clone(),
                plugin_manifest_digest: plugin_binding.provenance.manifest_digest.clone(),
                operation: name.to_string(),
                workspace: rt.base().workspace_id()?,
                binding: binding.clone(),
                role_revision: role.role_revision.clone(),
            });
        }
        tool_context.run_binding = Some(binding);
        tool_context.run_role = Some(role);
    }
    if is_coordination_tool(name) {
        check_worker_host_input(&input, tool_context.session_context.worker_host_call)?;
    }
    if tool_context.cwd.is_none() {
        tool_context.cwd = std::env::current_dir()
            .ok()
            .map(|cwd| cwd.to_string_lossy().into_owned());
    }

    populate_filesystem_policy_context(rt.base(), &mut tool_context)?;

    authorize_registered_tool(
        rt.host(),
        name,
        &input,
        &tool_context,
        capability_enforcement,
    )?;
    check_activity_tool_policy(name, &tool_context).map_err(|error| match error {
        OrbitError::PolicyDenied(reason) => {
            rt.stored().record_activity_tool_policy_denial(
                name,
                &reason,
                &tool_context.session_context,
                capability_enforcement,
            );
            deny_activity_tool(rt.base(), name, reason)
        }
        error => error,
    })?;

    if tool_context.session_context.worker_invocation.is_some()
        && matches!(
            name,
            "orbit.task.add" | "orbit.task.artifact.put" | "orbit.task.update"
        )
        && let Some(run_id) = tool_context
            .orbit_host
            .as_ref()
            .and_then(|host| host.task_scope().run_id)
    {
        ensure_run_not_terminal(rt.stored().stores().jobs(), &run_id)?;
    }

    if let Some(owner) = rt.claim_owner()
        && is_coordination_tool(name)
    {
        let input = if name == "orbit.task.artifact.put" {
            orbit_tools::prepare_remote_task_artifact_put(
                input,
                tool_context.cwd.as_deref().map(Path::new),
                tool_context.workspace_root.as_deref(),
                tool_context.session_context.transport,
            )?
        } else {
            input
        };
        return owner.call(name, input, tool_context.session_context);
    }

    if ((matches!(name, "orbit.task.show" | "orbit.task.artifact.get")
        && input.get("_worker_read").is_some())
        || (name == "orbit.task.update"
            && (input.get("_worker_update").is_some() || input.get("_worker_steering").is_some())))
        && let Some(output) =
            execute_worker_projection(rt, name, &input, &tool_context.session_context)?
    {
        return Ok(output);
    }

    if plugin.is_some() {
        // Callback sessions inherit the workspace this host resolved.
        tool_context.session_context.workspace_id = rt.base().workspace_id().ok();
        if tool_context.trusted_actor_label.is_none() {
            tool_context.trusted_actor_label = rt
                .base()
                .actor()
                .resolve_write_label(
                    tool_context.agent_name.as_deref(),
                    tool_context.model_name.as_deref(),
                )
                .ok();
        }
    }
    let output = match rt
        .host()
        .tool_registry()
        .execute(name, &tool_context, input)
        .map_err(redact_all_error)
    {
        Ok(output) => output,
        Err(error) if error.is_policy_denial() => {
            rt.base().with_mutation(|| {
                Ok((
                    (),
                    OrbitEvent::PolicyDenied {
                        tool: name.to_string(),
                    },
                ))
            })?;
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    let output = redact_sensitive_env_response_json(output);

    rt.base().with_mutation(|| {
        Ok((
            (),
            OrbitEvent::ToolExecuted {
                name: name.to_string(),
            },
        ))
    })?;

    if (name == "orbit.task.pull" || name.starts_with("orbit.drain."))
        && let Some(field) = corrupted_drain_identity(&output)
    {
        // A mutating call may already have committed. Its caller must
        // reconcile/replay the same request, never invent a replacement.
        let message = format!(
            "owner reply identity field `{field}` contains an environment redaction artefact; retry the same request"
        );
        return Err(match name {
            "orbit.drain.probe" | "orbit.drain.receipt.lookup" | "orbit.drain.claims" => {
                OrbitError::OwnerNegotiation(message)
            }
            _ => OrbitError::OutcomeUnknown {
                mcp_call_id: tool_context
                    .session_context
                    .mcp_call_id
                    .clone()
                    .unwrap_or_else(|| format!("redacted-reply:{name}")),
                message,
            },
        });
    }

    Ok(output)
}

/// Whether the run this call is bound to is a live resident cycle.
///
/// This is the liveness half of the drain-status exemption, read from the
/// same host run id, including for a call that never reached that
/// exemption because it omitted `mode`.
fn resident_cycle_liveness_passed(rt: &Stored, tool_context: &ToolContext) -> bool {
    tool_context
        .orbit_host
        .as_ref()
        .and_then(|host| host.task_scope().run_id)
        .is_some_and(|run_id| resident::is_live_resident_cycle_run(rt, &run_id))
}

/// Record an activity tool-policy refusal and build its error. An audit
/// write failure surfaces instead, so a refusal is never unrecorded.
fn deny_activity_tool(rt: &Base, name: &str, reason: String) -> OrbitError {
    match rt.with_mutation(|| {
        Ok((
            (),
            OrbitEvent::PolicyDenied {
                tool: name.to_string(),
            },
        ))
    }) {
        Ok(()) => OrbitError::PolicyDenied(reason),
        Err(error) => error,
    }
}

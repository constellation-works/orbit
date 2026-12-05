//! `OrbitRuntime` tool entry methods: the CLI and in-process entry points and
//! the runtime-backed dispatch that resolves identity, policy and capability.

use orbit_common::observability::audit_id::audit_execution_id;
use orbit_common::{Env, NoticeRefusalCode, OrbitError};
use orbit_tools::{ToolContext, ToolExecutionKind};
use orbit_types::tool::{
    ToolSessionContext, is_tool_family_operation, tool_family, tool_family_action,
};
use serde_json::Value;
use std::path::Path;

use super::super::audit::{
    managed_run_context, reservation_owner_from_env, resolve_agent_identity_for_entry_point,
};
use super::super::callback::{
    enforce_plugin_callback_allowlist, read_activity_tool_policy_from_env,
    read_proc_allowed_programs_from_env, read_proc_disallowed_programs_from_env,
    read_proc_spawn_budget_from_env,
};
use super::audit_store::{
    AuditedToolCall, BrokeredAudit, ToolDispatchAuditContext, ToolDispatchOutcome,
    execute_tool_dispatch_with_audit_store, stamp_registered_tool_denial_liveness_if_absent,
};
#[cfg(unix)]
use super::entry::broker_entry_point;
use super::entry::{ToolEntryPoint, mark_tool_audit_recorded, tool_suggestion_context};
use crate::OrbitRuntime;
use crate::adapter::command::dispatch::is_notice_mutation;
#[cfg(unix)]
use crate::app::resident;
use crate::runtime::tool_exec::{CapabilityEnforcement, populate_filesystem_policy_context};

/// One tool command as its caller makes it: the tool, its input, the
/// caller's identity overrides, the entry point and the invocation envelope.
#[derive(Debug)]
pub struct ToolCommandCall<'a> {
    /// The tool or tool-family name the caller gave.
    pub name: &'a str,
    /// The call's input.
    pub input: Value,
    /// The agent the caller names in place of the resolved one.
    pub agent_override: Option<String>,
    /// The model the caller names in place of the resolved one.
    pub model_override: Option<String>,
    /// The entry point the call arrived through.
    pub entry_point: ToolEntryPoint,
    /// The caller's invocation envelope.
    pub session_context: ToolSessionContext,
}

impl OrbitRuntime {
    /// Execute a tool by name and return its JSON value. CLI-callers use this
    /// path; the runtime tags the audit row with [`ToolEntryPoint::Cli`].
    pub fn execute_tool_command(
        &self,
        name: &str,
        input: Value,
        agent_override: Option<String>,
        model_override: Option<String>,
    ) -> Result<Value, OrbitError> {
        self.execute_tool_command_dispatch(
            name,
            input,
            agent_override,
            model_override,
            ToolEntryPoint::Cli,
        )
        .map(|outcome| outcome.value)
    }

    /// Execute a local CLI tool call with a caller-supplied invocation
    /// envelope. The CLI owns machine identity discovery; Core owns dispatch
    /// and persists the resulting audit context.
    pub fn execute_tool_command_with_session_context(
        &self,
        name: &str,
        input: Value,
        agent_override: Option<String>,
        model_override: Option<String>,
        session_context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        self.execute_tool_command_dispatch_with_session_context(
            name,
            input,
            agent_override,
            model_override,
            ToolEntryPoint::Cli,
            session_context,
        )
        .map(|outcome| outcome.value)
    }

    /// Execute a tool by name and return both the value and whether the
    /// runtime persisted an audit row. Callers that need to suppress a
    /// duplicate higher-level audit emission read `audit_recorded` (also
    /// available out-of-band via [`super::take_tool_audit_recorded`]).
    pub fn execute_tool_command_dispatch(
        &self,
        name: &str,
        input: Value,
        agent_override: Option<String>,
        model_override: Option<String>,
        entry_point: ToolEntryPoint,
    ) -> Result<ToolDispatchOutcome, OrbitError> {
        self.execute_tool_command_dispatch_with_session_context(
            name,
            input,
            agent_override,
            model_override,
            entry_point,
            ToolSessionContext::default(),
        )
    }

    pub fn execute_tool_command_dispatch_with_session_context(
        &self,
        name: &str,
        input: Value,
        agent_override: Option<String>,
        model_override: Option<String>,
        entry_point: ToolEntryPoint,
        session_context: ToolSessionContext,
    ) -> Result<ToolDispatchOutcome, OrbitError> {
        let env = self.execution_env_policy().process_env();
        self.execute_tool_command_dispatch_with_session_context_and_env(
            env,
            ToolCommandCall {
                name,
                input,
                agent_override,
                model_override,
                entry_point,
                session_context,
            },
        )
    }

    /// Execute a tool using the caller's captured process environment.
    ///
    /// Transport adapters that own the process environment pass their startup
    /// snapshot here. Runtime-only callers can use
    /// [`Self::execute_tool_command_dispatch_with_session_context`], which uses
    /// the environment captured when the runtime was composed.
    pub fn execute_tool_command_dispatch_with_session_context_and_env(
        &self,
        env: &Env,
        call: ToolCommandCall<'_>,
    ) -> Result<ToolDispatchOutcome, OrbitError> {
        let ToolCommandCall {
            name,
            input,
            agent_override,
            model_override,
            entry_point,
            mut session_context,
        } = call;
        // The authorization decision and entry-point row describe one call.
        // CLI invocations have no transport-minted trace, so create it here
        // before either path receives the session (and preserve MCP's trace).
        if session_context
            .trace_id
            .as_deref()
            .is_none_or(str::is_empty)
        {
            session_context.trace_id = Some(audit_execution_id("tool-call"));
        }
        // A family call names its action; from here on the call is that
        // action's operation, which authorization, routing and the audit row
        // key on. A family operation's own name, or a `family:action` name,
        // is not a tool: either is refused with the family call that reaches
        // the operation. A refusal here is this caller's to audit, under the
        // name it gave.
        let operation;
        let input = if tool_family(name).is_some()
            || is_tool_family_operation(name)
            || tool_family_action(name).is_some()
        {
            match self.tool_registry().resolve_tool_call(name, input.clone()) {
                Ok((resolved, resolved_input)) => {
                    operation = resolved;
                    resolved_input
                }
                Err(error) => {
                    return self.execute_tool_dispatch_with(
                        env,
                        name,
                        input,
                        ToolDispatchAuditContext {
                            agent_override,
                            model_override,
                            entry_point,
                            session_context: Some(session_context),
                            brokered: None,
                            orchestrator_model: None,
                        },
                        |_| Err(error),
                    );
                }
            }
        } else {
            operation = name.to_string();
            input
        };
        let name = operation.as_str();
        // A plugin backend's decision-channel callbacks read a store its
        // sandbox denies, so its descendants hand them to the host that
        // spawned it, which audits what it dispatches. A route that did not
        // answer is this caller's to audit; never answered locally instead.
        if let Some(outcome) = orbit_tools::plugin::forward_host_routed_callback(
            env,
            &self.global_root(),
            name,
            &input,
        ) {
            let error = match outcome {
                orbit_tools::plugin::HostRouteOutcome::Answered(result) => {
                    mark_tool_audit_recorded();
                    return result.map(|value| ToolDispatchOutcome {
                        value,
                        audit_recorded: false,
                    });
                }
                orbit_tools::plugin::HostRouteOutcome::Unanswered(error) => error,
            };
            return self.execute_tool_dispatch_with(
                env,
                name,
                input,
                ToolDispatchAuditContext {
                    agent_override,
                    model_override,
                    entry_point,
                    session_context: Some(session_context),
                    brokered: None,
                    orchestrator_model: None,
                },
                |_| Err(error),
            );
        }
        // The broker audits dispatched plugin calls, host-credentialed reads
        // and managed notice mutations. Claimed notices use the owner route
        // below. Broker refusals are never retried through local execution.
        #[cfg(unix)]
        let host_read = crate::runtime::plugin::broker::is_host_credentialed_read(name);
        #[cfg(unix)]
        let notice_write = is_notice_mutation(name)
            && self.run().claim_owner().is_none()
            && session_context.worker_invocation.is_none();
        // A resident cycle's ship is brokered for the same reason: the leaf's
        // worker must start beside the cycle's sandbox, not inside it. Its
        // decision raise is brokered because the raise's lock lies in the
        // `.orbit` that sandbox mounts read-only. The broker reads local drain
        // status and the claim inspection using the run it authenticated, and
        // recovers an expired claim where the owner's claim journal is
        // written. Its landing and its move of
        // a task to `done` are brokered because they reach the forge with the
        // host's `gh` credentials.
        #[cfg(unix)]
        let resident_workspace_right =
            crate::runtime::authorization::resident_workspace_write_right(name);
        #[cfg(unix)]
        let resident_call = (crate::runtime::plugin::broker::is_brokered_resident_tool(name)
            || crate::runtime::plugin::broker::is_brokered_resident_completion(name, &input)
            || crate::runtime::authorization::is_resident_drain_observation_call(name, &input))
            && {
                let run_id = crate::runtime::run_input::managed_run_context_run_id_from_env(env);
                if resident_workspace_right == Some(orbit_types::workflow::ResidentRight::Jobs) {
                    // A cycle known to lack jobs keeps the ordinary operator
                    // refusal. Otherwise let its broker check the live grant.
                    run_id
                        .as_deref()
                        .and_then(|run_id| resident::live_cycle_home_grant(self, run_id))
                        .map(|(_, grant)| {
                            !grant.observe_only
                                && grant
                                    .rights
                                    .contains(&orbit_types::workflow::ResidentRight::Jobs)
                        })
                        .unwrap_or_else(|| self.env_names_resident_cycle(env))
                } else {
                    self.env_names_resident_cycle(env)
                        || (resident_workspace_right.is_some()
                            && run_id.is_some_and(|run_id| {
                                resident::is_live_resident_cycle_run(self, &run_id)
                            }))
                }
            };
        #[cfg(unix)]
        if let Some(socket) = env.orbit_plugin_broker()
            && session_context.application.is_none()
            && env.orbit_application_credential_fd().is_none()
            && (host_read
                || notice_write
                || resident_call
                || self.tool_registry().plugin_binding(name).is_some())
        {
            let forwarded = input.clone();
            let cwd = std::env::current_dir()?;
            // The CLI/MCP adapter already resolved an explicit workspace
            // selector to this runtime. Send its logical identity so the
            // broker can reject a selector for another run, even when the
            // original spelling was a checkout path.
            let workspace = input
                .get("workspace")
                .and_then(Value::as_str)
                .map(|_| self.workspace_id())
                .transpose()?;
            let result = crate::runtime::plugin::broker::forward_call_with_status(
                Path::new(socket),
                name,
                forwarded,
                &cwd,
                workspace.as_deref(),
                broker_entry_point(entry_point),
            );
            let value = match result {
                Ok(value) => {
                    mark_tool_audit_recorded();
                    value
                }
                Err(crate::runtime::plugin::broker::ForwardCallError::BrokerAudit(error)) => {
                    mark_tool_audit_recorded();
                    return Err(error);
                }
                Err(crate::runtime::plugin::broker::ForwardCallError::CallerAudit(error)) => {
                    return self.execute_tool_dispatch_with(
                        env,
                        name,
                        input,
                        ToolDispatchAuditContext {
                            agent_override,
                            model_override,
                            entry_point,
                            session_context: Some(session_context),
                            brokered: None,
                            orchestrator_model: None,
                        },
                        |_| Err(error),
                    );
                }
            };
            return Ok(ToolDispatchOutcome {
                value,
                audit_recorded: false,
            });
        }
        // A claimed worker's owner calls go to the broker too: the claim's
        // owner is reached over SSH, which the sandbox masks. The broker
        // writes the audit row for what it answers, naming this caller as the
        // peer; a refusal made here is audited below like any other.
        #[cfg(unix)]
        let mut claimed_owner_refusal = None;
        #[cfg(unix)]
        match if session_context.application.is_some()
            || env.orbit_application_credential_fd().is_some()
        {
            None
        } else {
            super::super::claimed::bridge_claimed_owner_call_with_env(
                env,
                &self.global_root(),
                crate::adapter::command::dispatch::claimed::ClaimedOwnerCall {
                    binding: self.run().claim_owner().map(|owner| owner.binding()),
                    process_machine_id: self.automation_machine_identity(),
                    name,
                    input: &input,
                    cwd: &std::env::current_dir()?,
                    workspace_root: &self.paths().repo_root,
                    entry_point,
                },
            )
        } {
            Some(super::super::claimed::ClaimedOwnerRoute::Forwarded(result)) => {
                mark_tool_audit_recorded();
                return Ok(ToolDispatchOutcome {
                    value: result?,
                    audit_recorded: false,
                });
            }
            Some(super::super::claimed::ClaimedOwnerRoute::Refused(error)) => {
                claimed_owner_refusal = Some(error);
            }
            None => {}
        }
        let audit_session_context = session_context.clone();
        self.execute_tool_dispatch_with(
            env,
            name,
            input,
            ToolDispatchAuditContext {
                agent_override: agent_override.clone(),
                model_override: model_override.clone(),
                entry_point,
                session_context: Some(audit_session_context),
                brokered: None,
                orchestrator_model: None,
            },
            |input| {
                let enforcement = match entry_point {
                    ToolEntryPoint::Cli => CapabilityEnforcement::Enforce,
                    ToolEntryPoint::Mcp => CapabilityEnforcement::McpSessionOnly,
                };
                let application =
                    self.admit_application_call(name, &input, &mut session_context, enforcement)?;
                if application {
                    if let Some(output) =
                        self.execute_application_builtin(name, &input, &session_context)?
                    {
                        return Ok(output);
                    }
                    if let Some(output) =
                        self.execute_application_read(name, &input, &session_context)?
                    {
                        return Ok(output);
                    }
                }
                #[cfg(unix)]
                if self.tool_registry().plugin_binding(name).is_some() {
                    crate::runtime::plugin::broker::refuse_unbrokered_call(
                        &self.global_root(),
                        name,
                    )?;
                }
                self.ensure_tool_agent_facing_with_context(
                    name,
                    &tool_suggestion_context(env, entry_point, session_context.clone()),
                )?;
                #[cfg(unix)]
                if let Some(error) = claimed_owner_refusal {
                    return Err(error);
                }
                if is_notice_mutation(name)
                    && (env.orbit_managed_run_context().is_some()
                        || env.orbit_plugin_broker().is_some())
                {
                    self.bind_worker_session(&mut session_context)?;
                    if session_context.worker_invocation.is_none() {
                        return Err(OrbitError::notice_refused(
                            NoticeRefusalCode::PosterUnidentified,
                            "managed notice writes require a host-attested activity binding",
                        ));
                    }
                }
                #[cfg(unix)]
                if host_read {
                    crate::runtime::plugin::broker::refuse_unbrokered_host_read(
                        &self.global_root(),
                        name,
                    )?;
                }
                let trusted_env = entry_point != ToolEntryPoint::Mcp || managed_run_context(env);
                let activity_tool_policy = if trusted_env {
                    read_activity_tool_policy_from_env(env)
                } else {
                    Default::default()
                };
                let (agent_name, model_name) = resolve_agent_identity_for_entry_point(
                    env,
                    entry_point,
                    agent_override,
                    model_override,
                )?;
                let proc_allowed_programs = if trusted_env {
                    read_proc_allowed_programs_from_env(env)
                } else {
                    Vec::new()
                };
                let proc_disallowed_programs = if trusted_env {
                    read_proc_disallowed_programs_from_env(env)
                } else {
                    None
                };
                let proc_spawn_activity_scoped = managed_run_context(env);
                // Only a managed run's envelope carries an activity deadline;
                // an interactive call keeps the unscoped ceiling.
                let proc_spawn_budget = if proc_spawn_activity_scoped {
                    read_proc_spawn_budget_from_env(env)
                } else {
                    None
                };
                let proc_spawn_environment = Some(self.agent_environment(&[]));
                let cwd = std::env::current_dir()
                    .ok()
                    .map(|path| path.to_string_lossy().into_owned());
                let mut tool_context = ToolContext {
                    cwd,
                    session_context,
                    allowed_tools: activity_tool_policy.allowed_tools,
                    tool_deny_policy: activity_tool_policy.deny_policy,
                    agent_name,
                    model_name,
                    workspace_root: None,
                    proc_allowed_programs,
                    proc_disallowed_programs,
                    proc_spawn_environment,
                    proc_spawn_activity_scoped,
                    proc_spawn_budget,
                    reservation_owner: reservation_owner_from_env(env),
                    ..Default::default()
                };
                if proc_spawn_activity_scoped {
                    populate_filesystem_policy_context(self, &mut tool_context)?;
                }
                let capability_enforcement = match entry_point {
                    ToolEntryPoint::Cli => CapabilityEnforcement::Enforce,
                    ToolEntryPoint::Mcp => CapabilityEnforcement::McpSessionOnly,
                };
                if self.tool_registry().plugin_binding(name).is_some() {
                    use crate::app::plugin::{Command, Outcome, ToolCall, exec};

                    let core = crate::Core::within_tool_entry(self.clone());
                    let Outcome::ToolOutput(output) = exec(
                        &core,
                        Command::InvokeTool(Box::new(ToolCall {
                            name,
                            input,
                            context: tool_context,
                            enforcement: capability_enforcement,
                        })),
                    )?
                    else {
                        unreachable!("plugin tool returned an unrelated outcome");
                    };
                    Ok(output)
                } else {
                    self.run_tool_with_context_and_capability(
                        name,
                        input,
                        tool_context,
                        capability_enforcement,
                    )
                }
            },
        )
    }

    /// Run an in-process tool implementation inside the same audit boundary
    /// used by registry-backed tool dispatch.
    ///
    /// Transport adapters use this for tools whose implementation deliberately
    /// lives outside the runtime registry. Policy checks belong inside
    /// `dispatch` so a rejection is captured by the resulting audit row.
    pub fn execute_in_process_tool_dispatch<F>(
        &self,
        name: &str,
        input: Value,
        entry_point: ToolEntryPoint,
        session_context: ToolSessionContext,
        dispatch: F,
    ) -> Result<ToolDispatchOutcome, OrbitError>
    where
        F: FnOnce(Value) -> Result<Value, OrbitError>,
    {
        let env = self.execution_env_policy().process_env();
        self.execute_tool_dispatch_with(
            env,
            name,
            input,
            ToolDispatchAuditContext {
                agent_override: None,
                model_override: None,
                entry_point,
                session_context: Some(session_context),
                brokered: None,
                orchestrator_model: None,
            },
            dispatch,
        )
    }

    /// Run a plugin call a run's broker admitted inside the audit boundary,
    /// recording it under `brokered` instead of this process's context.
    /// Policy checks belong inside `dispatch` so a refusal lands on the row.
    pub(in crate::adapter::command::dispatch) fn execute_brokered_dispatch<F>(
        &self,
        name: &str,
        input: Value,
        entry_point: ToolEntryPoint,
        session_context: ToolSessionContext,
        brokered: BrokeredAudit,
        dispatch: F,
    ) -> Result<ToolDispatchOutcome, OrbitError>
    where
        F: FnOnce(Value) -> Result<Value, OrbitError>,
    {
        let env = self.execution_env_policy().process_env();
        self.execute_tool_dispatch_with(
            env,
            name,
            input,
            ToolDispatchAuditContext {
                agent_override: None,
                model_override: None,
                entry_point,
                session_context: Some(session_context),
                brokered: Some(brokered),
                orchestrator_model: None,
            },
            dispatch,
        )
    }

    fn execute_tool_dispatch_with<F>(
        &self,
        env: &Env,
        name: &str,
        input: Value,
        audit: ToolDispatchAuditContext,
        dispatch: F,
    ) -> Result<ToolDispatchOutcome, OrbitError>
    where
        F: FnOnce(Value) -> Result<Value, OrbitError>,
    {
        let execution_kind = self
            .tool_registry()
            .execution_kind(name)
            .unwrap_or(ToolExecutionKind::Mutating);
        // A plugin-backed entry stamps its identity on the audit row (design
        // `docs/design/plugins/2_design.md` §4.4). The registry is the only
        // source: tool input never names a plugin.
        let plugin = self
            .tool_registry()
            .plugin_binding(name)
            .map(|binding| binding.provenance.clone());
        let mut audit = audit;
        if audit.orchestrator_model.is_none() {
            audit.orchestrator_model = audit
                .session_context
                .as_ref()
                .and_then(|session| session.orchestrator.as_deref())
                .and_then(|name| orbit_types::identity::find_crew(name, self.settings().crews()))
                .map(|crew| crew.assignment.model)
                .filter(|model| !model.trim().is_empty());
        }
        let mut application_session = audit.session_context.clone().unwrap_or_default();
        let application_enforcement = match audit.entry_point {
            ToolEntryPoint::Cli => CapabilityEnforcement::Enforce,
            ToolEntryPoint::Mcp => CapabilityEnforcement::McpSessionOnly,
        };
        execute_tool_dispatch_with_audit_store(
            env,
            AuditedToolCall {
                name,
                input,
                execution_kind,
                plugin,
            },
            audit,
            |params, invocation| self.record_audit_event_with_invocation(params, invocation),
            |input| {
                let result = (|| {
                    self.admit_application_call(
                        name,
                        &input,
                        &mut application_session,
                        application_enforcement,
                    )?;
                    enforce_plugin_callback_allowlist(
                        env,
                        &self.global_root(),
                        self.stores().host_store(),
                        name,
                    )?;
                    dispatch(input)
                })();
                if result.is_err() {
                    // The registered-tool path stamps the host's run when it
                    // handled the call. A refusal before that still records
                    // whether the managed run this call's env names is a live
                    // cycle.
                    let live = crate::runtime::run_input::managed_run_context_run_id_from_env(env)
                        .is_some_and(|run_id| {
                            crate::app::resident::is_live_resident_cycle_run(self, &run_id)
                        });
                    stamp_registered_tool_denial_liveness_if_absent(live);
                }
                result
            },
        )
    }
}

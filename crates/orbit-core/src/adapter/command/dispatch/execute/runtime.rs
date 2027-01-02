//! `Run` tool entry methods: the CLI and in-process entry points and
//! the runtime-backed dispatch that resolves identity, policy and capability.

use orbit_common::observability::audit_id::audit_execution_id;
use orbit_common::observability::trace::TraceContext;
use orbit_common::{Env, NoticeRefusalCode, OrbitError};
use orbit_tools::{ToolContext, ToolExecutionKind};
use orbit_types::tool::{
    ToolSessionContext, is_tool_family_operation, tool_family, tool_family_action,
};
use serde_json::Value;
use std::path::Path;

use super::audit_store::{
    AuditedToolCall, BrokeredAudit, ToolDispatchAuditContext, ToolDispatchOutcome,
    execute_tool_dispatch_with_audit_store, stamp_registered_tool_denial_liveness_if_absent,
};
#[cfg(unix)]
use super::entry::broker_entry_point;
use super::entry::{ToolEntryPoint, mark_tool_audit_recorded, tool_suggestion_context};
use crate::adapter::command::dispatch::audit::{
    managed_run_context, reservation_owner_from_env, resolve_agent_identity_for_entry_point,
};
use crate::adapter::command::dispatch::callback::{
    enforce_plugin_callback_allowlist, read_activity_tool_policy_from_env,
    read_proc_allowed_programs_from_env, read_proc_disallowed_programs_from_env,
    read_proc_spawn_budget_from_env,
};
use crate::adapter::command::dispatch::claimed::ClaimedOwnerRoute::{Forwarded, Refused};
use crate::adapter::command::dispatch::claimed::{
    ClaimedOwnerCall, bridge_claimed_owner_call_with_env,
};
use crate::adapter::command::dispatch::is_notice_mutation;
use crate::adapter::command::ensure_tool_agent_facing_with_context;
use crate::adapter::tool_execution::run_tool_with_context_and_capability;
#[cfg(unix)]
use crate::app::resident;
use crate::app::resident::is_live_resident_cycle_run;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::authorization::{
    is_resident_drain_observation_call, resident_workspace_write_right,
};
#[cfg(unix)]
use crate::runtime::is_coordination_tool;
use crate::runtime::plugin::HOST_CALL_WAIT;
use crate::runtime::plugin::broker::ForwardCallError::{BrokerAudit, CallerAudit};
use crate::runtime::plugin::broker::{
    BROKERED_RESIDENT_ANSWER_TOOL, forward_call_with_status, is_brokered_resident_completion,
    is_brokered_resident_tool, is_host_credentialed_read, refuse_unbrokered_call,
    refuse_unbrokered_host_read, runs_in_caller,
};
use crate::runtime::run_input::managed_run_context_run_id_from_env;
use crate::runtime::stored::ReportKey;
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

/// What a forwarded call reads, which decides whether the run's broker is told
/// the workspace the call was opened in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ForwardedSubject {
    /// Whatever the opened workspace holds.
    OpenedWorkspace,
    /// The GitHub repository the input names, or none (the auth probe),
    /// whichever workspace sends it.
    NamedRepository,
}

/// Execute a tool by name and return its JSON value. CLI-callers use this
/// path; the runtime tags the audit row with [`ToolEntryPoint::Cli`].
pub fn execute_tool_command(
    rt: &Run,
    name: &str,
    input: Value,
    agent_override: Option<String>,
    model_override: Option<String>,
) -> Result<Value, OrbitError> {
    execute_tool_command_dispatch(
        rt,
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
    rt: &Run,
    name: &str,
    input: Value,
    agent_override: Option<String>,
    model_override: Option<String>,
    session_context: ToolSessionContext,
) -> Result<Value, OrbitError> {
    execute_tool_command_dispatch_with_session_context(
        rt,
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
    rt: &Run,
    name: &str,
    input: Value,
    agent_override: Option<String>,
    model_override: Option<String>,
    entry_point: ToolEntryPoint,
) -> Result<ToolDispatchOutcome, OrbitError> {
    execute_tool_command_dispatch_with_session_context(
        rt,
        name,
        input,
        agent_override,
        model_override,
        entry_point,
        ToolSessionContext::default(),
    )
}

pub fn execute_tool_command_dispatch_with_session_context(
    rt: &Run,
    name: &str,
    input: Value,
    agent_override: Option<String>,
    model_override: Option<String>,
    entry_point: ToolEntryPoint,
    session_context: ToolSessionContext,
) -> Result<ToolDispatchOutcome, OrbitError> {
    let env = rt.base().environment().tool_dispatch_environment();
    execute_tool_command_dispatch_with_session_context_and_env(
        rt,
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

/// A host-credentialed read a use case makes of a workspace it opened itself,
/// naming that workspace's repository in `input`, or the auth probe ahead of
/// such reads, which reads no repository. It is not a read the adapter opened
/// in that workspace, so a sandboxed caller forwards it without the workspace
/// and the run's broker reads the named repository.
pub(crate) fn execute_named_repository_read(
    rt: &Run,
    name: &str,
    input: Value,
    session_context: ToolSessionContext,
) -> Result<Value, OrbitError> {
    let env = rt.base().environment().tool_dispatch_environment();
    dispatch_tool_call(
        rt,
        env,
        ToolCommandCall {
            name,
            input,
            agent_override: None,
            model_override: None,
            entry_point: ToolEntryPoint::Cli,
            session_context,
        },
        ForwardedSubject::NamedRepository,
    )
    .map(|outcome| outcome.value)
}

/// Execute a tool using the caller's captured process environment.
///
/// Transport adapters that own the process environment pass their startup
/// snapshot here. Runtime-only callers can use
/// [`Self::execute_tool_command_dispatch_with_session_context`], which uses
/// the environment captured when the runtime was composed.
pub fn execute_tool_command_dispatch_with_session_context_and_env(
    rt: &Run,
    env: &Env,
    call: ToolCommandCall<'_>,
) -> Result<ToolDispatchOutcome, OrbitError> {
    dispatch_tool_call(rt, env, call, ForwardedSubject::OpenedWorkspace)
}

fn dispatch_tool_call(
    rt: &Run,
    env: &Env,
    call: ToolCommandCall<'_>,
    subject: ForwardedSubject,
) -> Result<ToolDispatchOutcome, OrbitError> {
    let ToolCommandCall {
        name,
        input,
        agent_override,
        model_override,
        entry_point,
        mut session_context,
    } = call;
    // Only a Unix caller has a broker to tell.
    #[cfg(not(unix))]
    let _ = subject;
    // The authorization decision and entry-point row describe one call.
    // CLI invocations have no transport-minted trace, so create it here
    // before either path receives the session (and preserve MCP's trace).
    // A call an approved act runs belongs to the action that approved it.
    if session_context
        .trace_id
        .as_deref()
        .is_none_or(str::is_empty)
    {
        session_context.trace_id = Some(TraceContext::current().map_or_else(
            || audit_execution_id("tool-call"),
            |action| action.trace_id().to_string(),
        ));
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
        match rt
            .host()
            .tool_registry()
            .resolve_tool_call(name, input.clone())
        {
            Ok((resolved, resolved_input)) => {
                operation = resolved;
                resolved_input
            }
            Err(error) => {
                return record_error_in_hand(
                    rt.host(),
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
                    error,
                );
            }
        }
    } else {
        operation = name.to_string();
        input
    };
    let name = operation.as_str();
    // A confined plugin backend's descendant runs no host-run tool itself:
    // it hands each to the host that spawned the backend, which decides,
    // audits and runs it under the session it minted. An unconfined one
    // hands over only its decision-channel callbacks. A call the host did
    // not answer is this caller's to audit, and is never run here instead.
    // Everything the holder keeps goes on below.
    if let Some(holder) = orbit_tools::plugin::callback_holder(env, &rt.base().global_root()) {
        let audit_context = || ToolDispatchAuditContext {
            agent_override: agent_override.clone(),
            model_override: model_override.clone(),
            entry_point,
            session_context: Some(session_context.clone()),
            brokered: None,
            orchestrator_model: None,
        };
        if holder == orbit_tools::plugin::CallbackHolder::Confined
            && name == orbit_tools::PIPELINE_WAIT_TOOL
        {
            // The wait loop sleeps in its caller and each status check is
            // the host's to answer. No route carries that check yet, so the
            // loop would read and write this process's own stores.
            return record_error_in_hand(
                rt.host(),
                env,
                name,
                input,
                audit_context(),
                OrbitError::PolicyDenied(format!(
                    "'{name}' is not available to a plugin backend: its wait loop runs in \
                     the caller, and a plugin backend has no host to answer its status checks"
                )),
            );
        }
        let caller_side = orbit_tools::runs_in_caller(rt.host().tool_registry(), name);
        if holder.forwards(name, caller_side) {
            // The key the host records on its row for this call, and an
            // unknown outcome names.
            let key = ReportKey::fresh().to_string();
            let outcome = match rt.base().logical_workspace_id() {
                Ok(workspace) => orbit_tools::plugin::forward_host_routed_callback(
                    orbit_tools::plugin::HostRouteCall {
                        tool: name,
                        input: &input,
                        workspace: Some(&workspace),
                        entry_point: entry_point.into(),
                        key: &key,
                        wait: HOST_CALL_WAIT,
                    },
                ),
                Err(error) => orbit_tools::plugin::HostRouteOutcome::Unanswered(error),
            };
            let error = match outcome {
                orbit_tools::plugin::HostRouteOutcome::Answered(result) => {
                    mark_tool_audit_recorded();
                    return result.map(|value| ToolDispatchOutcome {
                        value,
                        audit_recorded: false,
                    });
                }
                orbit_tools::plugin::HostRouteOutcome::Unanswered(error)
                | orbit_tools::plugin::HostRouteOutcome::OutcomeUnknown(error) => error,
            };
            return record_error_in_hand(rt.host(), env, name, input, audit_context(), error);
        }
    }
    // The broker audits dispatched plugin calls, host-credentialed reads
    // and managed notice mutations. Claimed notices use the owner route
    // below. Broker refusals are never retried through local execution.
    #[cfg(unix)]
    let host_read = is_host_credentialed_read(name);
    #[cfg(unix)]
    let notice_write = is_notice_mutation(name)
        && rt.claim_owner().is_none()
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
    let resident_workspace_right = resident_workspace_write_right(name);
    #[cfg(unix)]
    let resident_route = is_brokered_resident_tool(name)
        || is_brokered_resident_completion(name, &input)
        || is_resident_drain_observation_call(name, &input);
    #[cfg(unix)]
    let resident_call = resident_route && {
        let run_id = managed_run_context_run_id_from_env(env);
        if resident_workspace_right == Some(orbit_types::workflow::ResidentRight::Jobs) {
            // A cycle known to lack jobs keeps the ordinary operator
            // refusal. Otherwise let its broker check the live grant.
            run_id
                .as_deref()
                .and_then(|run_id| resident::live_cycle_home_grant(rt.stored(), run_id))
                .map(|(_, grant)| {
                    !grant.observe_only
                        && grant
                            .rights
                            .contains(&orbit_types::workflow::ResidentRight::Jobs)
                })
                .unwrap_or_else(|| rt.stored().env_names_resident_cycle(env))
        } else {
            rt.stored().env_names_resident_cycle(env)
                || (resident_workspace_right.is_some()
                    && run_id.is_some_and(|run_id| {
                        resident::is_live_resident_cycle_run(rt.stored(), &run_id)
                    }))
        }
    };
    // An act council member's ballot is admitted only from its run's
    // broker, which authenticates the run; the nested client just routes.
    #[cfg(unix)]
    let council_ballot =
        name == BROKERED_RESIDENT_ANSWER_TOOL && rt.stored().env_names_act_council(env);
    // Every other agent-facing registered tool runs on the host as well, so
    // it is decided for the run the broker authenticated and never by this
    // process's environment. Another run's call on a resident cycle's route
    // is ordinary there. This process keeps a tool that must run in it, a
    // cycle's own call on its routes that is not routed above (as before), a
    // claimed worker's owner calls (routed below), a call the owner makes
    // for a remote worker, and a read the adapter opened in another
    // workspace: the broker serves only the run's own workspace, and such a
    // read stays under the policy this process applies to it. A read that
    // needs the host's credentials is forwarded all the same.
    #[cfg(unix)]
    let other_workspace = env.orbit_plugin_broker().is_some() && serves_another_workspace(rt, env);
    #[cfg(unix)]
    let ordinary_call = rt.host().tool_registry().is_active(name)
        && !runs_in_caller(rt.host().tool_registry(), name)
        && session_context.worker_invocation.is_none()
        && !(resident_route && rt.stored().env_names_resident_cycle(env))
        && !(rt.claim_owner().is_some() && is_coordination_tool(name))
        && !(other_workspace
            && rt.host().tool_registry().execution_kind(name) == Some(ToolExecutionKind::ReadOnly));
    #[cfg(unix)]
    if let Some(socket) = env.orbit_plugin_broker()
        && (host_read
            || notice_write
            || resident_call
            || council_ballot
            || rt.host().tool_registry().plugin_binding(name).is_some()
            || ordinary_call)
    {
        let forwarded = input.clone();
        let cwd = std::env::current_dir()?;
        // The CLI/MCP adapter already resolved an explicit workspace
        // selector to this runtime. Send its logical identity so the
        // broker can reject a selector for another run, even when the
        // original spelling was a checkout path.
        // Any forwarded call the adapter opened in another workspace names
        // it, whatever its kind, so the broker refuses it rather than
        // answering from, or applying it to, the run's own.
        let workspace = (input.get("workspace").and_then(Value::as_str).is_some()
            || (other_workspace && subject == ForwardedSubject::OpenedWorkspace))
            .then(|| rt.base().workspace_id())
            .transpose()?;
        let result = forward_call_with_status(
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
            Err(BrokerAudit(error)) => {
                mark_tool_audit_recorded();
                return Err(error);
            }
            Err(CallerAudit(error)) => {
                return record_error_in_hand(
                    rt.host(),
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
                    error,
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
    match bridge_claimed_owner_call_with_env(
        env,
        &rt.base().global_root(),
        ClaimedOwnerCall {
            binding: rt.claim_owner().map(|owner| owner.binding()),
            process_machine_id: rt.stored().automation_machine_identity(),
            name,
            input: &input,
            cwd: &std::env::current_dir()?,
            workspace_root: &rt.base().paths().repo_root,
            entry_point,
        },
    ) {
        Some(Forwarded(result)) => {
            mark_tool_audit_recorded();
            return Ok(ToolDispatchOutcome {
                value: result?,
                audit_recorded: false,
            });
        }
        Some(Refused(error)) => {
            claimed_owner_refusal = Some(error);
        }
        None => {}
    }
    let audit_session_context = session_context.clone();
    // A refusal the claimed-owner route returned is recorded, not reserved:
    // this process does not execute that call.
    #[cfg(unix)]
    let record_only = claimed_owner_refusal.is_some();
    #[cfg(not(unix))]
    let record_only = false;
    execute_tool_dispatch_reserving(
        rt.host(),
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
        record_only,
        |input| {
            #[cfg(unix)]
            if rt.host().tool_registry().plugin_binding(name).is_some() {
                refuse_unbrokered_call(&rt.base().global_root(), name)?;
            }
            ensure_tool_agent_facing_with_context(
                rt.host(),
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
                rt.stored().bind_worker_session(&mut session_context)?;
                if session_context.worker_invocation.is_none() {
                    return Err(OrbitError::notice_refused(
                        NoticeRefusalCode::PosterUnidentified,
                        "managed notice writes require a host-attested activity binding",
                    ));
                }
            }
            #[cfg(unix)]
            if host_read {
                refuse_unbrokered_host_read(&rt.base().global_root(), name)?;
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
            let proc_spawn_environment = Some(rt.base().agent_environment(&[]));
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
                populate_filesystem_policy_context(rt.base(), &mut tool_context)?;
            }
            let capability_enforcement = match entry_point {
                ToolEntryPoint::Cli => CapabilityEnforcement::Enforce,
                ToolEntryPoint::Mcp => CapabilityEnforcement::McpSessionOnly,
            };
            if rt.host().tool_registry().plugin_binding(name).is_some() {
                use crate::app::plugin::{Command, Outcome, ToolCall, exec};

                let core = crate::Core::within_tool_entry(rt.clone());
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
                run_tool_with_context_and_capability(
                    rt,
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
    rt: &Host,
    name: &str,
    input: Value,
    entry_point: ToolEntryPoint,
    session_context: ToolSessionContext,
    dispatch: F,
) -> Result<ToolDispatchOutcome, OrbitError>
where
    F: FnOnce(Value) -> Result<Value, OrbitError>,
{
    let env = rt.base().environment().tool_dispatch_environment();
    execute_tool_dispatch_with(
        rt,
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
    rt: &Host,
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
    let env = rt.base().environment().tool_dispatch_environment();
    execute_tool_dispatch_with(
        rt,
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
    rt: &Host,
    env: &Env,
    name: &str,
    input: Value,
    audit: ToolDispatchAuditContext,
    dispatch: F,
) -> Result<ToolDispatchOutcome, OrbitError>
where
    F: FnOnce(Value) -> Result<Value, OrbitError>,
{
    execute_tool_dispatch_reserving(rt, env, name, input, audit, false, dispatch)
}

/// Record a call's error already in hand, such as a refusal or an answer
/// another process could not give. Nothing runs here, so nothing is
/// reserved; if the row cannot be written the error is still returned
/// unchanged.
fn record_error_in_hand(
    rt: &Host,
    env: &Env,
    name: &str,
    input: Value,
    audit: ToolDispatchAuditContext,
    error: OrbitError,
) -> Result<ToolDispatchOutcome, OrbitError> {
    execute_tool_dispatch_reserving(rt, env, name, input, audit, true, |_| Err(error))
}

fn execute_tool_dispatch_reserving<F>(
    rt: &Host,
    env: &Env,
    name: &str,
    input: Value,
    audit: ToolDispatchAuditContext,
    record_only: bool,
    dispatch: F,
) -> Result<ToolDispatchOutcome, OrbitError>
where
    F: FnOnce(Value) -> Result<Value, OrbitError>,
{
    let execution_kind = rt
        .tool_registry()
        .audited_kind(name)
        .unwrap_or(ToolExecutionKind::Mutating);
    // A plugin-backed entry stamps its identity on the audit row (design
    // `docs/design/plugins/2_design.md` §4.4). The registry is the only
    // source: tool input never names a plugin.
    let plugin = rt
        .tool_registry()
        .plugin_binding(name)
        .map(|binding| binding.provenance.clone());
    let input_refused = rt.tool_registry().refuses_input(name, &input);
    let mut audit = audit;
    if audit.orchestrator_model.is_none() {
        audit.orchestrator_model = audit
            .session_context
            .as_ref()
            .and_then(|session| session.orchestrator.as_deref())
            .and_then(|name| orbit_types::identity::find_crew(name, rt.base().settings().crews()))
            .map(|crew| crew.assignment.model)
            .filter(|model| !model.trim().is_empty());
    }
    execute_tool_dispatch_with_audit_store(
        env,
        rt.stored().store_host().cloned(),
        AuditedToolCall {
            name,
            input,
            execution_kind,
            plugin,
            record_only,
            input_refused,
        },
        audit,
        rt.stored(),
        |input| {
            let result = (|| {
                enforce_plugin_callback_allowlist(
                    env,
                    &rt.base().global_root(),
                    rt.stored().stores().host_store(),
                    name,
                )?;
                dispatch(input)
            })();
            if result.is_err() {
                // The registered-tool path stamps the host's run when it
                // handled the call. A refusal before that still records
                // whether the managed run this call's env names is a live
                // cycle.
                let live = managed_run_context_run_id_from_env(env)
                    .is_some_and(|run_id| is_live_resident_cycle_run(rt.stored(), &run_id));
                stamp_registered_tool_denial_liveness_if_absent(live);
            }
            result
        },
    )
}

/// Whether `rt` serves a workspace other than the one the managed run's
/// envelope names. A run with no recorded workspace has no other one.
#[cfg(unix)]
fn serves_another_workspace(rt: &Run, env: &Env) -> bool {
    let Some(run_workspace) = env
        .orbit_workspace()
        .and_then(std::ffi::OsStr::to_str)
        .map(str::trim)
        .filter(|workspace| !workspace.is_empty())
    else {
        return false;
    };
    !rt.base().serves_workspace(run_workspace)
}

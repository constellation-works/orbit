//! One audited tool call: its inputs, its outcome, and the dispatch that
//! reserves, runs and records it.

use orbit_common::{Env, OrbitError};
use orbit_store::AuditStepScope;
use orbit_store::contract::{
    AuditCallKey, AuditEventInsertParams, AuditInvocationFields, AuditReservationParams,
};
use orbit_tools::ToolExecutionKind;
use orbit_tools::plugin::{
    take_delivered_plugin_secret_names, take_plugin_input_refusal, take_plugin_secret_updates,
};
use orbit_types::plugin::PluginProvenance;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::ToolSessionContext;
use serde_json::Value;
use std::ffi::OsStr;
use std::time::Instant;

use super::recorder::{AuditRecorder, Recording, persist_audit};
use super::refusal::{
    denied_registered_tool_arguments, refused_arguments_json, routine_control_arguments,
    tool_refusal_message,
};
use super::reservation::{
    claimed_owner_call_key, own_start_identity, reservation_target, reserve_before_dispatch,
};
use super::stamp::{
    clear_registered_tool_denial_liveness, take_plugin_call_binding,
    take_registered_tool_denial_liveness,
};
use crate::adapter::command::dispatch::audit::{
    AuditContext, audit_role_label_for_entry_point_with_env, mcp_audit_session_model,
    resolve_audit_context,
};
use crate::adapter::command::dispatch::callback::{
    current_decision_apply_attribution, take_callback_plugin_provenance,
};
use crate::adapter::command::dispatch::execute::entry::{
    ToolEntryPoint, begin_tool_invocation, mark_tool_audit_owed, mark_tool_audit_recorded,
};
use crate::adapter::command::dispatch::execute::finalize::finalize_successful_dispatch;
use crate::redact_sensitive_env_text;
use crate::runtime::StoreHost;
use crate::runtime::stored::{ReportConnect, ReportDelivery};

/// Outcome of `execute_tool_command_dispatch`: the tool's JSON
/// return value plus a flag indicating whether the runtime persisted an audit
/// row for this invocation.
#[derive(Debug)]
pub struct ToolDispatchOutcome {
    pub value: Value,
    pub audit_recorded: bool,
}

pub(in crate::adapter::command::dispatch::execute) struct ToolDispatchAuditContext {
    pub(in crate::adapter::command::dispatch::execute) agent_override: Option<String>,
    pub(in crate::adapter::command::dispatch::execute) model_override: Option<String>,
    pub(in crate::adapter::command::dispatch::execute) entry_point: ToolEntryPoint,
    pub(in crate::adapter::command::dispatch::execute) session_context: Option<ToolSessionContext>,
    pub(in crate::adapter::command::dispatch::execute) brokered: Option<BrokeredAudit>,
    /// Resolved model of the session `--orchestrator` crew. The workspace
    /// runtime fills this from the crew registry. It is never tool input.
    pub(in crate::adapter::command::dispatch::execute) orchestrator_model: Option<String>,
}

/// What a call a run's plugin broker executes is recorded under (design
/// `docs/design/plugins/specs/agent-call-broker.md` §4.4). Every field comes from
/// the run's dispatch record or the authenticated connection, never from this
/// process's environment or the tool input, which describe the host rather
/// than the agent the call is made for.
pub(in crate::adapter::command::dispatch) struct BrokeredAudit {
    /// The authenticated peer's PID in the host's namespace, or `None` for
    /// the host's own act made while serving the run, which is neither
    /// brokered nor any peer's.
    pub(in crate::adapter::command::dispatch) peer_pid: Option<u32>,
    /// The workspace a write that may reach another workspace than the
    /// run's was resolved to before it runs, for its reservation.
    pub(in crate::adapter::command::dispatch) destination_workspace_id: Option<String>,
    pub(in crate::adapter::command::dispatch) role: String,
    pub(in crate::adapter::command::dispatch) context: AuditContext,
    /// The `cwd` the agent made the call from.
    pub(in crate::adapter::command::dispatch) working_directory: String,
    /// The job's resolved crew model, when the run recorded one.
    pub(in crate::adapter::command::dispatch) session_model: Option<String>,
    /// The key the caller gave this call, bound to the run's scope, the
    /// tool and the request. A mutating call claims it with its reservation.
    pub(in crate::adapter::command::dispatch) call_key: Option<AuditCallKey>,
}

/// This dispatch's audit execution id, pushed before the tool runs and popped
/// when the dispatch ends so a nested callback sees it as the entry id.
struct DispatchAuditFrame {
    id: String,
}

impl DispatchAuditFrame {
    fn enter() -> Self {
        Self {
            id: orbit_common::observability::audit_id::push_dispatch_execution_id(),
        }
    }

    fn id(&self) -> &str {
        &self.id
    }
}

impl Drop for DispatchAuditFrame {
    fn drop(&mut self) {
        orbit_common::observability::audit_id::pop_dispatch_execution_id();
    }
}

/// The tool call an audited dispatch runs: its name and input, how the
/// registry classifies it, and the plugin behind it, if any.
pub(in crate::adapter::command::dispatch::execute) struct AuditedToolCall<'a> {
    pub(in crate::adapter::command::dispatch::execute) name: &'a str,
    pub(in crate::adapter::command::dispatch::execute) input: Value,
    pub(in crate::adapter::command::dispatch::execute) execution_kind: ToolExecutionKind,
    pub(in crate::adapter::command::dispatch::execute) plugin: Option<PluginProvenance>,
    /// The call only records an error already in hand: nothing runs here,
    /// so nothing is reserved, whatever the tool's kind.
    pub(in crate::adapter::command::dispatch::execute) record_only: bool,
    /// The plugin's input schema refuses this input, so the call cannot
    /// start. Its reservation then records nothing taken from the input.
    pub(in crate::adapter::command::dispatch::execute) input_refused: bool,
}

pub(in crate::adapter::command::dispatch::execute) fn execute_tool_dispatch_with_audit_store<F, R>(
    env: &Env,
    store_host: Option<StoreHost>,
    call: AuditedToolCall<'_>,
    audit: ToolDispatchAuditContext,
    recorder: R,
    dispatch: F,
) -> Result<ToolDispatchOutcome, OrbitError>
where
    F: FnOnce(Value) -> Result<Value, OrbitError>,
    R: AuditRecorder,
{
    let mut recorder = Recording::for_process(store_host, recorder);
    // Every writer of this call's row reports it under this one key.
    let delivery = begin_tool_invocation();
    let AuditedToolCall {
        name,
        input,
        execution_kind,
        plugin,
        record_only,
        input_refused,
    } = call;
    let ToolDispatchAuditContext {
        agent_override,
        model_override,
        entry_point,
        session_context,
        brokered,
        orchestrator_model,
    } = audit;
    let brokered_session_model = brokered
        .as_ref()
        .and_then(|brokered| brokered.session_model.clone());
    let start = Instant::now();
    let destination_workspace_id = brokered
        .as_ref()
        .and_then(|brokered| brokered.destination_workspace_id.clone());
    let is_brokered = brokered.is_some();
    // Who the row names when the call is not brokered: read from the input,
    // or from `Value::Null` to leave out everything the caller sent.
    let call_identity = |input: &Value| {
        (
            audit_role_label_for_entry_point_with_env(
                env,
                input,
                agent_override.as_deref(),
                model_override.as_deref(),
                entry_point,
            ),
            resolve_audit_context(env, input, entry_point, session_context.as_ref()),
        )
    };
    let (role_label, working_directory, audit_context, brokered_peer_pid, call_key) = match brokered
    {
        Some(brokered) => (
            brokered.role,
            brokered.working_directory,
            brokered.context,
            brokered.peer_pid,
            brokered.call_key,
        ),
        None => {
            let (role_label, audit_context) = call_identity(&input);
            (
                role_label,
                std::env::current_dir()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| ".".to_string()),
                audit_context,
                None,
                claimed_owner_call_key(name, &input, session_context.as_ref()),
            )
        }
    };

    // Keep the callback inside the audit boundary so setup, policy, and
    // implementation failures all produce a failure-status row.
    //
    // A plugin call records the names of the secrets its request carried on
    // this thread; anything left from an earlier call is dropped first so
    // this row names only what this call delivered. So does what the call's
    // backend did with `secret_updates`: names and applied/refused only.
    let _ = take_delivered_plugin_secret_names();
    let _ = take_plugin_secret_updates();
    let _ = take_plugin_call_binding();
    let _ = take_plugin_input_refusal();
    // Minted before the tool runs so a callback it binds can record this
    // row's id as `entry_execution_id`. The frame pops when this dispatch
    // ends, including when the tool fails.
    let execution_frame = DispatchAuditFrame::enter();
    // `dispatch` consumes the input, and only a refusal records it, so the
    // copy is kept for the refusal row alone.
    let refused_input = input.clone();
    // A stamp from a panicked earlier call must not land on this row.
    clear_registered_tool_denial_liveness();
    let host = env
        .hostname()
        .and_then(OsStr::to_str)
        .map(ToOwned::to_owned);
    // A mutating call reserves its audit record, under this row's execution
    // id, before it runs. The reservation commits on its own, so no
    // connection or transaction is held while the tool runs, and a nested
    // audited call reserves under its own id. Only the process that executes
    // a call reserves for it: an error in hand is recorded, never reserved.
    // A process that reports to its run's host reserves nothing either: the
    // host does not run its call, and a report is stored once the call ends.
    let reserved = execution_kind == ToolExecutionKind::Mutating
        && !record_only
        && !recorder.reports_to_host();
    if reserved {
        // The reservation is audit bookkeeping, never a step of a call this
        // one is nested in.
        let _bookkeeping = AuditStepScope::paused();
        // A reservation outlives a completion that fails, so input the schema
        // refuses stays out of it as it stays out of the final row.
        let (reserved_role, reserved_context) = if input_refused && !is_brokered {
            call_identity(&Value::Null)
        } else {
            (role_label.clone(), audit_context.clone())
        };
        let target = reservation_target(if input_refused { &Value::Null } else { &input });
        reserve_before_dispatch(
            &mut recorder,
            name,
            &AuditReservationParams {
                execution_id: execution_frame.id().to_owned(),
                tool_name: name.to_string(),
                entry_point: entry_point.audit_subcommand().to_string(),
                role: reserved_role,
                workspace_id: session_context
                    .as_ref()
                    .and_then(|context| context.workspace_id.clone()),
                task_id: reserved_context.task_id,
                job_run_id: reserved_context.job_run_id,
                activity_id: reserved_context.activity_id,
                pid: std::process::id(),
                pid_start_time: own_start_identity(),
                peer_pid: brokered_peer_pid,
                host: host.clone(),
                target: Some(target),
                destination_workspace_id: destination_workspace_id.clone(),
            },
            call_key.as_ref(),
        )?;
    }
    // While a reserved call runs, every host-store commit it makes on this
    // thread records a step under its execution id in that commit's own
    // transaction: the evidence of what it committed if its outcome is
    // never recorded.
    let result = {
        let _steps = reserved.then(|| AuditStepScope::record_for(execution_frame.id()));
        dispatch(input)
    };
    let resident_cycle_liveness = take_registered_tool_denial_liveness();
    let plugin_secrets = take_delivered_plugin_secret_names();
    let plugin_secret_updates = take_plugin_secret_updates();
    let plugin_binding = take_plugin_call_binding();
    let plugin_input_refused =
        take_plugin_input_refusal() && matches!(result, Err(OrbitError::InvalidInput(_)));
    let (role_label, audit_context) = if plugin_input_refused && !is_brokered {
        call_identity(&Value::Null)
    } else {
        (role_label, audit_context)
    };
    let callback = take_callback_plugin_provenance();
    let decision = match &callback {
        Some(callback) => callback.decision.clone(),
        None => current_decision_apply_attribution(),
    };
    let plugin = callback.map(|callback| callback.plugin).or(plugin);
    let duration_ms = (start.elapsed().as_millis() as i64).max(1);

    let (status, exit_code, error_message) = match &result {
        Ok(_) => (AuditEventStatus::Success, 0, None),
        // A refusal is not a failure: policy and capability refusals remain
        // queryable as `denied`.
        Err(err) => match tool_refusal_message(err, entry_point) {
            Some(message) => (
                AuditEventStatus::Denied,
                1,
                Some(redact_sensitive_env_text(&message)),
            ),
            None => (
                AuditEventStatus::Failure,
                1,
                Some(redact_sensitive_env_text(&err.to_string())),
            ),
        },
    };

    let arguments_json = match &result {
        _ if plugin_input_refused => None,
        Err(
            OrbitError::InvalidInput(_)
            | OrbitError::InvalidInputDiagnostic { .. }
            | OrbitError::ResidentCheckpointRefused(_)
            | OrbitError::UnknownWorkspaceSelector(_)
            | OrbitError::RequeueReasonRequired,
        ) => Some(refused_arguments_json(refused_input)),
        // A denial records the family action and mode the caller sent, and
        // whether the resident cycle was live. Every other argument stays
        // out: a secret or free-text field must not reach the row.
        _ if status == AuditEventStatus::Denied => Some(denied_registered_tool_arguments(
            name,
            &refused_input,
            resident_cycle_liveness.unwrap_or(false),
            matches!(
                result,
                Err(OrbitError::CapabilityDenied(_) | OrbitError::PolicyDenied(_))
            ),
        )),
        // A routine control says which routine it was asked to change.
        _ if name == "orbit.routine.control" => routine_control_arguments(&refused_input),
        _ => None,
    };

    let params = AuditEventInsertParams {
        subcommand: Some(entry_point.audit_subcommand().to_string()),
        tool_name: Some(name.to_string()),
        target_type: Some("tool".to_string()),
        target_id: Some(name.to_string()),
        role: role_label,
        status,
        exit_code,
        duration_ms,
        working_directory,
        arguments_json,
        error_message,
        host,
        session_id: audit_context.session_id,
        workspace_id: session_context
            .as_ref()
            .and_then(|context| context.workspace_id.clone()),
        caller_machine_id: session_context
            .as_ref()
            .and_then(|context| context.caller_machine_id.clone()),
        caller_machine_name: session_context
            .as_ref()
            .and_then(|context| context.caller_machine_name.clone()),
        process_machine_id: session_context
            .as_ref()
            .and_then(|context| context.process_machine_id.clone()),
        process_machine_name: session_context
            .as_ref()
            .and_then(|context| context.process_machine_name.clone()),
        transport: session_context
            .as_ref()
            .and_then(|context| context.transport),
        effective_capabilities: session_context
            .as_ref()
            .map(|context| context.effective_capabilities.clone())
            .unwrap_or_default(),
        origin_session_id: session_context
            .as_ref()
            .and_then(|context| context.origin_session_id.clone()),
        mcp_call_id: session_context
            .as_ref()
            .and_then(|context| context.mcp_call_id.clone()),
        task_id: audit_context.task_id,
        job_run_id: audit_context.job_run_id,
        activity_id: audit_context.activity_id,
        step_index: audit_context.step_index,
        // `lease_id` stays unset: V1 MCP sessions do not carry execution leases.
        ..AuditEventInsertParams::unattributed(execution_frame.id().to_owned(), "tool")
    };

    // ORB-10890: the session's self-reported actor rides to the audit row and
    // stops there. `role_label` above was computed without it, and no field of
    // `ToolContext` reads it, so an MCP client naming itself cannot move its
    // own trust label off `unverified`. `session_model` is the same kind of
    // attribution: it is recorded beside the role, and it never becomes one.
    let session_model = mcp_audit_session_model(
        env,
        entry_point,
        brokered_session_model.as_deref(),
        orchestrator_model.as_deref(),
        session_context
            .as_ref()
            .and_then(|context| context.mcp_client_name.as_deref()),
    );
    // Rebuilt for the lock retry. The fields only borrow this call's
    // session, so a second insert does not observe a different invocation.
    let invocation = || AuditInvocationFields {
        trace_id: session_context
            .as_ref()
            .and_then(|context| context.trace_id.as_deref()),
        caller_ip: session_context
            .as_ref()
            .and_then(|context| context.caller_ip.as_deref()),
        self_reported_actor: session_context
            .as_ref()
            .and_then(|context| context.self_reported_actor.as_deref()),
        plugin: plugin.as_ref(),
        plugin_secrets: &plugin_secrets,
        plugin_secret_updates: Some(&plugin_secret_updates),
        brokered_peer_pid,
        session_model: session_model.as_deref(),
        decision: decision.as_ref(),
        plugin_binding: plugin_binding.as_ref(),
    };
    // A call that found the broker unavailable reports its row with a brief
    // connect, so a stuck broker does not hold the caller for a second wait.
    let mut delivery = ReportDelivery {
        connect: result
            .as_ref()
            .err()
            .map_or(ReportConnect::Full, ReportConnect::after),
        ..delivery
    };
    let mut audit_write = persist_audit(&mut recorder, reserved, &params, invocation(), delivery);
    // The tool's store and the global audit database are different files, so
    // the audit row cannot join the mutation's transaction. A lock that
    // outlasts one busy timeout is retried once, and only after the tool
    // itself succeeded: a failed call has nothing committed to protect, and
    // its own error must not wait on a second timeout.
    if result.is_ok() && audit_write.as_ref().is_err_and(OrbitError::is_lock_busy) {
        tracing::warn!(
            tool = name,
            "committed tool call lost the audit-store lock; retrying with the busy timeout"
        );
        if let Err(error) = &audit_write {
            delivery.connect = delivery.connect.shorter(ReportConnect::after_report(error));
        }
        audit_write = persist_audit(&mut recorder, reserved, &params, invocation(), delivery);
    }

    if reserved && audit_write.is_err() {
        tracing::warn!(
            tool = name,
            execution_id = %params.execution_id,
            "audit record stays reserved; once its process ends it is reported unresolved"
        );
    }

    // Claim the row for the runtime the moment it persists, so the CLI
    // `AuditGuard` suppresses its own duplicate emission. This is
    // independent of the tool's own success/failure: the audit row is
    // written for both (a failed call still gets a failure-status row). A
    // row that failed stays owed, and a report that found the broker
    // unavailable tells the next writer to wait only briefly.
    match &audit_write {
        Ok(()) => mark_tool_audit_recorded(),
        Err(error) => mark_tool_audit_owed(delivery, error),
    }

    // Propagate the tool's own error first. A call that already failed
    // carries no committed mutation to strand, so its error is the
    // authoritative result and the audit-write outcome is irrelevant.
    let value = result?;

    // The tool call succeeded, so any mutation it performed is now
    // committed in its own store. The audit row is a later write to the
    // global audit database. Failing this call does not roll the mutation
    // back, and a caller that retries on the error creates a second object
    // (ORB-16383). Finding M1 (SECURITY-REVIEW-2026-07-15) still holds for
    // the silent case: a missing audit row is reported on the success value.
    finalize_successful_dispatch(name, execution_kind, value, audit_write)
}

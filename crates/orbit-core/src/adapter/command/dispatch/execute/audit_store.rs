//! The audit-store dispatch core: builds the audit row for one tool call,
//! persists it, and hands the outcome to success finalization.

use orbit_common::security::redaction::redact_all_json_with_keys;
use orbit_common::{Env, NotFoundKind, OrbitError};
use orbit_store::contract::{AuditEventInsertParams, AuditInvocationFields};
use orbit_tools::ToolExecutionKind;
use orbit_tools::plugin::{take_delivered_plugin_secret_names, take_plugin_secret_updates};
use orbit_types::plugin::PluginProvenance;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::ToolSessionContext;
use serde_json::Value;
use std::cell::Cell;
use std::ffi::OsStr;
use std::time::Instant;

use super::super::audit::{
    AuditContext, audit_role_label_for_entry_point_with_env, mcp_audit_session_model,
    resolve_audit_context,
};
use super::entry::{ToolEntryPoint, mark_tool_audit_recorded};
use super::finalize::finalize_successful_dispatch;
use crate::adapter::command::dispatch::callback::{
    current_decision_apply_attribution, take_callback_plugin_provenance,
};
use crate::app::exec::typed_refusal_message;
use crate::redact_sensitive_env_text;

/// Largest serialized redacted argument payload an invalid-input refusal row
/// stores. Past it the row keeps only the top-level key names that fit (see
/// [`refused_key_names_json`]).
const REFUSED_ARGUMENTS_MAX_BYTES: usize = 4096;

thread_local! {
    static DENIAL_LIVENESS: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Outcome of [`crate::OrbitRuntime::execute_tool_command_dispatch`]: the tool's JSON
/// return value plus a flag indicating whether the runtime persisted an audit
/// row for this invocation.
#[derive(Debug)]
pub struct ToolDispatchOutcome {
    pub value: Value,
    pub audit_recorded: bool,
}

pub(super) struct ToolDispatchAuditContext {
    pub(super) agent_override: Option<String>,
    pub(super) model_override: Option<String>,
    pub(super) entry_point: ToolEntryPoint,
    pub(super) session_context: Option<ToolSessionContext>,
    pub(super) brokered: Option<BrokeredAudit>,
    /// Resolved model of the session `--orchestrator` crew. The workspace
    /// runtime fills this from the crew registry. It is never tool input.
    pub(super) orchestrator_model: Option<String>,
}

/// What a call a run's plugin broker executes is recorded under (design
/// `docs/design/plugins/specs/agent-call-broker.md` §4.4). Every field comes from
/// the run's dispatch record or the authenticated connection, never from this
/// process's environment or the tool input, which describe the host rather
/// than the agent the call is made for.
pub(in crate::adapter::command::dispatch) struct BrokeredAudit {
    /// The authenticated peer's PID in the host's namespace.
    pub(in crate::adapter::command::dispatch) peer_pid: u32,
    pub(in crate::adapter::command::dispatch) role: String,
    pub(in crate::adapter::command::dispatch) context: AuditContext,
    /// The `cwd` the agent made the call from.
    pub(in crate::adapter::command::dispatch) working_directory: String,
    /// The job's resolved crew model, when the run recorded one.
    pub(in crate::adapter::command::dispatch) session_model: Option<String>,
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

/// The application rate-limit window one audited dispatch charges within.
/// Dropping it ends the window on every exit from the dispatch, including an
/// unwind, so a panicking call cannot leave this thread's calls charged for
/// the next dispatch.
struct ApplicationDispatchWindow;

impl Drop for ApplicationDispatchWindow {
    fn drop(&mut self) {
        crate::runtime::host::application_consent::finish_application_dispatch();
    }
}

/// The tool call an audited dispatch runs: its name and input, how the
/// registry classifies it, and the plugin behind it, if any.
pub(super) struct AuditedToolCall<'a> {
    pub(super) name: &'a str,
    pub(super) input: Value,
    pub(super) execution_kind: ToolExecutionKind,
    pub(super) plugin: Option<PluginProvenance>,
}

/// Record whether the resident-cycle liveness check passed for the denial
/// the enclosing audited dispatch is about to write. A later stamp replaces
/// an earlier one: the registered-tool path knows the host's run id, which
/// is the check admission actually runs.
pub(crate) fn stamp_registered_tool_denial_liveness(live: bool) {
    DENIAL_LIVENESS.with(|slot| slot.set(Some(live)));
}

/// Same as [`stamp_registered_tool_denial_liveness`], but only when the
/// registered-tool path did not already record its answer.
pub(crate) fn stamp_registered_tool_denial_liveness_if_absent(live: bool) {
    DENIAL_LIVENESS.with(|slot| {
        if slot.get().is_none() {
            slot.set(Some(live));
        }
    });
}

fn clear_registered_tool_denial_liveness() {
    DENIAL_LIVENESS.with(|slot| slot.set(None));
}

fn take_registered_tool_denial_liveness() -> Option<bool> {
    DENIAL_LIVENESS.with(Cell::take)
}

pub(super) fn execute_tool_dispatch_with_audit_store<F, S>(
    env: &Env,
    call: AuditedToolCall<'_>,
    audit: ToolDispatchAuditContext,
    mut persist_audit: S,
    dispatch: F,
) -> Result<ToolDispatchOutcome, OrbitError>
where
    F: FnOnce(Value) -> Result<Value, OrbitError>,
    S: FnMut(&AuditEventInsertParams, AuditInvocationFields<'_>) -> Result<(), OrbitError>,
{
    let AuditedToolCall {
        name,
        input,
        execution_kind,
        plugin,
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
    let (role_label, working_directory, audit_context, brokered_peer_pid) = match brokered {
        Some(brokered) => (
            brokered.role,
            brokered.working_directory,
            brokered.context,
            Some(brokered.peer_pid),
        ),
        None => (
            audit_role_label_for_entry_point_with_env(
                env,
                &input,
                agent_override.as_deref(),
                model_override.as_deref(),
                entry_point,
            ),
            std::env::current_dir()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|_| ".".to_string()),
            resolve_audit_context(env, &input, entry_point, session_context.as_ref()),
            None,
        ),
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
    let _ = crate::runtime::host::application_consent::take_application_audit();
    // Minted before the tool runs so a callback it binds can record this
    // row's id as `entry_execution_id`. The frame pops when this dispatch
    // ends, including when the tool fails.
    let execution_frame = DispatchAuditFrame::enter();
    // `dispatch` consumes the input, and only a refusal records it, so the
    // copy is kept for the refusal row alone.
    let refused_input = input.clone();
    // A stamp from a panicked earlier call must not land on this row.
    clear_registered_tool_denial_liveness();
    let result = {
        let _application_window = ApplicationDispatchWindow;
        dispatch(input)
    };
    let resident_cycle_liveness = take_registered_tool_denial_liveness();
    let application = crate::runtime::host::application_consent::take_application_audit();
    let plugin_secrets = take_delivered_plugin_secret_names();
    let plugin_secret_updates = take_plugin_secret_updates();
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
        Err(
            OrbitError::InvalidInput(_)
            | OrbitError::InvalidInputDiagnostic { .. }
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
        _ => None,
    };

    let params = AuditEventInsertParams {
        execution_id: execution_frame.id().to_owned(),
        command: "tool".to_string(),
        subcommand: Some(entry_point.audit_subcommand().to_string()),
        tool_name: Some(name.to_string()),
        target_type: Some("tool".to_string()),
        target_id: Some(name.to_string()),
        role: application.as_ref().map_or(role_label, |invocation| {
            format!("application:{}", invocation.consent.application_id)
        }),
        status,
        exit_code,
        duration_ms,
        working_directory,
        arguments_json,
        stdout_truncated: None,
        stderr_truncated: None,
        error_message,
        host: env
            .hostname()
            .and_then(OsStr::to_str)
            .map(ToOwned::to_owned),
        pid: std::process::id(),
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
        // V1 MCP sessions do not carry execution leases.
        lease_id: None,
        task_id: audit_context.task_id,
        job_run_id: audit_context.job_run_id,
        activity_id: audit_context.activity_id,
        step_index: audit_context.step_index,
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
        application: application.as_ref(),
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
    };
    let mut audit_write = persist_audit(&params, invocation());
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
        audit_write = persist_audit(&params, invocation());
    }

    // Claim the row for the runtime the moment it persists, so the CLI
    // `AuditGuard` suppresses its own duplicate emission. This is
    // independent of the tool's own success/failure: the audit row is
    // written for both (a failed call still gets a failure-status row).
    if audit_write.is_ok() {
        mark_tool_audit_recorded();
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

/// The unredacted message of a tool call's refusal recorded as `denied`, or
/// `None` for an ordinary failure. The shared typed refusals apply to every
/// surface; a plugin switched off in this workspace is an operator decision
/// refused before the tool ran, and an unknown tool over MCP is a refused
/// request. A tool-side `AuthorizationDenied` stays a failure.
fn tool_refusal_message(error: &OrbitError, entry_point: ToolEntryPoint) -> Option<String> {
    typed_refusal_message(error).or_else(|| match error {
        OrbitError::PluginDisabledInWorkspace { .. } => Some(error.to_string()),
        OrbitError::NotFound {
            kind: NotFoundKind::Tool,
            ..
        } if entry_point == ToolEntryPoint::Mcp => Some(error.to_string()),
        _ => None,
    })
}

/// The `arguments_json` of a denied registered-tool call: the family action
/// the operation is, the mode (kept only when it is the drain `status`
/// selector; every other mode is recorded as `null`), and whether the
/// resident-cycle liveness check passed. No other field of `input` is copied.
fn denied_registered_tool_arguments(
    name: &str,
    input: &Value,
    resident_cycle_liveness: bool,
    authorization_refusal: bool,
) -> String {
    let (action, mode) = requested_family_action_and_mode(name, input);
    serde_json::json!({
        "action": action,
        "mode": mode,
        "resident_cycle_liveness": resident_cycle_liveness,
        "denial_correlation_version": 1,
        "authorization_refusal": authorization_refusal,
    })
    .to_string()
}

/// Family action from the registry, and the caller's mode when this
/// operation carries one. A family operation's own `action` travels as
/// `mode` on the call and is put back into `action` before the audit sees
/// the input. Only the drain status selector is retained; arbitrary mode
/// values may contain secrets even when they look like identifiers.
fn requested_family_action_and_mode(
    name: &str,
    input: &Value,
) -> (Option<&'static str>, Option<String>) {
    let Some((_, action)) = orbit_types::tool::tool_family_of_operation(name) else {
        return (None, None);
    };
    let mode_value = if action.takes_mode {
        input.get(orbit_types::tool::TOOL_ACTION_FIELD)
    } else {
        input.get(orbit_types::tool::TOOL_MODE_FIELD)
    };
    let mode = match (name, mode_value.and_then(Value::as_str)) {
        ("orbit.workflow.auto", Some("status")) => Some("status".to_string()),
        _ => None,
    };
    (Some(action.action), mode)
}

/// The `arguments_json` of an invalid-input refusal: the refused call's
/// arguments after secret redaction (property names included, since the
/// caller chooses them), or just their top-level key names, as a
/// JSON array, when the redacted JSON exceeds [`REFUSED_ARGUMENTS_MAX_BYTES`].
fn refused_arguments_json(arguments: Value) -> String {
    let redacted = redact_all_json_with_keys(arguments);
    let serialized = redacted.to_string();
    if serialized.len() <= REFUSED_ARGUMENTS_MAX_BYTES {
        return serialized;
    }
    let keys: Vec<String> = redacted
        .as_object()
        .map(|object| object.keys().cloned().collect())
        .unwrap_or_default();
    refused_key_names_json(&keys)
}

/// The key names as a JSON array no longer than [`REFUSED_ARGUMENTS_MAX_BYTES`].
/// Names are kept in order while they fit; each one that does not fit is left
/// out and counted by a trailing `+N more` entry, so a single oversized name
/// cannot push the summary past the limit.
fn refused_key_names_json(keys: &[String]) -> String {
    let whole = Value::Array(keys.iter().cloned().map(Value::String).collect()).to_string();
    if whole.len() <= REFUSED_ARGUMENTS_MAX_BYTES {
        return whole;
    }
    // The marker is sized for the full key count, which has at least as many
    // digits as the omitted count, so the marker always fits the reservation.
    // Its separator comma is included.
    let marker_room = json_string_len(&format!("+{} more", keys.len())) + 1;
    // The array's brackets are two bytes.
    let names_budget = REFUSED_ARGUMENTS_MAX_BYTES - 2 - marker_room;
    let mut kept: Vec<Value> = Vec::new();
    let mut used = 0;
    for key in keys {
        let separator = usize::from(!kept.is_empty());
        let element = json_string_len(key) + separator;
        if used + element <= names_budget {
            used += element;
            kept.push(Value::String(key.clone()));
        }
    }
    let omitted = keys.len() - kept.len();
    kept.push(Value::String(format!("+{omitted} more")));
    Value::Array(kept).to_string()
}

/// Serialized length of `text` as a JSON string, quotes and escapes included.
fn json_string_len(text: &str) -> usize {
    Value::String(text.to_owned()).to_string().len()
}

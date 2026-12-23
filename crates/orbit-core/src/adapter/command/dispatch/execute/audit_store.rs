//! The audit-store dispatch core: builds the audit row for one tool call,
//! persists it, and hands the outcome to success finalization.

use orbit_common::security::redaction::{redact_all, redact_all_json_with_keys};
use orbit_common::{Env, NotFoundKind, OrbitError};
use orbit_store::contract::{
    AUDIT_CALL_KEY_ORIGIN_CLAIM, AUDIT_RESERVATION_NO_TARGET, AuditCallKey, AuditCallScope,
    AuditEventInsertParams, AuditInvocationFields, AuditReservationParams,
};
use orbit_store::{AuditStepScope, Store};
use orbit_tools::ToolExecutionKind;
use orbit_tools::plugin::{take_delivered_plugin_secret_names, take_plugin_secret_updates};
use orbit_types::plugin::PluginProvenance;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::ToolSessionContext;
use orbit_types::workflow::PluginCallBinding;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Instant;

use super::entry::{
    ToolEntryPoint, begin_tool_invocation, mark_tool_audit_owed, mark_tool_audit_recorded,
};
use super::finalize::finalize_successful_dispatch;
use crate::adapter::command::dispatch::audit::{
    AuditContext, audit_role_label_for_entry_point_with_env, mcp_audit_session_model,
    resolve_audit_context,
};
use crate::adapter::command::dispatch::callback::{
    current_decision_apply_attribution, take_callback_plugin_provenance,
};
use crate::app::exec::typed_refusal_message;
use crate::redact_sensitive_env_text;
#[cfg(unix)]
use crate::runtime::plugin::report_audit_row;
use crate::runtime::stored::{ReportConnect, ReportDelivery};
use crate::runtime::{StoreHost, Stored};

/// Largest serialized redacted argument payload an invalid-input refusal row
/// stores. Past it the row keeps only the top-level key names that fit (see
/// [`refused_key_names_json`]).
const REFUSED_ARGUMENTS_MAX_BYTES: usize = 4096;

/// The input fields a reservation's target is read from: those that name
/// what a call acts on. Every other field (text, bodies, commands, paths,
/// tokens, values being set) is never read.
const TARGET_FIELDS: [&str; 40] = [
    "id",
    "task",
    "task_id",
    "task_ids",
    "source_task_id",
    "linked_task",
    "during_task",
    "run_id",
    "run_ids",
    "job_id",
    "job_run_id",
    "job_name",
    "claim_id",
    "request_id",
    "request_key",
    "reservation_id",
    "reconciliation_id",
    "handoff_id",
    "lineage_key",
    "reverses",
    "dedupe_key",
    "name",
    "definition",
    "key",
    "channel",
    "tool",
    "rule",
    "plugin",
    "arm",
    "number",
    "repo",
    "branch",
    "run",
    "job",
    "host",
    "machine_id",
    "session_id",
    "by_session",
    "to_workspace",
    "rehome_to",
];

/// The longest identifier a target keeps; a longer value is left out.
const TARGET_VALUE_MAX_BYTES: usize = 128;

/// The most identifiers a target keeps from one list field.
const TARGET_LIST_MAX: usize = 8;

/// The longest target stored.
const TARGET_MAX_BYTES: usize = 512;

thread_local! {
    static DENIAL_LIVENESS: Cell<Option<bool>> = const { Cell::new(None) };
    static PLUGIN_CALL_BINDING: RefCell<Option<PluginCallBinding>> = const { RefCell::new(None) };
}

/// Outcome of `execute_tool_command_dispatch`: the tool's JSON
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
pub(super) struct AuditedToolCall<'a> {
    pub(super) name: &'a str,
    pub(super) input: Value,
    pub(super) execution_kind: ToolExecutionKind,
    pub(super) plugin: Option<PluginProvenance>,
    /// The call only records an error already in hand: nothing runs here,
    /// so nothing is reserved, whatever the tool's kind.
    pub(super) record_only: bool,
}

/// Where an audited dispatch writes: a mutating call's reservation before the
/// tool runs, and the final row after it.
pub(super) trait AuditRecorder {
    /// Record `reservation` in its own committed transaction, claiming
    /// `call_key` for it in the same one.
    fn reserve(
        &mut self,
        reservation: &AuditReservationParams,
        call_key: Option<&AuditCallKey>,
    ) -> Result<(), OrbitError>;

    /// Insert the final row and delete the call's reservation in one
    /// transaction.
    fn complete(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError>;

    /// Insert the final row of a call that made no reservation. `delivery`
    /// is how a report of it travels to the run's broker.
    fn record(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
        delivery: ReportDelivery,
    ) -> Result<(), OrbitError>;

    /// The audit database these writes go to, for a refusal that names it.
    fn database_path(&mut self) -> Option<PathBuf>;

    /// Whether these writes go to a run's host as the caller's reports,
    /// which reserve nothing: a call that runs in the caller is reported
    /// once it ends.
    fn reports_to_host(&mut self) -> bool {
        false
    }
}

/// Where one dispatch's audit writes go: `recorder`, or, when another
/// process owns this one's stores, that host as this process's reports.
/// Nothing here opens the stores to write then.
enum Recording<R> {
    Local(R),
    #[cfg(unix)]
    Host(StoreHost),
}

impl<R: AuditRecorder> Recording<R> {
    fn for_process(store_host: Option<StoreHost>, recorder: R) -> Self {
        #[cfg(unix)]
        if let Some(host) = store_host {
            return Self::Host(host);
        }
        let _ = store_host;
        Self::Local(recorder)
    }
}

impl<R: AuditRecorder> AuditRecorder for Recording<R> {
    fn reserve(
        &mut self,
        reservation: &AuditReservationParams,
        call_key: Option<&AuditCallKey>,
    ) -> Result<(), OrbitError> {
        match self {
            Self::Local(recorder) => recorder.reserve(reservation, call_key),
            #[cfg(unix)]
            Self::Host(_) => Err(OrbitError::Store(format!(
                "tool '{}' did not run: this process reports its calls to the host that owns \
                 its stores and holds no audit reservation",
                reservation.tool_name
            ))),
        }
    }

    fn complete(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError> {
        match self {
            Self::Local(recorder) => recorder.complete(params, invocation),
            #[cfg(unix)]
            Self::Host(host) => report_audit_row(host, params, ReportDelivery::fresh()),
        }
    }

    fn record(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
        delivery: ReportDelivery,
    ) -> Result<(), OrbitError> {
        match self {
            Self::Local(recorder) => recorder.record(params, invocation, delivery),
            #[cfg(unix)]
            Self::Host(host) => report_audit_row(host, params, delivery),
        }
    }

    fn database_path(&mut self) -> Option<PathBuf> {
        match self {
            Self::Local(recorder) => recorder.database_path(),
            #[cfg(unix)]
            Self::Host(_) => None,
        }
    }

    fn reports_to_host(&mut self) -> bool {
        match self {
            Self::Local(recorder) => recorder.reports_to_host(),
            #[cfg(unix)]
            Self::Host(_) => true,
        }
    }
}

/// An [`AuditRecorder`] over a host store `open` returns for each write.
pub(super) struct StoreAuditRecorder<F>(pub(super) F);

impl<F> AuditRecorder for StoreAuditRecorder<F>
where
    F: FnMut() -> Result<Store, OrbitError>,
{
    fn reserve(
        &mut self,
        reservation: &AuditReservationParams,
        call_key: Option<&AuditCallKey>,
    ) -> Result<(), OrbitError> {
        (self.0)()?.write(|tx| {
            tx.audit_reservation().insert(reservation)?;
            match call_key {
                Some(key) => tx.audit_call_key().claim(key, &reservation.execution_id),
                None => Ok(()),
            }
        })
    }

    fn complete(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError> {
        (self.0)()?.write(|tx| {
            tx.audit_event()
                .insert_with_invocation(params, invocation)?;
            tx.audit_reservation().consume(&params.execution_id)
        })
    }

    fn record(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
        _delivery: ReportDelivery,
    ) -> Result<(), OrbitError> {
        (self.0)()?.write(|tx| tx.audit_event().insert_with_invocation(params, invocation))
    }

    fn database_path(&mut self) -> Option<PathBuf> {
        (self.0)().ok()?.database_path()
    }
}

/// The runtime's own store, through its write-free path when the runtime
/// may not open the store for writes.
impl AuditRecorder for &Stored {
    fn reserve(
        &mut self,
        reservation: &AuditReservationParams,
        call_key: Option<&AuditCallKey>,
    ) -> Result<(), OrbitError> {
        self.reserve_audit_record(reservation, call_key)
    }

    fn complete(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError> {
        self.complete_reserved_audit_record(params, invocation)
    }

    fn record(
        &mut self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
        delivery: ReportDelivery,
    ) -> Result<(), OrbitError> {
        self.record_audit_event_reporting(params, invocation, delivery)
    }

    fn database_path(&mut self) -> Option<PathBuf> {
        Some(self.base().persistence().audit_db.clone())
    }

    fn reports_to_host(&mut self) -> bool {
        Stored::reports_to_host(self)
    }
}

/// Record the run binding a bound run's call to the binding's plugin serves
/// under, served or refused, for the enclosing audited dispatch's row.
pub(crate) fn stamp_plugin_call_binding(binding: PluginCallBinding) {
    PLUGIN_CALL_BINDING.with(|slot| *slot.borrow_mut() = Some(binding));
}

fn take_plugin_call_binding() -> Option<PluginCallBinding> {
    PLUGIN_CALL_BINDING.with(|slot| slot.borrow_mut().take())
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

pub(super) fn execute_tool_dispatch_with_audit_store<F, R>(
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
    let (role_label, working_directory, audit_context, brokered_peer_pid, call_key) = match brokered
    {
        Some(brokered) => (
            brokered.role,
            brokered.working_directory,
            brokered.context,
            brokered.peer_pid,
            brokered.call_key,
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
            claimed_owner_call_key(name, &input, session_context.as_ref()),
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
    let _ = take_plugin_call_binding();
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
        reserve_before_dispatch(
            &mut recorder,
            name,
            &AuditReservationParams {
                execution_id: execution_frame.id().to_owned(),
                tool_name: name.to_string(),
                entry_point: entry_point.audit_subcommand().to_string(),
                role: role_label.clone(),
                workspace_id: session_context
                    .as_ref()
                    .and_then(|context| context.workspace_id.clone()),
                task_id: audit_context.task_id.clone(),
                job_run_id: audit_context.job_run_id.clone(),
                activity_id: audit_context.activity_id.clone(),
                pid: std::process::id(),
                pid_start_time: own_start_identity(),
                peer_pid: brokered_peer_pid,
                host: host.clone(),
                target: Some(reservation_target(&input)),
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
        execution_id: execution_frame.id().to_owned(),
        command: "tool".to_string(),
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
        stdout_truncated: None,
        stderr_truncated: None,
        error_message,
        host,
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

/// Write the final row: with the reservation's delete when the call made one.
/// The row is audit bookkeeping, never a step of a call this one is nested
/// in.
fn persist_audit<R: AuditRecorder>(
    recorder: &mut R,
    reserved: bool,
    params: &AuditEventInsertParams,
    invocation: AuditInvocationFields<'_>,
    delivery: ReportDelivery,
) -> Result<(), OrbitError> {
    let _bookkeeping = AuditStepScope::paused();
    if reserved {
        recorder.complete(params, invocation)
    } else {
        recorder.record(params, invocation, delivery)
    }
}

/// The key a claimed worker gave a call delivered to this owner, bound to the
/// worker's claim: the run the claim binds and the owner workspace it acts in.
/// A key without a worker binding claims nothing.
fn claimed_owner_call_key(
    name: &str,
    input: &Value,
    session: Option<&ToolSessionContext>,
) -> Option<AuditCallKey> {
    let session = session?;
    let binding = session.worker_invocation.as_ref()?;
    let key = session.call_key.clone()?;
    Some(AuditCallKey {
        scope: AuditCallScope {
            origin: AUDIT_CALL_KEY_ORIGIN_CLAIM.to_string(),
            run_id: binding.bound_run_id.clone(),
            workspace_id: binding.owner_workspace_id.clone(),
        },
        key,
        tool_name: name.to_string(),
        input_digest: orbit_common::protocol::canonical_call_digest(name, input),
    })
}

/// Reserve a mutating call's audit record, retrying once a lock that outlasts
/// one busy timeout, as completion does. A reservation that still fails
/// refuses the call before the tool runs.
fn reserve_before_dispatch<R: AuditRecorder>(
    recorder: &mut R,
    name: &str,
    reservation: &AuditReservationParams,
    call_key: Option<&AuditCallKey>,
) -> Result<(), OrbitError> {
    let mut reserved = recorder.reserve(reservation, call_key);
    if reserved.as_ref().is_err_and(OrbitError::is_lock_busy) {
        tracing::warn!(
            tool = name,
            "audit reservation lost the audit-store lock; retrying with the busy timeout"
        );
        reserved = recorder.reserve(reservation, call_key);
    }
    // A key already claimed is the caller's own repeat, or another call
    // under its key: the reservation rolled back and the call does not run.
    // The call that claimed the key is the account of it.
    if let Err(err @ OrbitError::CallKeyClaimed { .. }) = reserved {
        tracing::warn!(
            tool = name,
            error = %err,
            "a call key was claimed again; the call did not run"
        );
        return Err(err);
    }
    if let Err(err) = reserved {
        let database = recorder.database_path().map_or_else(
            || "the audit database".to_string(),
            |path| format!("'{}'", path.display()),
        );
        return Err(reservation_refusal(name, &database, err));
    }
    tracing::debug!(
        tool = name,
        execution_id = %reservation.execution_id,
        "audit record reserved before the call runs"
    );
    Ok(())
}

/// The refusal of a call whose audit record could not be reserved in
/// `database`. Nothing ran. Whether the call can simply be retried follows
/// the store's typed cause: a busy or locked database can clear by itself; a
/// read-only or access-denied one must be made writable first, and keeps that
/// classification.
fn reservation_refusal(name: &str, database: &str, err: OrbitError) -> OrbitError {
    if err.is_readonly_or_access_failure() {
        return OrbitError::storage(
            orbit_common::StorageLayer::Store,
            true,
            format!(
                "tool '{name}' did not run: its audit record could not be reserved because \
                 {database} is not writable ({err}). Nothing was changed; make {database} \
                 writable before calling again."
            ),
        );
    }
    let advice = if err.is_lock_busy() {
        "the database stayed busy or locked, which passes by itself, so the call can be retried"
    } else {
        "check that database before calling again"
    };
    OrbitError::Store(format!(
        "tool '{name}' did not run: its audit record could not be reserved in {database} \
         ({err}). Nothing was changed; {advice}."
    ))
}

/// This process's start-identity token, read once: with the pid it tells
/// this process apart from a later one given the same pid.
fn own_start_identity() -> Option<String> {
    static IDENTITY: OnceLock<Option<String>> = OnceLock::new();
    IDENTITY
        .get_or_init(|| {
            orbit_common::process::identity::process_start_identity_token(std::process::id())
        })
        .clone()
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

/// What a call is aimed at, for its audit reservation: the identifier fields
/// of its input as `field=value` pairs, or [`AUDIT_RESERVATION_NO_TARGET`].
/// A value is kept only when it is a short identifier the shared redaction
/// leaves unchanged; otherwise the field shows as `field=(omitted)`.
fn reservation_target(input: &Value) -> String {
    let identifier = |value: &Value| -> Option<String> {
        let text = match value {
            Value::String(text) => text.trim().to_string(),
            Value::Number(number) => number.to_string(),
            _ => return None,
        };
        let shaped = !text.is_empty()
            && text.len() <= TARGET_VALUE_MAX_BYTES
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._:@#/-".contains(c));
        (shaped && redact_sensitive_env_text(&redact_all(&text)) == text).then_some(text)
    };
    let mut pairs = Vec::new();
    for field in TARGET_FIELDS {
        let Some(value) = input.get(field) else {
            continue;
        };
        let values = match value {
            Value::Array(items) => items
                .iter()
                .take(TARGET_LIST_MAX)
                .map(|item| identifier(item).unwrap_or_else(|| "(omitted)".to_string()))
                .chain(
                    (items.len() > TARGET_LIST_MAX)
                        .then(|| format!("+{} more", items.len() - TARGET_LIST_MAX)),
                )
                .collect::<Vec<_>>(),
            Value::Null => continue,
            value => vec![identifier(value).unwrap_or_else(|| "(omitted)".to_string())],
        };
        if !values.is_empty() {
            pairs.push(format!("{field}={}", values.join(",")));
        }
    }
    if pairs.is_empty() {
        return AUDIT_RESERVATION_NO_TARGET.to_string();
    }
    let mut target = String::new();
    for (index, pair) in pairs.iter().enumerate() {
        let separator = usize::from(!target.is_empty());
        let rest = format!(" +{} more", pairs.len() - index);
        if target.len() + separator + pair.len() + rest.len() > TARGET_MAX_BYTES {
            target.push_str(&rest[usize::from(target.is_empty())..]);
            break;
        }
        if separator == 1 {
            target.push(' ');
        }
        target.push_str(pair);
    }
    target
}

/// The `arguments_json` of a routine control call that names a routine: its
/// action, the routine and the requested `enabled` state, redacted. `None`
/// for a call that names none, such as `list`.
fn routine_control_arguments(input: &Value) -> Option<String> {
    input.get("name")?;
    let fields: serde_json::Map<String, Value> = ["action", "name", "enabled"]
        .into_iter()
        .filter_map(|field| Some((field.to_string(), input.get(field)?.clone())))
        .collect();
    Some(refused_arguments_json(Value::Object(fields)))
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
pub(in crate::adapter::command::dispatch) fn refused_arguments_json(arguments: Value) -> String {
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

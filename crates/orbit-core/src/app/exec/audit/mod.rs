//! Which audit row a caller is owed, and the fields every row shares.
//!
//! - A command line is owed the invocation row ([`invocation`]). When the CLI
//!   entry scopes settlement with
//!   [`InvocationAuditScope`](crate::app::InvocationAuditScope), a successful
//!   `exec` defers that write until output rendering finishes (or unwinds),
//!   then marks the row as recorded so the scope writes no second one.
//! - A session is owed the row its command declares, or none: the
//!   `dashboard.operations` row of a governed dashboard write ([`dashboard`]),
//!   the writer an app supplies (the task app's `task.mutation` row), or both
//!   (an authorization denial is recorded once on `dashboard.operations`, and
//!   an admitted outcome runs both).
//! - A tool call is owed none: the generic tool entry audited it.

mod dashboard;
mod invocation;
mod role;
mod scope;

use orbit_common::OrbitError;
use orbit_store::AuditEventInsertParams;
use orbit_types::telemetry::AuditEventStatus;

use self::dashboard::DashboardAudit;
use self::invocation::defer_or_finish;
use super::{App, Caller, Operation};
use crate::runtime::stored::ReportDelivery;
use crate::{Core, Error};

pub(crate) use dashboard::DashboardRow;
pub(super) use dashboard::GlobalDashboardAudit;
pub(in crate::app) use invocation::StreamAudit;
pub(super) use invocation::{AuditGuard, DeferredAudit, enter_deferral, take_deferred};
pub(crate) use role::audit_role_label;
pub use scope::{
    AuditWriteFailure, CommandMeta, InvocationAuditScope, InvocationRow, audit_write_warning,
    record_bootstrap_failure_audit, record_runtime_free_audit, report_refused_invocation,
    take_owed_audit_warning, take_tool_audit_recorded,
};
pub(crate) use scope::{begin_tool_invocation, mark_tool_audit_owed, mark_tool_audit_recorded};

/// The writer an app supplies for a session's command: it records the
/// command's one row once the outcome is known.
pub(crate) type SessionAudit<O> = Box<dyn FnOnce(&Core, &Result<O, Error>)>;

/// The audit one command is owed, started before it is admitted so a refusal
/// is recorded.
pub(super) enum Audit<A: App> {
    None,
    Invocation(Box<AuditGuard>),
    Session {
        dashboard: Option<Box<DashboardAudit>>,
        session: Option<SessionAudit<A::Outcome>>,
    },
}

impl<A: App> Audit<A> {
    /// Record how the command ended.
    pub(super) fn finish(self, core: &Core, result: &Result<A::Outcome, Error>) {
        match self {
            Self::None => {}
            Self::Invocation(mut guard) => match result {
                Ok(outcome) => defer_or_finish(*guard, A::exit_code(outcome)),
                Err(error) => guard.failed(error),
            },
            Self::Session { dashboard, session } => {
                // When a command declares a dashboard row, a refused session is
                // recorded once on `dashboard.operations`; an admitted outcome
                // runs `A::dashboard_row` and any app `session_audit`.
                let denied_by_dashboard_row = dashboard.is_some()
                    && matches!(result, Err(OrbitError::AuthorizationDenied(_)));
                if let Some(audit) = dashboard {
                    audit.finish::<A>(core, result);
                }
                if !denied_by_dashboard_row && let Some(write) = session {
                    write(core, result);
                }
            }
        }
    }
}

pub(super) fn dashboard_audit(
    session: super::Session,
    row: super::operation::DashboardRowSpec,
) -> DashboardAudit {
    DashboardAudit::start(session, row)
}

/// Start the audit the caller of `core` is owed for `command`.
pub(super) fn start<A: App>(core: &Core, operation: &Operation, command: &A::Command) -> Audit<A> {
    match core.caller() {
        Caller::Tool => Audit::None,
        Caller::CommandLine if operation.invocation_audit => {
            Audit::Invocation(Box::new(AuditGuard::start(core, operation.clone())))
        }
        Caller::CommandLine => Audit::None,
        Caller::Session(session) => {
            let dashboard = operation
                .dashboard_row
                .as_ref()
                .map(|row| Box::new(DashboardAudit::start(session, row.clone())));
            let session_audit = A::session_audit(command);
            if dashboard.is_none() && session_audit.is_none() {
                Audit::None
            } else {
                Audit::Session {
                    dashboard,
                    session: session_audit,
                }
            }
        }
    }
}

/// The unredacted message of an invocation row recorded as `denied` for a
/// typed refusal every invocation surface shares, or `None` when the error is
/// an ordinary failure. A policy or capability refusal carries its bare
/// message; a decision or notice refusal that is a policy denial carries its
/// `Display` text.
pub(crate) fn typed_refusal_message(error: &OrbitError) -> Option<String> {
    match error {
        OrbitError::PolicyDenied(message) | OrbitError::CapabilityDenied(message) => {
            Some(message.clone())
        }
        OrbitError::DecisionRefused { code, .. } if code.is_policy_denial() => {
            Some(error.to_string())
        }
        OrbitError::NoticeRefused { code, .. } if code.is_policy_denial() => {
            Some(error.to_string())
        }
        OrbitError::RunBindingRefused { .. } => Some(error.to_string()),
        _ => None,
    }
}

/// [`typed_refusal_message`] for a command-line invocation row, which also
/// records an authorization refusal as `denied`.
pub(super) fn cli_refusal_message(error: &OrbitError) -> Option<String> {
    match error {
        OrbitError::AuthorizationDenied(_) => Some(error.to_string()),
        _ => typed_refusal_message(error),
    }
}

/// A row for `command` with the fields every row shares: this process, and
/// no attribution a writer has not named.
fn unattributed_row(execution_id: String, command: &str) -> AuditEventInsertParams {
    AuditEventInsertParams {
        execution_id,
        command: command.to_string(),
        subcommand: None,
        tool_name: None,
        target_type: None,
        target_id: None,
        role: String::new(),
        status: AuditEventStatus::Failure,
        exit_code: -1,
        duration_ms: 0,
        working_directory: String::new(),
        arguments_json: None,
        stdout_truncated: None,
        stderr_truncated: None,
        error_message: None,
        host: None,
        pid: std::process::id(),
        session_id: None,
        workspace_id: None,
        caller_machine_id: None,
        caller_machine_name: None,
        process_machine_id: None,
        process_machine_name: None,
        transport: None,
        effective_capabilities: Default::default(),
        origin_session_id: None,
        mcp_call_id: None,
        lease_id: None,
        task_id: None,
        job_run_id: None,
        activity_id: None,
        step_index: None,
    }
}

/// Write a persistent audit row with the default invocation fields.
pub(super) fn record_audit_event(
    rt: &crate::runtime::Stored,
    params: &orbit_store::contract::AuditEventInsertParams,
) -> Result<(), orbit_common::OrbitError> {
    record_audit_event_after(rt, params, ReportDelivery::fresh())
}

/// [`record_audit_event`] as `delivery` says: beside a run's broker, the
/// report goes under the invocation's key, and waits only briefly when the
/// invocation or an earlier report of it already found the broker
/// unavailable.
pub(super) fn record_audit_event_after(
    rt: &crate::runtime::Stored,
    params: &orbit_store::contract::AuditEventInsertParams,
    delivery: ReportDelivery,
) -> Result<(), orbit_common::OrbitError> {
    rt.record_audit_event_reporting(
        params,
        orbit_store::contract::AuditInvocationFields::default(),
        delivery,
    )
}

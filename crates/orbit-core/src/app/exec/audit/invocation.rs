//! The command-line invocation row: how it settles, the fields every writer of
//! it fills alike, and its drop guard.

use orbit_common::Env;
use orbit_common::observability::audit_id::audit_execution_id;
use orbit_common::security::redaction::redact_sensitive_env_text;
use orbit_store::AuditEventInsertParams;
use orbit_types::telemetry::AuditEventStatus;
use std::cell::RefCell;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::time::Instant;

use crate::app::exec::Operation;
use crate::app::exec::operation::AuditRole;
use crate::runtime::stored::{ReportConnect, ReportDelivery};
use crate::{Core, Error};

thread_local! {
    /// Active CLI invocation audit settlement scope. `Some(None)` means the
    /// CLI entry is ready to settle one deferred `AuditGuard` after output
    /// rendering completes; `Some(Some(_))` holds the unsettled guard.
    static DEFERRED_INVOCATION_AUDIT: RefCell<Option<Option<Box<DeferredAudit>>>> =
        const { RefCell::new(None) };
}

/// How an invocation ended, as its row records it.
pub(super) struct Settlement {
    pub(super) status: AuditEventStatus,
    pub(super) exit_code: i32,
    /// Already redacted.
    pub(super) error_message: Option<String>,
}

impl Settlement {
    /// What a row says until it is settled: failed with exit code -1.
    pub(super) const UNSETTLED: Self = Self {
        status: AuditEventStatus::Failure,
        exit_code: -1,
        error_message: None,
    };

    /// Settle a command that answered an exit code or ended with an error.
    /// `audit_message` describes a non-zero exit code; an error carries its
    /// own message.
    pub(super) fn new(result: Result<i32, &Error>, audit_message: Option<&str>) -> Self {
        let (status, exit_code, message) = match result {
            Ok(0) => (AuditEventStatus::Success, 0, None),
            Ok(exit_code) => (
                AuditEventStatus::Failure,
                exit_code,
                audit_message.map(str::to_owned),
            ),
            Err(error) => match super::cli_refusal_message(error) {
                Some(message) => (AuditEventStatus::Denied, 1, Some(message)),
                None => (AuditEventStatus::Failure, 1, Some(error.to_string())),
            },
        };
        Self {
            status,
            exit_code,
            error_message: message.as_deref().map(redact_sensitive_env_text),
        }
    }
}

/// An invocation audit guard held across a streaming command until the stream
/// terminates. Dropping it without calling [`Self::finish`] still writes a
/// failure row (`exit_code = -1`).
pub(in crate::app) struct StreamAudit(pub(in crate::app::exec) Option<AuditGuard>);

impl StreamAudit {
    /// Settle the stream's final outcome and write its invocation audit row.
    pub(in crate::app) fn finish(mut self, result: &Result<(), Error>) {
        if let Some(guard) = self.0.as_mut() {
            match result {
                Ok(()) => guard.finished(0),
                Err(error) => guard.failed(error),
            }
        }
    }
}

/// Writes one command's invocation audit row when dropped, so an early return
/// or a panic still leaves it. Until [`Self::finished`] is called the row says
/// the command failed with exit code -1.
pub(in crate::app::exec) struct AuditGuard {
    runtime: Core,
    operation: Operation,
    execution_id: String,
    start: Instant,
    settlement: Settlement,
    /// How long a report of this row waits for the run's broker.
    report_connect: ReportConnect,
}

impl AuditGuard {
    pub(in crate::app::exec) fn start(core: &Core, operation: Operation) -> Self {
        // A row an earlier invocation on this thread left owed is not this
        // one's: its key must not carry over to this command's row.
        super::scope::discard_owed_invocation();
        Self {
            runtime: core.clone(),
            operation,
            execution_id: audit_execution_id("exec"),
            start: Instant::now(),
            settlement: Settlement::UNSETTLED,
            report_connect: ReportConnect::Full,
        }
    }

    fn row(&self) -> AuditEventInsertParams {
        let base = self.runtime.base();
        AuditEventInsertParams {
            subcommand: self
                .operation
                .recorded_subcommand
                .then(|| self.operation.subcommand.clone()),
            tool_name: self.operation.recorded_tool_name.clone(),
            target_type: self.operation.target_type.map(ToOwned::to_owned),
            target_id: self.operation.target_id.clone(),
            role: match &self.operation.audit_role {
                Some(AuditRole::Fixed(role)) => (*role).to_string(),
                Some(AuditRole::ToolRun {
                    input,
                    agent,
                    model,
                }) => super::role::audit_role_label(
                    base.env(),
                    input,
                    agent.as_deref(),
                    model.as_deref(),
                ),
                None => base.actor().audit_role().to_string(),
            },
            status: self.settlement.status,
            exit_code: self.settlement.exit_code,
            arguments_json: self.operation.arguments_json.clone(),
            error_message: self.settlement.error_message.clone(),
            ..runtime_row(
                &self.runtime,
                self.start,
                self.execution_id.clone(),
                self.operation.command,
                self.operation.job_run_id.clone(),
            )
        }
    }

    /// Record that the command ran and answers `exit_code`.
    pub(in crate::app::exec) fn finished(&mut self, exit_code: i32) {
        self.finished_with_message(exit_code, None);
    }

    /// Record that the command ran and answers `exit_code`, optionally carrying
    /// a redacted audit message when `exit_code != 0`.
    pub(in crate::app::exec) fn finished_with_message(
        &mut self,
        exit_code: i32,
        audit_message: Option<&str>,
    ) {
        self.settlement = Settlement::new(Ok(exit_code), audit_message);
    }

    /// Record the error the command ended with.
    pub(in crate::app::exec) fn failed(&mut self, error: &Error) {
        self.settlement = Settlement::new(Err(error), None);
        self.report_connect = ReportConnect::after(error);
    }
}

impl Drop for AuditGuard {
    fn drop(&mut self) {
        let row = self.row();
        // The row goes under the invocation's one report key, and briefly
        // when an earlier writer of it found the run's broker unavailable
        // or lost its answer.
        let owed = super::scope::owed_report_delivery();
        let delivery = ReportDelivery {
            connect: self.report_connect.shorter(owed.connect),
            ..owed
        };
        let written = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::record_audit_event_after(self.runtime.stored()?, &row, delivery)
        }));
        // A row that was not written stays owed: the command line's
        // invocation scope then writes it, and reports the failure if it
        // fails again.
        match written {
            Ok(Ok(())) => super::scope::mark_tool_audit_recorded(),
            Ok(Err(error)) => super::scope::mark_tool_audit_owed(delivery, &error),
            Err(_) => {}
        }
    }
}

/// A succeeded command's guard, held for the command-line scope to settle once
/// rendering is done. Dropping it unsettled writes the guard's `failure / -1`
/// row.
pub(in crate::app::exec) struct DeferredAudit {
    guard: AuditGuard,
    exit_code: i32,
}

impl DeferredAudit {
    /// The exit code the command itself answered.
    pub(in crate::app::exec) fn exit_code(&self) -> i32 {
        self.exit_code
    }

    /// Settle the row with the rendered outcome's exit code and message.
    pub(in crate::app::exec) fn finish(mut self, exit_code: i32, audit_message: Option<&str>) {
        self.guard.finished_with_message(exit_code, audit_message);
    }

    /// Settle the row with the error rendering ended with.
    pub(in crate::app::exec) fn fail(mut self, error: &Error) {
        self.guard.failed(error);
    }
}

/// Open the deferral slot on this thread for a command-line scope. Returns
/// `false` when a scope already holds it, so nested scopes defer nothing.
pub(in crate::app::exec) fn enter_deferral() -> bool {
    DEFERRED_INVOCATION_AUDIT.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_some() {
            return false;
        }
        *slot = Some(None);
        true
    })
}

/// Close the deferral slot opened by [`enter_deferral`], returning the guard a
/// succeeded command deferred into it, if any.
pub(in crate::app::exec) fn take_deferred() -> Option<Box<DeferredAudit>> {
    DEFERRED_INVOCATION_AUDIT.with(|slot| slot.borrow_mut().take().flatten())
}

/// Hand a succeeded command-line invocation's guard to the active scope on
/// this thread, or settle it immediately when no scope is open (for example,
/// direct in-process `exec` calls).
pub(super) fn defer_or_finish(guard: AuditGuard, exit_code: i32) {
    let immediate = DEFERRED_INVOCATION_AUDIT.with(|slot| {
        let mut slot = slot.borrow_mut();
        match slot.as_mut() {
            Some(pending) if pending.is_none() => {
                *pending = Some(Box::new(DeferredAudit { guard, exit_code }));
                None
            }
            _ => Some(guard),
        }
    });
    if let Some(mut guard) = immediate {
        guard.finished(exit_code);
    }
}

/// An invocation row's identity and what this process's environment
/// attributes it to. `job_run_id` is the run the command named, which wins
/// over the environment's.
pub(super) fn environment_row(
    env: &Env,
    execution_id: String,
    command: &str,
    job_run_id: Option<String>,
) -> AuditEventInsertParams {
    fn env_text(value: Option<&OsStr>) -> Option<String> {
        value
            .and_then(OsStr::to_str)
            .filter(|text| !text.is_empty())
            .map(ToOwned::to_owned)
    }
    AuditEventInsertParams {
        host: env
            .hostname()
            .and_then(OsStr::to_str)
            .map(ToOwned::to_owned),
        task_id: env_text(env.orbit_task_id()),
        job_run_id: job_run_id.or_else(|| env_text(env.orbit_run_id())),
        activity_id: env_text(env.orbit_activity_id()),
        step_index: env
            .orbit_step_index()
            .and_then(OsStr::to_str)
            .and_then(|text| text.parse().ok()),
        ..AuditEventInsertParams::unattributed(execution_id, command)
    }
}

/// [`environment_row`] for a writer that holds the invocation's runtime, which
/// also records the bound task partition, the runtime base's working directory
/// and the time since `start`.
pub(super) fn runtime_row(
    runtime: &Core,
    start: Instant,
    execution_id: String,
    command: &str,
    job_run_id: Option<String>,
) -> AuditEventInsertParams {
    let base = runtime.base();
    AuditEventInsertParams {
        duration_ms: start.elapsed().as_millis() as i64,
        working_directory: directory_text(base.working_directory()),
        workspace_id: base
            .workspace_runtime_binding()
            .map(|binding| binding.task_partition_id.clone()),
        ..environment_row(base.env(), execution_id, command, job_run_id)
    }
}

/// A row's working directory: `.` when it cannot be read.
pub(super) fn directory_text(directory: std::io::Result<PathBuf>) -> String {
    directory
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string())
}

//! The command-line invocation row and its drop guard.

use orbit_common::observability::audit_id::audit_execution_id;
use orbit_common::security::redaction::redact_sensitive_env_text;
use orbit_store::AuditEventInsertParams;
use orbit_types::telemetry::AuditEventStatus;
use std::cell::RefCell;
use std::ffi::OsStr;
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
    status: AuditEventStatus,
    exit_code: i32,
    error_message: Option<String>,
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
            status: AuditEventStatus::Failure,
            exit_code: -1,
            error_message: None,
            report_connect: ReportConnect::Full,
        }
    }

    fn row(&self) -> AuditEventInsertParams {
        let runtime = &self.runtime;
        let env = runtime.base().env();
        let env_text = |value: Option<&OsStr>| {
            value
                .and_then(OsStr::to_str)
                .filter(|text| !text.is_empty())
                .map(ToOwned::to_owned)
        };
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
                }) => super::role::audit_role_label(env, input, agent.as_deref(), model.as_deref()),
                None => runtime.base().actor().audit_role().to_string(),
            },
            status: self.status,
            exit_code: self.exit_code,
            duration_ms: self.start.elapsed().as_millis() as i64,
            working_directory: runtime
                .base()
                .working_directory()
                .map(|path| path.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".to_string()),
            arguments_json: self.operation.arguments_json.clone(),
            error_message: self.error_message.clone(),
            host: env
                .hostname()
                .and_then(OsStr::to_str)
                .map(ToOwned::to_owned),
            workspace_id: runtime
                .base()
                .workspace_runtime_binding()
                .map(|binding| binding.task_partition_id.clone()),
            task_id: env_text(env.orbit_task_id()),
            job_run_id: self
                .operation
                .job_run_id
                .clone()
                .or_else(|| env_text(env.orbit_run_id())),
            activity_id: env_text(env.orbit_activity_id()),
            step_index: env
                .orbit_step_index()
                .and_then(OsStr::to_str)
                .and_then(|text| text.parse().ok()),
            ..AuditEventInsertParams::unattributed(
                self.execution_id.clone(),
                self.operation.command,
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
        self.status = match exit_code {
            0 => AuditEventStatus::Success,
            _ => AuditEventStatus::Failure,
        };
        self.exit_code = exit_code;
        self.error_message = (exit_code != 0)
            .then_some(audit_message)
            .flatten()
            .map(redact_sensitive_env_text);
    }

    /// Record the error the command ended with.
    pub(in crate::app::exec) fn failed(&mut self, error: &Error) {
        let denial = super::cli_refusal_message(error);
        self.status = match denial {
            Some(_) => AuditEventStatus::Denied,
            None => AuditEventStatus::Failure,
        };
        self.exit_code = 1;
        self.error_message = Some(redact_sensitive_env_text(
            &denial.unwrap_or_else(|| error.to_string()),
        ));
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

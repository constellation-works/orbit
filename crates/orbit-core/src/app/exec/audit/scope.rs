//! One command-line invocation's audit row, across dispatch and rendering.
//!
//! A command line enters an [`InvocationAuditScope`] once its workspace is
//! open and settles it after rendering. An `exec` that succeeds inside the
//! scope defers its invocation row here, so the row records the rendered
//! outcome. An invocation that never reaches an `exec` (a command line
//! refused its input first, or a tool call the runtime ran without writing a
//! row) is written by the scope itself, from the [`CommandMeta`] the command
//! line declared, so every invocation leaves exactly one row.

use orbit_common::OrbitError;
use orbit_common::observability::audit_id::audit_execution_id;
use orbit_common::security::redaction::redact_sensitive_env_text;
use orbit_store::AuditEventInsertParams;
use orbit_types::telemetry::AuditEventStatus;
use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::fmt;
use std::time::Instant;

use super::{DeferredAudit, enter_deferral, take_deferred};
#[cfg(unix)]
use crate::runtime::StoreHost;
#[cfg(unix)]
use crate::runtime::plugin::broker::InvocationReport;
#[cfg(unix)]
use crate::runtime::plugin::report_invocation;
#[cfg(unix)]
use crate::runtime::stored::ReportKey;
use crate::runtime::stored::{ReportConnect, ReportDelivery};
use crate::{Core, Error};

/// What a command line declares about one invocation: the fields of the
/// invocation row the scope writes when no `exec` writes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandMeta {
    /// The top-level command.
    pub command: String,
    /// The subcommand, when the command has one.
    pub subcommand: Option<String>,
    /// The tool the invocation calls, when it calls one.
    pub tool_name: Option<String>,
    /// The kind of record the invocation targets.
    pub target_type: Option<String>,
    /// The record the invocation targets.
    pub target_id: Option<String>,
    /// The audit role the invocation acts under.
    pub role: String,
    /// The invocation's arguments, as JSON text.
    pub arguments_json: Option<String>,
    /// The run the invocation belongs to, where the command names one.
    pub job_run_id: Option<String>,
}

/// Why a scope's own invocation row was not written. Its `Display` is the
/// line a command line reports on stderr.
#[derive(Debug)]
pub enum AuditWriteFailure {
    /// The store refused the row.
    Failed(Error),
    /// Writing the row panicked.
    Panicked,
}

impl fmt::Display for AuditWriteFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(error) => formatter.write_str(&audit_write_warning(error)),
            Self::Panicked => formatter.write_str("critical: audit panic during drop"),
        }
    }
}

/// Scopes command-line invocation audit settlement across command dispatch and
/// CLI output rendering.
///
/// While active on the current thread, a command-line app `exec` that succeeds
/// defers its invocation audit guard here instead of writing `success` before
/// stdout rendering completes. [`Self::settle`] records the final render
/// result, exit code and optional audit message and flushes the audit row
/// before process exit; dropping the scope without settling (for example, on
/// panic unwind when stdout fails) drops the guard unsettled so it persists
/// `failure` with `exit_code = -1`.
///
/// When no `exec` (and no tool call) recorded a row for the invocation, the
/// scope writes one from its [`CommandMeta`], with the same outcome.
pub struct InvocationAuditScope {
    active: bool,
    own_row: Option<OwnRow>,
}

impl InvocationAuditScope {
    /// Begin deferring command-line invocation audit settlement on this thread
    /// until [`Self::settle`] or drop, for the invocation `meta` declares on
    /// the workspace `core` opened.
    pub fn enter(core: &Core, meta: CommandMeta) -> Self {
        let active = enter_deferral();
        Self {
            active,
            own_row: Some(OwnRow::start(core.clone(), meta)),
        }
    }

    fn take_deferred(&mut self) -> Option<Box<DeferredAudit>> {
        if !self.active {
            return None;
        }
        self.active = false;
        take_deferred()
    }

    /// Settle the invocation with the complete dispatch and rendering
    /// outcome, flushing its row before returning.
    ///
    /// Rendering errors take precedence over the command's or payload's
    /// declared exit code and audit message. An error is returned only when
    /// the scope's own row could not be written.
    pub fn settle(
        mut self,
        result: Result<(), &Error>,
        exit_code: i32,
        audit_message: Option<&str>,
    ) -> Result<(), AuditWriteFailure> {
        if let Some(deferred) = self.take_deferred() {
            match result {
                Ok(()) => {
                    let effective_exit_code = if exit_code != 0 {
                        exit_code
                    } else {
                        deferred.exit_code()
                    };
                    deferred.finish(effective_exit_code, audit_message);
                }
                Err(error) => deferred.fail(error),
            }
        }
        let Some(mut row) = self.own_row.take() else {
            return Ok(());
        };
        row.settle(result, exit_code, audit_message);
        row.write()
    }
}

impl Drop for InvocationAuditScope {
    fn drop(&mut self) {
        // Flush any unsettled `exec` guard before the scope's own row checks
        // whether one was recorded, so an early drop or a panic unwind during
        // rendering persists that guard's `failure / -1` row and no second one.
        drop(self.take_deferred());
        if let Some(row) = self.own_row.take()
            && let Err(failure) = row.write()
        {
            tracing::error!(%failure, "invocation audit row not written");
        }
    }
}

/// The row an invocation is owed when no `exec` writes one. Until it is
/// settled it says the command failed with exit code -1.
struct OwnRow {
    runtime: Core,
    meta: CommandMeta,
    execution_id: String,
    start: Instant,
    status: AuditEventStatus,
    exit_code: i32,
    error_message: Option<String>,
    /// How long a report of this row waits for the run's broker.
    report_connect: ReportConnect,
}

impl OwnRow {
    fn start(runtime: Core, meta: CommandMeta) -> Self {
        Self {
            runtime,
            meta,
            execution_id: audit_execution_id("exec"),
            start: Instant::now(),
            status: AuditEventStatus::Failure,
            exit_code: -1,
            error_message: None,
            report_connect: ReportConnect::Full,
        }
    }

    fn row(&self) -> AuditEventInsertParams {
        let env = self.runtime.base().env();
        let env_text = |value: Option<&OsStr>| {
            value
                .and_then(OsStr::to_str)
                .filter(|text| !text.is_empty())
                .map(ToOwned::to_owned)
        };
        AuditEventInsertParams {
            execution_id: self.execution_id.clone(),
            command: self.meta.command.clone(),
            subcommand: self.meta.subcommand.clone(),
            tool_name: self.meta.tool_name.clone(),
            target_type: self.meta.target_type.clone(),
            target_id: self.meta.target_id.clone(),
            role: self.meta.role.clone(),
            status: self.status,
            exit_code: self.exit_code,
            duration_ms: self.start.elapsed().as_millis() as i64,
            working_directory: self
                .runtime
                .base()
                .working_directory()
                .map(|path| path.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".to_string()),
            arguments_json: self.meta.arguments_json.clone(),
            stdout_truncated: None,
            stderr_truncated: None,
            error_message: self.error_message.clone(),
            host: env
                .hostname()
                .and_then(OsStr::to_str)
                .map(ToOwned::to_owned),
            pid: std::process::id(),
            session_id: None,
            workspace_id: self
                .runtime
                .base()
                .workspace_runtime_binding()
                .map(|binding| binding.task_partition_id.clone()),
            caller_machine_id: None,
            caller_machine_name: None,
            process_machine_id: None,
            process_machine_name: None,
            transport: None,
            effective_capabilities: Default::default(),
            origin_session_id: None,
            mcp_call_id: None,
            lease_id: None,
            task_id: env_text(env.orbit_task_id()),
            job_run_id: self
                .meta
                .job_run_id
                .clone()
                .or_else(|| env_text(env.orbit_run_id())),
            activity_id: env_text(env.orbit_activity_id()),
            step_index: env
                .orbit_step_index()
                .and_then(OsStr::to_str)
                .and_then(|text| text.parse().ok()),
        }
    }

    /// Classify the complete dispatch and rendering outcome.
    fn settle(&mut self, result: Result<(), &Error>, exit_code: i32, audit_message: Option<&str>) {
        self.report_connect = result
            .err()
            .map_or(ReportConnect::Full, ReportConnect::after);
        let (status, exit_code, message) = match result {
            Ok(()) if exit_code != 0 => (
                AuditEventStatus::Failure,
                exit_code,
                audit_message.map(str::to_owned),
            ),
            Ok(()) => (AuditEventStatus::Success, 0, None),
            Err(error) => match super::cli_refusal_message(error) {
                Some(message) => (AuditEventStatus::Denied, 1, Some(message)),
                None => (AuditEventStatus::Failure, 1, Some(error.to_string())),
            },
        };
        self.status = status;
        self.exit_code = exit_code;
        self.error_message = message.as_deref().map(redact_sensitive_env_text);
    }

    /// Write the row, unless an `exec` or the tool entry already recorded the
    /// invocation on this thread.
    fn write(self) -> Result<(), AuditWriteFailure> {
        // The row goes under the invocation's one report key, and briefly
        // when an earlier writer of it found the run's broker unavailable or
        // lost its answer.
        let delivery = match take_tool_audit_recorded() {
            InvocationRow::Recorded => return Ok(()),
            InvocationRow::Owed(owed) => ReportDelivery {
                connect: self.report_connect.shorter(owed.connect),
                ..owed
            },
        };
        let row = self.row();
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::record_audit_event_after(self.runtime.stored()?, &row, delivery)
        })) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(AuditWriteFailure::Failed(error)),
            Err(_) => Err(AuditWriteFailure::Panicked),
        }
    }
}

/// Where the current invocation's audit row stands on this thread, as its
/// earlier writers left it for the next one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvocationRow {
    /// A writer recorded the row; a later one writes nothing.
    Recorded,
    /// The row is still owed, under the invocation's report key. `Brief` once
    /// a report of it found the run's broker unavailable or lost its answer,
    /// so the next writer waits only briefly.
    Owed(ReportDelivery),
}

/// What a store refusal of an unopened row's direct write does to its caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnopenedWriteFailure {
    /// Returned as [`AuditWriteFailure::Failed`], so the caller warns on stderr.
    Surface,
    /// Logged at debug level. A bootstrap failure already ends with its own
    /// error, which is the message the user needs.
    LogOnly,
}

/// Report `error`, a refusal of the invocation `meta` declares made before
/// anything opened, to the host that owns the stores under `global_root`
/// when another process does: the run's host beside a run's broker, or the
/// host of the confined plugin backend this process descends from. Best
/// effort: the refusal stands either way, and a report that cannot be
/// delivered is the caller's to warn about, never reported itself. Does
/// nothing in a process that owns its stores, or without a root to tell.
pub fn report_refused_invocation(
    env: &orbit_common::EnvSnapshot,
    global_root: Option<&std::path::Path>,
    meta: Option<&CommandMeta>,
    error: &Error,
) -> Result<(), AuditWriteFailure> {
    #[cfg(unix)]
    if let (Some(host), Some(meta)) = (global_root.and_then(|root| StoreHost::of(env, root)), meta)
    {
        return report_unopened(
            &host,
            meta,
            AuditEventStatus::Denied,
            Some(&error.to_string()),
            ReportConnect::after(error),
        );
    }
    let _ = (env, global_root, meta, error);
    Ok(())
}

/// Report the invocation `meta` declares, which ended before anything
/// opened, to `host`, the owner of the stores its row belongs in.
#[cfg(unix)]
fn report_unopened(
    host: &StoreHost,
    meta: &CommandMeta,
    status: AuditEventStatus,
    message: Option<&str>,
    connect: ReportConnect,
) -> Result<(), AuditWriteFailure> {
    let report = InvocationReport {
        key: ReportKey::fresh().to_string(),
        command: meta.command.clone(),
        subcommand: meta.subcommand.clone(),
        tool_name: meta.tool_name.clone(),
        target_type: meta.target_type.clone(),
        target_id: meta.target_id.clone(),
        status,
        exit_code: i32::from(status != AuditEventStatus::Success),
        duration_ms: 0,
        error_message: message.map(redact_sensitive_env_text),
        arguments_json: meta.arguments_json.clone(),
    };
    let cwd = std::env::current_dir().map_err(|error| AuditWriteFailure::Failed(error.into()))?;
    report_invocation(host, &report, &cwd, connect).map_err(AuditWriteFailure::Failed)
}

thread_local! {
    /// `None` until a writer of the current invocation's row starts it.
    static TOOL_AUDIT_ROW: Cell<Option<InvocationRow>> = const { Cell::new(None) };
    /// The warning the last failed write of the current invocation's row
    /// left, while the row is owed.
    static OWED_ROW_WARNING: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The line that warns a caller its invocation's audit row was not written
/// after `error`. A report sent beside a run's broker says which way it
/// failed: not delivered, so the host has none, or delivery unknown, so the
/// host may hold it.
pub fn audit_write_warning(error: &OrbitError) -> String {
    format!("{}: {error}", audit_warning_summary(error))
}

// Only the summary crosses the MCP boundary. Store and transport diagnostics
// can include local paths or text supplied by a backend.
fn audit_warning_summary(error: &OrbitError) -> &'static str {
    match error {
        OrbitError::OutcomeUnknown { .. } => {
            "warning: audit report delivery unknown (the host may have stored it)"
        }
        other if ReportConnect::after(other) == ReportConnect::Brief => {
            "warning: audit report not delivered"
        }
        _ => "warning: failed to write audit event",
    }
}

/// The warning for the current invocation's row when it is still owed, and
/// clear the hand-off. A surface that ends the invocation without writing the
/// row itself (an MCP call) shows it to its caller.
pub fn take_owed_audit_warning() -> Option<String> {
    let owed = matches!(
        TOOL_AUDIT_ROW.with(Cell::take),
        Some(InvocationRow::Owed(_))
    );
    let warning = OWED_ROW_WARNING.with(RefCell::take);
    owed.then_some(warning).flatten()
}

/// Start a new invocation on this thread: a tool dispatch is always one, with
/// a report key of its own.
pub(crate) fn begin_tool_invocation() -> ReportDelivery {
    let delivery = ReportDelivery::fresh();
    TOOL_AUDIT_ROW.with(|cell| cell.set(Some(InvocationRow::Owed(delivery))));
    OWED_ROW_WARNING.with(|warning| warning.replace(None));
    delivery
}

/// Drop a row an earlier invocation on this thread left owed, so its key does
/// not carry over to a new command's row. A recorded row is left as it is:
/// the command line's scope reads it to write no second row.
pub(crate) fn discard_owed_invocation() {
    TOOL_AUDIT_ROW.with(|cell| {
        if matches!(cell.get(), Some(InvocationRow::Owed(_))) {
            cell.set(None);
            OWED_ROW_WARNING.with(|warning| warning.replace(None));
        }
    });
}

/// Mark that the runtime has already persisted an audit row for the current
/// tool invocation on this thread. Higher layers (the CLI `AuditGuard`) call
/// [`take_tool_audit_recorded`] during their own teardown to suppress a
/// duplicate emission. The signal is per-thread and one-shot.
pub(crate) fn mark_tool_audit_recorded() {
    TOOL_AUDIT_ROW.with(|cell| cell.set(Some(InvocationRow::Recorded)));
    OWED_ROW_WARNING.with(|warning| warning.replace(None));
}

/// Note that writing the current invocation's row under `delivery` failed
/// with `error`. The row stays owed under the same key, so a later writer's
/// report of it is stored at most once; a report that found the broker
/// unavailable or lost its answer leaves the next one brief.
pub(crate) fn mark_tool_audit_owed(delivery: ReportDelivery, error: &OrbitError) {
    TOOL_AUDIT_ROW.with(|cell| {
        cell.set(Some(InvocationRow::Owed(ReportDelivery {
            key: delivery.key,
            connect: delivery.connect.shorter(ReportConnect::after_report(error)),
        })));
    });
    OWED_ROW_WARNING.with(|warning| warning.replace(Some(audit_warning_summary(error).to_owned())));
}

/// How the next writer of the current invocation's row reports it: under the
/// invocation's key, which this starts when no writer has. A row already
/// recorded leaves the next writer a key of its own.
pub(crate) fn owed_report_delivery() -> ReportDelivery {
    TOOL_AUDIT_ROW.with(|cell| match cell.get() {
        Some(InvocationRow::Owed(delivery)) => delivery,
        Some(InvocationRow::Recorded) => ReportDelivery::fresh(),
        None => {
            let delivery = ReportDelivery::fresh();
            cell.set(Some(InvocationRow::Owed(delivery)));
            delivery
        }
    })
}

/// Read and clear the per-thread hand-off that `mark_tool_audit_recorded`
/// and [`mark_tool_audit_owed`] leave: whether a runtime-level audit row was
/// emitted on this thread since the last call, and if not, how the owed row
/// is to be reported.
pub fn take_tool_audit_recorded() -> InvocationRow {
    OWED_ROW_WARNING.with(|warning| warning.replace(None));
    TOOL_AUDIT_ROW
        .with(Cell::take)
        .unwrap_or_else(|| InvocationRow::Owed(ReportDelivery::fresh()))
}

/// Persist an audit row for a CLI command that failed before runtime
/// composition completed (for example, a config refusal during
/// `ResolvedConfig::load`), when the global audit database already exists.
///
/// Derives the database path from `global_root` directly rather than loading
/// `config.toml`, so a config refusal never suppresses its own refusal text.
/// Best-effort: write errors are logged at debug level and never mask the
/// original refusal.
///
/// Where another process owns the stores under `global_root`, this one cannot
/// write them, so the row is reported to that host instead. A report that
/// cannot be delivered is the caller's to warn about.
pub fn record_bootstrap_failure_audit(
    env: &orbit_common::EnvSnapshot,
    global_root: &std::path::Path,
    meta: &CommandMeta,
    error: &Error,
) -> Result<(), AuditWriteFailure> {
    let audit_db =
        orbit_config::PersistenceConfig::default_for_roots(global_root, global_root).audit_db;
    write_unopened_row(
        env,
        global_root,
        &audit_db,
        meta,
        Some(error),
        UnopenedWriteFailure::LogOnly,
    )
}

/// Persist the row of a command that runs without a workspace runtime and so
/// reaches no app `exec`: it succeeded, or ended with `error`. It goes to the
/// host's audit database, when that already exists. A row the store refuses
/// is returned for the caller to warn about, whichever outcome the command had.
pub fn record_runtime_free_audit(
    env: &orbit_common::EnvSnapshot,
    global_root: &std::path::Path,
    meta: &CommandMeta,
    error: Option<&Error>,
) -> Result<(), AuditWriteFailure> {
    let audit_db = orbit_config::resolved_audit_db_path(
        env,
        &orbit_config::ConfigRoots::global_only(global_root),
    )
    .map_err(AuditWriteFailure::Failed)?;
    write_unopened_row(
        env,
        global_root,
        &audit_db,
        meta,
        error,
        UnopenedWriteFailure::Surface,
    )
}

/// Write the row of an invocation that opened no runtime into `audit_db`, or
/// report it to the process that owns the stores under `global_root`.
fn write_unopened_row(
    env: &orbit_common::EnvSnapshot,
    global_root: &std::path::Path,
    audit_db: &std::path::Path,
    meta: &CommandMeta,
    error: Option<&Error>,
    on_write_failure: UnopenedWriteFailure,
) -> Result<(), AuditWriteFailure> {
    let (status, message) = match error {
        None => (AuditEventStatus::Success, None),
        Some(error) => match super::cli_refusal_message(error) {
            Some(message) => (AuditEventStatus::Denied, Some(message)),
            None => (AuditEventStatus::Failure, Some(error.to_string())),
        },
    };
    #[cfg(unix)]
    if let Some(host) = StoreHost::of(env, global_root) {
        let connect = error.map_or(ReportConnect::Full, ReportConnect::after);
        return report_unopened(&host, meta, status, message.as_deref(), connect);
    }
    #[cfg(not(unix))]
    let _ = global_root;
    if !audit_db.exists() {
        return Ok(());
    }
    let env_text = |value: Option<&OsStr>| {
        value
            .and_then(OsStr::to_str)
            .filter(|text| !text.is_empty())
            .map(ToOwned::to_owned)
    };
    let row = AuditEventInsertParams {
        execution_id: audit_execution_id("exec"),
        command: meta.command.clone(),
        subcommand: meta.subcommand.clone(),
        tool_name: meta.tool_name.clone(),
        target_type: meta.target_type.clone(),
        target_id: meta.target_id.clone(),
        role: meta.role.clone(),
        status,
        exit_code: i32::from(status != AuditEventStatus::Success),
        duration_ms: 0,
        working_directory: std::env::current_dir()
            .map(|path| path.to_string_lossy().to_string())
            .unwrap_or_else(|_| ".".to_string()),
        arguments_json: meta.arguments_json.clone(),
        stdout_truncated: None,
        stderr_truncated: None,
        error_message: message.as_deref().map(redact_sensitive_env_text),
        host: env
            .hostname()
            .and_then(OsStr::to_str)
            .map(ToOwned::to_owned),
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
        task_id: env_text(env.orbit_task_id()),
        job_run_id: meta
            .job_run_id
            .clone()
            .or_else(|| env_text(env.orbit_run_id())),
        activity_id: env_text(env.orbit_activity_id()),
        step_index: env
            .orbit_step_index()
            .and_then(OsStr::to_str)
            .and_then(|text| text.parse().ok()),
    };
    if let Err(write_error) = orbit_store::Store::append_audit_event_at_path(
        audit_db,
        &row,
        orbit_store::contract::AuditInvocationFields::default(),
    ) {
        match on_write_failure {
            UnopenedWriteFailure::Surface => {
                return Err(AuditWriteFailure::Failed(write_error));
            }
            UnopenedWriteFailure::LogOnly => tracing::debug!(
                command = %meta.command,
                subcommand = ?meta.subcommand,
                tool_name = ?meta.tool_name,
                error = %write_error,
                "failed to persist the audit event of an invocation with no runtime"
            ),
        }
    }
    Ok(())
}

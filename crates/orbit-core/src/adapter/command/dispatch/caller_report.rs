//! The host side of an invocation report: a caller whose stores this host
//! owns says how one call that ran in the caller, or was refused there,
//! ended, and the host stores it in `caller_reports`, apart from the audit
//! rows Orbit records itself (design
//! `docs/design/plugins/specs/agent-call-broker.md` §4.4). The caller is a
//! run's sandboxed agent, reporting on the run's broker, or a confined plugin
//! backend's child, reporting on the backend's host route.
//!
//! The report records what the caller said; nothing that decides an outcome
//! reads it. Everything that identifies the caller ([`ReportSource`]) comes
//! from what the host itself knows, the run's dispatch record and
//! authenticated peer or the callback session it minted, never from the
//! report, and the report's text is bounded and redacted again here. One
//! report is kept per scope and caller key, so a report sent again after its
//! answer was lost is stored once.

use orbit_common::OrbitError;
use orbit_common::observability::audit_id::audit_execution_id;
use orbit_common::security::redaction::redact_all;
use orbit_store::Store;
use orbit_store::contract::{CallerReportParams, CallerReportStored};
use orbit_tools::{ToolExecutionKind, ToolRegistration, ToolRegistry};
use orbit_types::telemetry::AuditEventStatus;
use serde_json::{Value, json};
use std::ffi::OsStr;

use super::execute::refused_arguments_json;
use crate::redact_sensitive_env_text;
use crate::runtime::plugin::broker::{InvocationReport, runs_in_caller};

/// The longest name a report's command, subcommand, tool or target keeps.
const NAME_MAX_BYTES: usize = 256;

/// The longest error text a stored report keeps.
const ERROR_MAX_BYTES: usize = 4096;

/// Who a report is stored for, as the host that stores it knows the caller.
/// Nothing here comes from the report.
pub(in crate::adapter) struct ReportSource {
    /// What one report per key is kept under: the run a broker serves, or
    /// the scope the host minted for a plugin backend's callback session.
    pub(in crate::adapter) scope: String,
    /// The caller's role: the run's agent, or the plugin.
    pub(in crate::adapter) role: String,
    /// The caller's directory, where the host checked one, else the
    /// directory the host placed the caller in.
    pub(in crate::adapter) working_directory: String,
    /// The authenticated peer, when the report arrived on a socket that has
    /// one.
    pub(in crate::adapter) peer_pid: Option<u32>,
    pub(in crate::adapter) workspace_id: Option<String>,
    pub(in crate::adapter) task_id: Option<String>,
    pub(in crate::adapter) job_run_id: Option<String>,
    pub(in crate::adapter) activity_id: Option<String>,
}

impl ReportSource {
    /// The source of a report a confined plugin backend's child sent on its
    /// host route: the callback session `identity` this host minted, with
    /// the workspace, task and run of the host's own scope where it has
    /// them. The scope is the session's own, never its credential, and no
    /// peer is named: the route authenticates by descriptor.
    pub(in crate::adapter) fn plugin_session(
        identity: &orbit_tools::plugin::PluginCallbackIdentity,
        workspace_id: Option<String>,
        task_id: Option<String>,
        job_run_id: Option<String>,
    ) -> Result<Self, OrbitError> {
        if identity.report_scope.is_empty() {
            return Err(OrbitError::Execution(format!(
                "plugin '{}''s callback session has no report scope",
                identity.provenance.name
            )));
        }
        let working_directory = identity
            .workspace_root
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".".to_string());
        Ok(Self {
            scope: identity.report_scope.clone(),
            role: format!("plugin:{}", identity.provenance.name),
            working_directory,
            peer_pid: None,
            workspace_id: workspace_id.or_else(|| identity.workspace_id.clone()),
            task_id,
            job_run_id,
            activity_id: None,
        })
    }
}

/// Store `input`, one invocation report from `source`, stamped with what the
/// host knows of it. `registry` is the host's own, which says where a tool
/// runs; `store` is the host's audit database. A report under a key already
/// stored for the source's scope answers `already_stored` and changes
/// nothing.
pub(in crate::adapter) fn store_invocation_report(
    registry: &ToolRegistry,
    env: &orbit_common::EnvSnapshot,
    store: &Store,
    source: ReportSource,
    input: Value,
) -> Result<Value, OrbitError> {
    let report: InvocationReport = serde_json::from_value(input).map_err(|error| {
        OrbitError::InvalidInput(format!(
            "an invocation report names only the call's own outcome: {error}"
        ))
    })?;
    check_key(&report.key)?;
    refuse_unbacked_claim(registry, &report)?;
    let name =
        |value: Option<String>| value.map(|value| bounded(&redact_all(&value), NAME_MAX_BYTES));
    let execution_id = audit_execution_id("report");
    let params = CallerReportParams {
        execution_id: execution_id.clone(),
        report_scope: source.scope,
        report_key: report.key,
        command: bounded(&redact_all(&report.command), NAME_MAX_BYTES),
        subcommand: name(report.subcommand),
        tool_name: name(report.tool_name),
        target_type: name(report.target_type),
        target_id: name(report.target_id),
        role: source.role,
        status: report.status,
        exit_code: report.exit_code,
        duration_ms: report.duration_ms.max(0),
        working_directory: source.working_directory,
        arguments_json: report.arguments_json.map(|raw| {
            refused_arguments_json(
                serde_json::from_str(&raw)
                    .unwrap_or_else(|_| json!({"unparsed_arguments_bytes": raw.len()})),
            )
        }),
        error_message: report.error_message.map(|message| {
            bounded(
                &redact_sensitive_env_text(&redact_all(&message)),
                ERROR_MAX_BYTES,
            )
        }),
        host: env
            .hostname()
            .and_then(OsStr::to_str)
            .map(ToOwned::to_owned),
        pid: std::process::id(),
        peer_pid: source.peer_pid,
        workspace_id: source.workspace_id,
        task_id: source.task_id,
        job_run_id: source.job_run_id,
        activity_id: source.activity_id,
    };
    let stored = store.write(|tx| tx.caller_report().insert(&params))?;
    Ok(match stored {
        CallerReportStored::Stored => json!({"stored": "stored", "execution_id": execution_id}),
        CallerReportStored::AlreadyStored => json!({"stored": "already_stored"}),
    })
}

/// Refuse a key that is empty, too long, or not plain ASCII letters,
/// digits, `-` and `_`.
fn check_key(key: &str) -> Result<(), OrbitError> {
    if !orbit_tools::plugin::is_invocation_key(key) {
        return Err(OrbitError::InvalidInput(
            "an invocation report's key is 1 to 128 ASCII letters, digits, '-' or '_'".to_string(),
        ));
    }
    Ok(())
}

/// Refuse a report that claims a success the caller could not have had. A
/// success is accepted for a call that ran in the caller: a tool that runs
/// there, a read-only registered tool (opened in another workspace), or a
/// plain command. A registered tool the host runs, or a name nothing
/// registered, may be reported only as failed or denied.
fn refuse_unbacked_claim(
    registry: &ToolRegistry,
    report: &InvocationReport,
) -> Result<(), OrbitError> {
    let Some(tool) = report.tool_name.as_deref() else {
        return Ok(());
    };
    if report.status != AuditEventStatus::Success {
        return Ok(());
    }
    let ran_in_caller = match registry.registration(tool) {
        None => false,
        Some(_) if runs_in_caller(registry, tool) => true,
        Some(ToolRegistration::Builtin | ToolRegistration::Plugin | ToolRegistration::External) => {
            registry.execution_kind(tool) == Some(ToolExecutionKind::ReadOnly)
        }
    };
    if ran_in_caller {
        return Ok(());
    }
    Err(OrbitError::PolicyDenied(format!(
        "a caller reports a success only for a call that runs in the caller; '{tool}' runs on \
         the host, which records it"
    )))
}

/// `text` cut to at most `max` bytes on a character boundary.
fn bounded(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

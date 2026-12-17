//! Closed audit operations emitted by already-admitted internal workflows.

use orbit_common::observability::audit_id::audit_execution_id;
use orbit_store::contract::AuditEventInsertParams;
use orbit_types::task::{ACT_COUNCIL_ACTOR, OrbitAct};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::json;

use crate::Error;
use crate::runtime::Stored;

/// The child lifecycle events the executor records.
#[derive(Clone, Copy)]
pub(crate) enum ChildEvent {
    Dispatch,
    Wait,
}

impl std::fmt::Display for ChildEvent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Dispatch => "pipeline.child_dispatch",
            Self::Wait => "pipeline.child_wait",
        })
    }
}

/// A row owed by an internal operation whose admission already happened.
/// These rows supplement, and never settle, its enclosing invocation.
pub(crate) enum RecordedOperation<'a> {
    CouncilCall {
        request_id: &'a str,
        act: &'a OrbitAct,
        revision: &'a str,
        session: &'a ToolSessionContext,
    },
    Child {
        event: ChildEvent,
        status: AuditEventStatus,
        parent_run_id: Option<&'a str>,
        child_run_id: Option<&'a str>,
        arguments_json: &'a str,
        error_message: Option<&'a str>,
    },
}

/// Record one already-admitted workflow operation before its caller proceeds.
/// Store failures remain fatal or best-effort according to that caller's
/// existing contract; no additional invocation row or authority is introduced.
pub(crate) fn record_operation(rt: &Stored, operation: RecordedOperation<'_>) -> Result<(), Error> {
    match operation {
        RecordedOperation::CouncilCall {
            request_id,
            act,
            revision,
            session,
        } => council_call(rt, request_id, act, revision, session),
        RecordedOperation::Child {
            event,
            status,
            parent_run_id,
            child_run_id,
            arguments_json,
            error_message,
        } => child_event(
            rt,
            event,
            status,
            parent_run_id,
            child_run_id,
            arguments_json,
            error_message,
        ),
    }
}

fn council_call(
    rt: &Stored,
    request_id: &str,
    act: &OrbitAct,
    revision: &str,
    session: &ToolSessionContext,
) -> Result<(), Error> {
    let base = rt.base();
    let row = AuditEventInsertParams {
        execution_id: audit_execution_id("act-council-call"),
        command: "act.council_call".to_string(),
        subcommand: None,
        tool_name: Some(act.tool.clone()),
        target_type: Some("decision_request".to_string()),
        target_id: Some(request_id.to_string()),
        role: "system".to_string(),
        status: AuditEventStatus::Success,
        exit_code: 0,
        duration_ms: 0,
        working_directory: base.paths().repo_root.to_string_lossy().into_owned(),
        arguments_json: Some(
            json!({
                "request_id": request_id,
                "table_revision": revision,
                "act_digest": act.digest,
                "writer": ACT_COUNCIL_ACTOR,
            })
            .to_string(),
        ),
        stdout_truncated: None,
        stderr_truncated: None,
        error_message: None,
        host: base
            .env()
            .hostname()
            .and_then(std::ffi::OsStr::to_str)
            .map(ToOwned::to_owned),
        pid: std::process::id(),
        session_id: None,
        workspace_id: session.workspace_id.clone(),
        caller_machine_id: None,
        caller_machine_name: None,
        process_machine_id: None,
        process_machine_name: None,
        transport: None,
        effective_capabilities: [McpCapability::Operator].into_iter().collect(),
        origin_session_id: None,
        mcp_call_id: None,
        lease_id: None,
        task_id: None,
        job_run_id: None,
        activity_id: None,
        step_index: None,
    };
    super::audit::record_audit_event(rt, &row)
}

fn child_event(
    rt: &Stored,
    command: ChildEvent,
    status: AuditEventStatus,
    parent_run_id: Option<&str>,
    child_run_id: Option<&str>,
    arguments_json: &str,
    error_message: Option<&str>,
) -> Result<(), Error> {
    super::audit::record_audit_event(
        rt,
        &AuditEventInsertParams {
            execution_id: audit_execution_id("audit-child-dispatch"),
            command: command.to_string(),
            subcommand: None,
            tool_name: None,
            target_type: Some("job_run".to_string()),
            target_id: child_run_id.map(ToOwned::to_owned),
            role: "admin".to_string(),
            status,
            exit_code: i32::from(status != AuditEventStatus::Success),
            duration_ms: 0,
            working_directory: rt.base().paths().repo_root.to_string_lossy().into_owned(),
            arguments_json: Some(arguments_json.to_string()),
            stdout_truncated: None,
            stderr_truncated: None,
            error_message: error_message.map(ToOwned::to_owned),
            host: rt.base().environment().hostname.clone(),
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
            job_run_id: parent_run_id.map(ToOwned::to_owned),
            activity_id: None,
            step_index: None,
        },
    )
}

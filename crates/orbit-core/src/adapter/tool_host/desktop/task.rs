//! Desktop transport translation; application/store own mutation invariants.

use orbit_common::OrbitError;
use orbit_common::protocol::tool_input::required_string;
use orbit_types::desktop::{DesktopTaskOperation, DesktopTaskRequest};
use orbit_types::tool::ToolSessionContext;
use serde_json::Value;

use crate::OrbitRuntime;

pub(in crate::adapter::tool_host) fn read(
    runtime: &OrbitRuntime,
    session: &ToolSessionContext,
    input: Value,
) -> Result<Value, OrbitError> {
    super::read::read(runtime, session, input)
}
pub(in crate::adapter::tool_host) fn snapshot(
    runtime: &OrbitRuntime,
    session: &ToolSessionContext,
    input: Value,
) -> Result<Value, OrbitError> {
    let id = required_string(&input, &["id"], "id")?;
    let mut value = serde_json::to_value(crate::app::task::desktop_task_snapshot(
        runtime, &id, session,
    )?)
    .map_err(|error| OrbitError::Execution(format!("serialize desktop response: {error}")))?;
    if let Some(url) = runtime.task_permalink_url(&id) {
        value["url"] = serde_json::Value::String(url);
    }
    value["workspace"] = input["workspace"].clone();
    Ok(value)
}

/// The response and the task the write targeted, which the caller audits.
pub(in crate::adapter::tool_host) fn write(
    runtime: &OrbitRuntime,
    session: &ToolSessionContext,
    mut input: Value,
    agent: Option<String>,
    model: Option<String>,
) -> Result<(Value, Option<String>), OrbitError> {
    let workspace = input["workspace"].clone();
    if let Some(object) = input.as_object_mut() {
        object.remove("workspace");
        object.remove("model");
    }
    let request: DesktopTaskRequest = serde_json::from_value(input)
        .map_err(|error| OrbitError::InvalidInput(format!("invalid desktop operation: {error}")))?;
    let requested_task_id = match &request.operation {
        DesktopTaskOperation::Create { .. } => None,
        DesktopTaskOperation::Edit { id, .. }
        | DesktopTaskOperation::Comment { id, .. }
        | DesktopTaskOperation::Review { id, .. } => Some(id.clone()),
    };
    let outcome = crate::app::task::desktop_task_write(runtime, request, agent, model, session);
    let written_task_id = outcome
        .as_ref()
        .ok()
        .map(|result| result.snapshot.task.id.clone());
    let target_id = match &outcome {
        Ok(_) => written_task_id.clone(),
        Err(
            OrbitError::DesktopWriteAccepted { task_id, .. }
            | OrbitError::TaskRevisionConflict { task_id },
        ) => Some(task_id.clone()),
        Err(_) => requested_task_id,
    };
    let mut value = match outcome {
        Ok(result) => serde_json::to_value(result),
        Err(OrbitError::DesktopWriteAccepted { task_id, reason }) => {
            Ok(serde_json::json!({"accepted":true,"task_id":task_id,
                "refresh_error":orbit_common::security::redaction::redact_all(&reason)}))
        }
        Err(OrbitError::TaskRevisionConflict { task_id }) => {
            let snapshot = crate::app::task::desktop_task_snapshot(runtime, &task_id, session)?;
            Ok(serde_json::json!({
                "conflict": {"code":"revision_conflict", "message":"Task changed. Review the fresh snapshot before submitting again."},
                "snapshot": snapshot,
            }))
        }
        Err(
            error @ (OrbitError::InvalidInput(_)
            | OrbitError::InvalidInputDiagnostic { .. }
            | OrbitError::UnknownWorkspaceSelector(_)
            | OrbitError::ClaimRefused { .. }
            | OrbitError::CapabilityDenied(_)),
        ) => {
            // Core maps post-commit refresh failures to DesktopWriteAccepted. These
            // variants therefore prove validation refused before a mutation.
            Ok(serde_json::json!({"mutation_applied":false,
                "refusal":{"code":"desktop_validation_refused", "message":orbit_common::security::redaction::redact_all(&error.to_string())}}))
        }
        Err(error) => return Err(error),
    }.map_err(|error: serde_json::Error| OrbitError::Execution(format!("serialize desktop response: {error}")))?;
    if let Some(task_id) = written_task_id
        && let Some(url) = runtime.task_permalink_url(&task_id)
    {
        value["url"] = serde_json::Value::String(url);
    }
    value["workspace"] = workspace;
    Ok((value, target_id))
}

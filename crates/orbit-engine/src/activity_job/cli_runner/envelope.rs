use orbit_agent::{AgentResponseStatus, ParsedStdout};
use orbit_common::governance::authorization::governed_tool;
use orbit_types::telemetry::InvocationTrace;
use orbit_types::tool::{
    ExecutionResult, McpCapability, tool_family_action, tool_family_of_operation,
    tool_policy_operations,
};
use orbit_types::workflow::activity_job::AgentLoopSpec;
use serde_json::Value;

use crate::activity_job::dispatcher::DispatchError;

pub(super) fn cli_agent_envelope_json(
    spec: &AgentLoopSpec,
    run_id: &str,
    input: &Value,
    task_ctx: Option<&Value>,
    requested_tools: &[String],
    visible_tools: &[&str],
) -> Result<Vec<u8>, DispatchError> {
    let mut envelope = serde_json::Map::new();
    envelope.insert("schemaVersion".to_string(), Value::from(1));
    envelope.insert(
        "instruction".to_string(),
        Value::String(spec.instruction.clone()),
    );
    envelope.insert(
        "prompt".to_string(),
        Value::String(user_prompt_from_input(input)?),
    );
    envelope.insert("input".to_string(), input.clone());
    envelope.insert("run_id".to_string(), Value::String(run_id.to_string()));
    envelope.insert(
        "tools".to_string(),
        serde_json::to_value(visible_tools)
            .map_err(|err| DispatchError::CliInvocationFailed(format!("serialize tools: {err}")))?,
    );
    envelope.insert(
        "required_tools".to_string(),
        serde_json::to_value(requested_tools).map_err(|err| {
            DispatchError::CliInvocationFailed(format!("serialize required tools: {err}"))
        })?,
    );
    envelope.insert(
        "model".to_string(),
        serde_json::to_value(&spec.model)
            .map_err(|err| DispatchError::CliInvocationFailed(format!("serialize model: {err}")))?,
    );

    if let Some(task) = task_ctx {
        envelope.insert("task".to_string(), task.clone());
    }

    serde_json::to_vec(&Value::Object(envelope))
        .map_err(|err| DispatchError::CliInvocationFailed(format!("serialize envelope: {err}")))
}

/// Keep the advertised tool list aligned with the capability held by the
/// managed agent. The activity allowlist is still enforced separately, and
/// ungoverned tools remain visible as before.
///
/// An effective tool may name a family action (`orbit.run:observe`), whose
/// governed operation (`orbit.workflow.run.observe`) is what the catalog
/// keys on, so resolve through [`tool_policy_operations`] first: a tool is
/// hidden when any operation it covers is governed without the agent
/// capability.
///
/// A visible `family:action` entry is advertised as its family name, once:
/// the registry refuses a `family:action` name as a tool, while the family
/// call reaches the action. The action stays checked per call against the
/// activity policy, so a disallowed sibling is still denied.
pub(super) fn agent_visible_tools(effective_tools: &[String]) -> Vec<&str> {
    let mut visible: Vec<&str> = Vec::new();
    for tool in effective_tools {
        let agent_callable = tool_policy_operations(tool).iter().all(|operation| {
            governed_tool(operation)
                .is_none_or(|governed| governed.allowed.contains(&McpCapability::Agent))
        });
        if !agent_callable {
            continue;
        }
        let callable = match tool_family_action(tool) {
            Some((family, _)) => family.name,
            None => tool.as_str(),
        };
        if !visible.contains(&callable) {
            visible.push(callable);
        }
    }
    visible
}

/// Advertise resident operation grants by the callable tool-family name while
/// retaining their operation names in the activity policy for enforcement.
pub(super) fn append_resident_visible_tools<'a>(
    visible: &mut Vec<&'a str>,
    resident_tools: &'a [String],
) {
    for tool in resident_tools {
        let callable =
            tool_family_of_operation(tool).map_or(tool.as_str(), |(family, _)| family.name);
        if !visible.contains(&callable) {
            visible.push(callable);
        }
    }
}

/// The invocation trace of a finished provider process, or `None` when neither
/// the verdict nor a response-envelope frame yields one.
///
/// The verdict's own outcomes, including synthesized timeouts and failures,
/// keep their trace. A framed envelope the verdict rejects, because its status
/// disagrees with the exit code or its content is invalid, still belongs to an
/// invocation that spent tokens, so its telemetry is kept. That fallback is
/// gated on the frame alone, the content-blind check the completion gate also
/// uses, so the rejection itself is unchanged. The answer projection never reads
/// this trace.
pub(super) fn parse_cli_invocation_trace_from(
    parsed: &ParsedStdout<'_>,
    stderr: &[u8],
    exit_code: Option<i32>,
    duration_ms: u64,
    success: bool,
) -> Option<InvocationTrace> {
    let exec_result = cli_exec_result(parsed, stderr, exit_code, duration_ms, success);
    match parsed.parse_and_validate(&exec_result) {
        Ok((_, _, trace)) => Some(trace),
        Err(_) => parsed
            .response_envelope_protocol_check()
            .is_ok()
            .then(|| parsed.cli_invocation_trace(duration_ms)),
    }
}

/// Parse the provider's stdout as an Orbit response envelope and return the
/// object that workflow templates may consume as an activity output.
///
/// Provider CLIs commonly wrap the response in a JSON object and, in
/// Claude's case, may prefix the embedded response with explanatory prose.
/// `ParsedStdout::parse_and_validate` owns that wrapper traversal and envelope
/// validation, so the CLI backend must use the same boundary before exposing
/// output to later workflow steps.
pub(super) fn parse_cli_response_result_from(
    parsed: &ParsedStdout<'_>,
    stderr: &[u8],
    exit_code: Option<i32>,
    duration_ms: u64,
    success: bool,
) -> Result<serde_json::Map<String, Value>, String> {
    let (envelope, status, _) = parsed
        .parse_and_validate(&cli_exec_result(
            parsed,
            stderr,
            exit_code,
            duration_ms,
            success,
        ))
        .map_err(|error| error.to_string())?;

    match status {
        AgentResponseStatus::Success => {
            if let Some(Value::Object(result)) = envelope.result {
                Ok(result)
            } else {
                Err(
                    "Orbit response envelope status=success requires an object `result`"
                        .to_string(),
                )
            }
        }
        AgentResponseStatus::Failed => Err("Orbit response envelope status=failed".to_string()),
        AgentResponseStatus::Timeout => Err("Orbit response envelope status=timeout".to_string()),
    }
}

fn cli_exec_result(
    parsed: &ParsedStdout<'_>,
    stderr: &[u8],
    exit_code: Option<i32>,
    duration_ms: u64,
    success: bool,
) -> ExecutionResult {
    ExecutionResult {
        success,
        timed_out: false,
        stdout: parsed.raw().to_owned(),
        stderr: String::from_utf8_lossy(stderr).into_owned(),
        exit_code,
        duration_ms,
        output: None,
    }
}

fn user_prompt_from_input(input: &Value) -> Result<String, DispatchError> {
    match input {
        Value::Object(map) => match map.get("prompt") {
            Some(Value::String(text)) => Ok(text.clone()),
            Some(other) => serde_json::to_string(other).map_err(|err| {
                DispatchError::CliInvocationFailed(format!("serialize prompt: {err}"))
            }),
            None => serde_json::to_string(input).map_err(|err| {
                DispatchError::CliInvocationFailed(format!("serialize prompt: {err}"))
            }),
        },
        Value::String(text) => Ok(text.clone()),
        Value::Null => Ok(String::new()),
        other => serde_json::to_string(other)
            .map_err(|err| DispatchError::CliInvocationFailed(format!("serialize prompt: {err}"))),
    }
}

pub(in crate::activity_job) fn task_id_from_input(input: &Value) -> Option<&str> {
    fn non_empty(value: &str) -> Option<&str> {
        if value.is_empty() { None } else { Some(value) }
    }

    input
        .get("task_id")
        .and_then(Value::as_str)
        .and_then(non_empty)
        .or_else(|| {
            input
                .get("task")
                .and_then(|task| task.get("id"))
                .and_then(Value::as_str)
                .and_then(non_empty)
        })
        .or_else(|| {
            // A bundle does not identify the activity's owner by order.
            let items = input.get("task_ids")?.as_array()?;
            if items.len() == 1 {
                items.first()?.as_str().and_then(non_empty)
            } else {
                None
            }
        })
}

pub(in crate::activity_job) fn task_ids_from_input(input: &Value) -> Vec<String> {
    if let Some(task_id) = input
        .get("task_id")
        .and_then(Value::as_str)
        .filter(|task_id| !task_id.is_empty())
    {
        return vec![task_id.to_string()];
    }
    if let Some(task_id) = input
        .get("task")
        .and_then(|task| task.get("id"))
        .and_then(Value::as_str)
        .filter(|task_id| !task_id.is_empty())
    {
        return vec![task_id.to_string()];
    }

    let values = input
        .get("task_ids")
        .and_then(Value::as_array)
        .filter(|values| !values.is_empty())
        .map(Vec::as_slice)
        .or_else(|| {
            input
                .get("candidates")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
        })
        .unwrap_or_default();
    let mut seen = std::collections::BTreeSet::new();
    values
        .iter()
        .filter_map(|value| {
            value
                .as_str()
                .or_else(|| value.get("task_id").and_then(Value::as_str))
        })
        .filter(|task_id| !task_id.is_empty())
        .filter(|task_id| seen.insert((*task_id).to_string()))
        .map(str::to_string)
        .collect()
}

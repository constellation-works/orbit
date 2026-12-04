//! Translation of `OrbitError` values into structured MCP tool error payloads.
//! Imports `name_map`, `orbit-common`, `rmcp`, and `serde_json` only.

use orbit_common::{McpErrorSurface, OrbitError};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};

use crate::name_map::{CallLiterals, advertise_tool_names_for_call};

/// Map an [`OrbitError`] into a structured MCP error result.
pub(crate) fn tool_error_result(err: &OrbitError) -> CallToolResult {
    CallToolResult::structured_error(error_payload_for_surface(
        err,
        McpErrorSurface::default(),
        &[],
        CallLiterals::default(),
    ))
}

/// Render recovery hints against the tools this session advertises and can execute.
///
/// `canonical_names` are the session's canonical tool names; any of them the
/// message mentions is rewritten to the name `tools/list` advertises, except
/// where the message quotes the caller's own input back (`call`).
pub(crate) fn tool_error_result_for_surface(
    err: &OrbitError,
    surface: McpErrorSurface,
    canonical_names: &[&str],
    call: CallLiterals<'_>,
) -> CallToolResult {
    let mut payload = error_payload_for_surface(err, surface, canonical_names, call);
    if let Some(message) = payload
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_owned)
    {
        let mut message = message;
        if !surface.task_show {
            for hint in [
                "`orbit_task_show` and `field: \"artifacts\"`",
                "`orbit_task_show` with `field: \"artifacts\"`",
            ] {
                message = message.replace(hint, "an operator to list available artifacts");
            }
        }
        if !surface.search
            && message.contains("; to read or list friction records, use `orbit_search`")
            && let Some((prefix, _)) = message.split_once("; to read or list friction records")
        {
            message = format!("{prefix}; ask an operator to read or list friction records");
        }
        payload["message"] = json!(message);
    }
    CallToolResult::structured_error(payload)
}

fn error_payload_for_surface(
    err: &OrbitError,
    surface: McpErrorSurface,
    canonical_names: &[&str],
    call: CallLiterals<'_>,
) -> Value {
    if let OrbitError::RemoteTool { payload, .. } = err {
        return payload.clone();
    }
    // One translation for every refusal: canonical dotted tool names become
    // the advertised names.
    let message = artifact_listing_remedy(&err.mcp_error_message_for_surface(surface), surface);
    let stored = advertise_tool_names_for_call(&message, canonical_names, call);
    let reader = orbit_common::source_repair_reader_text(&stored);
    let shown = reader
        .as_ref()
        .map(|text| text.line.as_str())
        .unwrap_or(stored.as_str());
    let mut fields = err.wire_details();
    fields.insert("code".into(), json!(err.wire_code()));
    fields.insert("message".into(), json!(shown));
    if let Some(text) = reader.filter(|text| text.line != text.detail) {
        fields.insert("detail".into(), json!(text.detail));
    }
    Value::Object(fields)
}

/// Rewrite the family refusal's listing remedy to this session's spelling
/// before name translation. The remedy is not a quote of caller input, so the
/// echo rule in [`advertise_tool_names_for_call`] must not be what decides it:
/// a sent `path` of the same name would otherwise keep the dotted tool.
///
/// The family appends the remedy once, at the very end of the refusal, and
/// only for a `list` or `read` action. Only that trailing hint is rewritten:
/// the same words inside a quoted caller value (a rejected `action`) are the
/// caller's text and stay as sent.
fn artifact_listing_remedy(message: &str, surface: McpErrorSurface) -> String {
    const REMEDY: &str = "`orbit.task.show` with `fields: [\"artifacts\"]`";
    const HINT: &str = "; to list task artifacts, use ";
    let Some(head) = message
        .strip_suffix(REMEDY)
        .and_then(|head| head.strip_suffix(HINT))
    else {
        return message.to_owned();
    };
    if surface.task_show {
        format!("{head}{HINT}`orbit_task_show` with `field: \"artifacts\"`")
    } else {
        format!("{head}; ask an operator to list task artifacts")
    }
}

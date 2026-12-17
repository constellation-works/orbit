//! How an `mcp` backend reads its server: the manifest-versus-`tools/list`
//! check and the mapping of a `tools/call` result onto the plugin envelope's
//! `output`.

use orbit_common::OrbitError;
use serde_json::Value;

use super::envelope::plugin_error;

/// One manifest tool as the server must advertise it.
#[derive(Debug, Clone, PartialEq)]
pub struct McpExpectedTool {
    pub verb: String,
    /// The manifest's resolved `input_schema`, when it declared one. A tool
    /// without one accepts whatever the server advertises.
    pub input_schema: Option<Value>,
}

/// The first disagreement between the manifest and the server's complete
/// (every page) `tools/list`, naming the tool: a manifest tool the server
/// lacks, a server tool the manifest never declared or served twice, or an
/// input schema that differs.
pub(super) fn manifest_mismatch(
    expected: &[McpExpectedTool],
    advertised: &[Value],
) -> Option<String> {
    for tool in expected {
        let Some(served) = advertised
            .iter()
            .find(|served| served["name"].as_str() == Some(tool.verb.as_str()))
        else {
            return Some(format!(
                "the manifest declares tool '{}' but the server does not serve it",
                tool.verb
            ));
        };
        if let Some(schema) = &tool.input_schema
            && served.get("inputSchema") != Some(schema)
        {
            return Some(format!(
                "tool '{}' has a different input schema on the server than in the manifest",
                tool.verb
            ));
        }
    }
    let mut names = std::collections::BTreeSet::new();
    for served in advertised {
        let name = served["name"].as_str().unwrap_or("<unnamed>");
        // Pages are concatenated, so a repeat on a later page would let one
        // schema be checked and another served.
        if !names.insert(name) {
            return Some(format!("the server serves tool '{name}' more than once"));
        }
        if !expected.iter().any(|tool| tool.verb == name) {
            return Some(format!(
                "the server serves tool '{name}' which the manifest does not declare"
            ));
        }
    }
    None
}

/// Map a `tools/call` result onto the envelope's `output`: an `isError`
/// result is the tool error, `structuredContent` is the output when present,
/// otherwise the single text content parsed as JSON, or the raw text.
pub(super) fn tool_result(tool_name: &str, response: &Value) -> Result<Value, OrbitError> {
    let result = &response["result"];
    let structured = result
        .get("structuredContent")
        .filter(|value| !value.is_null());
    let text = result["content"].as_array().and_then(|items| {
        let texts: Vec<&str> = items
            .iter()
            .filter(|item| item["type"] == "text")
            .filter_map(|item| item["text"].as_str())
            .collect();
        (texts.len() == 1).then(|| texts[0].to_string())
    });
    if result["isError"].as_bool().unwrap_or(false) {
        let text_error = text
            .as_deref()
            .and_then(|text| serde_json::from_str::<Value>(text).ok());
        if let Some(error) = structured
            .or(text_error.as_ref())
            .and_then(|value| plugin_error(tool_name, value))
        {
            return Err(error);
        }
        let message = structured
            .and_then(|value| value["message"].as_str().map(ToOwned::to_owned))
            .or(text)
            .unwrap_or_else(|| "the server reported an error without a message".to_string());
        return Err(OrbitError::Execution(format!(
            "plugin tool '{tool_name}' failed: {message}"
        )));
    }
    if let Some(structured) = structured {
        return Ok(structured.clone());
    }
    Ok(match text {
        Some(text) => serde_json::from_str(&text).unwrap_or(Value::String(text)),
        None => result["content"].clone(),
    })
}

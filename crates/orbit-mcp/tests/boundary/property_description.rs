//! The complete advertised builtin surface must not imply incomplete inputs.

use orbit_common::OrbitError;
use orbit_mcp::{McpHost, OrbitToolServer, canonical_mcp_tool_definitions};
use orbit_types::tool::{
    McpToolDefinition, McpToolScope, ToolParam, ToolSchema, ToolSessionContext,
};
use rmcp::ServiceExt;
use rmcp::model::{ClientConfig, Tool};
use serde_json::Value;
use std::sync::Arc;
use tokio::io::duplex;

struct Surface;

impl McpHost for Surface {
    fn list_mcp_tool_definitions(&self) -> Result<Vec<McpToolDefinition>, OrbitError> {
        Ok(canonical_mcp_tool_definitions().expect("definitions"))
    }

    fn call_tool(&self, _: &str, _: Value, _: ToolSessionContext) -> Result<Value, OrbitError> {
        unreachable!("read-only tools/list test")
    }
}

struct AbbreviationHost;

impl McpHost for AbbreviationHost {
    fn list_mcp_tool_definitions(&self) -> Result<Vec<McpToolDefinition>, OrbitError> {
        Ok(vec![McpToolDefinition::new(
            ToolSchema {
                name: "demo.abbreviations".to_string(),
                description: "Synthetic tool for e.g. property descriptions.".to_string(),
                parameters: vec![
                    string_param("digit_hint", "Min age (e.g. 90m, 36h, 3d)."),
                    string_param(
                        "backtick_hint",
                        "Per-kind status tokens (e.g. `task:open`).",
                    ),
                    string_param("uppercase_hint", "Start time (e.g. RFC 3339)."),
                    string_param("unbracketed_hint", "Status filter, e.g. `task:open`. More."),
                    string_param(
                        "multi_sentence",
                        "Window end (e.g. 24h). Extra details follow.",
                    ),
                    string_param("ie_hint", "Timeout (i.e. 30s). Extra details follow."),
                    string_param(
                        "literal_backtick_hint",
                        "Use ``foo`bar`` as the label. The complete validation details follow separately.",
                    ),
                ],
                builtin: false,
            },
            McpToolScope::Global,
        )])
    }

    fn call_tool(&self, _: &str, _: Value, _: ToolSessionContext) -> Result<Value, OrbitError> {
        unreachable!("read-only tools/list test")
    }
}

#[tokio::test]
async fn descriptions_cover_brackets_and_enum_lists() {
    let tools = list_advertised_tools(Arc::new(Surface)).await;
    for tool in &tools {
        let Some(properties) = tool
            .input_schema
            .get("properties")
            .and_then(Value::as_object)
        else {
            continue;
        };
        for (field, property) in properties {
            let Some(description) = property.get("description").and_then(Value::as_str) else {
                continue;
            };
            assert_ne!(
                description, "See `orbit tool show` for details.",
                "{}.{field}",
                tool.name
            );
            assert_ne!(
                description, "See the schema for accepted values.",
                "{}.{field}",
                tool.name
            );
            let mut stack = Vec::new();
            for ch in description.chars() {
                match ch {
                    '(' | '[' | '{' => stack.push(ch),
                    ')' | ']' | '}' => assert_eq!(
                        stack.pop(),
                        Some(match ch {
                            ')' => '(',
                            ']' => '[',
                            _ => '{',
                        }),
                        "{}.{field}: {description}",
                        tool.name
                    ),
                    _ => {}
                }
            }
            assert!(stack.is_empty(), "{}.{field}: {description}", tool.name);
            assert_ne!(description, "set_trigger.", "{}.{field}", tool.name);
            if let Some(values) = property
                .get("enum")
                .or_else(|| property.get("items").and_then(|items| items.get("enum")))
                .and_then(Value::as_array)
            {
                let words: Vec<_> = description
                    .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-')
                    .collect();
                let mentioned = values
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|value| words.contains(value))
                    .count();
                let window_default = matches!(
                    tool.name.as_ref(),
                    "orbit_agents_scorecard" | "orbit_agents_show"
                ) && field == "window";
                let listed_field = matches!(
                    (tool.name.as_ref(), field.as_str()),
                    ("orbit_resident_control", "action")
                        | ("orbit_notice_post", "kind")
                        | ("orbit_agents_ci_failures", "class")
                );
                assert!(
                    window_default
                        || mentioned == 0
                        || mentioned == values.len()
                        || (!listed_field && mentioned == 1),
                    "{}.{field}: {description}",
                    tool.name
                );
            }
            if matches!(
                tool.name.as_ref(),
                "orbit_agents_scorecard" | "orbit_agents_show" | "orbit_agents_ci_failures"
            ) && field == "until"
            {
                assert!(
                    description.contains("duration ago"),
                    "{}.{field}: {description}",
                    tool.name
                );
            }
            if matches!(
                tool.name.as_ref(),
                "orbit_agents_scorecard" | "orbit_agents_show"
            ) && field == "window"
            {
                assert!(
                    description.contains("until") && !description.contains("ending now"),
                    "{}.{field}: {description}",
                    tool.name
                );
            }
            if tool.name.as_ref() == "orbit_attention" && field == "older_than" {
                assert!(
                    description.contains("90m, 36h, 3d")
                        && description != "See `orbit tool show` for details.",
                    "{}.{field}: {description}",
                    tool.name
                );
            }
            if tool.name.as_ref() == "orbit_search" && field == "status" {
                assert!(
                    description.contains("`task:open`")
                        && description != "See `orbit tool show` for details.",
                    "{}.{field}: {description}",
                    tool.name
                );
            }
            if tool.name.as_ref() == "orbit_search"
                && (field == "workspaces" || field == "all_workspaces")
            {
                assert!(
                    description.contains("managed runs")
                        && description != "See `orbit tool show` for details.",
                    "{}.{field}: {description}",
                    tool.name
                );
            }
        }
    }
}

#[tokio::test]
async fn notice_fields_keep_informative_first_sentences() {
    let tools = list_advertised_tools(Arc::new(Surface)).await;
    let tool = tools
        .iter()
        .find(|tool| tool.name.as_ref() == "orbit_notice_post")
        .expect("notice post");
    let properties = tool.input_schema["properties"]
        .as_object()
        .expect("properties");
    for (field, expected) in [
        (
            "close_on_linked_done",
            "Close when `linked_task` finishes (default true).",
        ),
        (
            "kind",
            "warn (operator ask), incident, maintenance, or info.",
        ),
    ] {
        assert_eq!(properties[field]["description"].as_str(), Some(expected));
    }
}

/// A resident finds the post limits in the schema, not by failing: the title
/// length and each evidence entry's accepted types are advertised.
#[tokio::test]
async fn notice_post_schema_declares_title_limit_and_evidence_types() {
    let tools = list_advertised_tools(Arc::new(Surface)).await;
    let tool = tools
        .iter()
        .find(|tool| tool.name.as_ref() == "orbit_notice_post")
        .expect("notice post");
    let properties = &tool.input_schema["properties"];
    assert_eq!(properties["title"]["maxLength"], serde_json::json!(120));
    assert_eq!(properties["evidence"]["maxItems"], serde_json::json!(8));
    let entry = &properties["evidence"]["items"];
    assert_eq!(
        entry["properties"]["type"]["enum"],
        serde_json::json!([
            "task",
            "run",
            "friction",
            "pull_request",
            "decision",
            "url",
            "commit"
        ])
    );
    assert_eq!(entry["required"], serde_json::json!(["type", "value"]));
}

#[tokio::test]
async fn complete_first_sentence_is_not_replaced_by_generic_pointer() {
    let tools = list_advertised_tools(Arc::new(AbbreviationHost)).await;
    let tool = tools
        .iter()
        .find(|tool| tool.name.as_ref() == "demo_abbreviations")
        .expect("demo_abbreviations tool");
    let properties = tool
        .input_schema
        .get("properties")
        .and_then(Value::as_object)
        .expect("properties");
    let expected = [
        ("digit_hint", "Min age (e.g. 90m, 36h, 3d)."),
        (
            "backtick_hint",
            "Per-kind status tokens (e.g. `task:open`).",
        ),
        ("uppercase_hint", "Start time (e.g. RFC 3339)."),
        ("unbracketed_hint", "Status filter, e.g. `task:open`."),
        ("multi_sentence", "Window end (e.g. 24h)."),
        ("ie_hint", "Timeout (i.e. 30s)."),
        ("literal_backtick_hint", "Use ``foo`bar`` as the label."),
    ];
    for (field, want) in expected {
        let got = properties
            .get(field)
            .and_then(|property| property.get("description"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("missing description for {field}"));
        assert_ne!(got, "See `orbit tool show` for details.", "{field}: {got}");
        assert_eq!(got, want, "{field}");
    }
}

async fn list_advertised_tools(host: Arc<dyn McpHost>) -> Vec<Tool> {
    let server = OrbitToolServer::new(host);
    let (client_io, server_io) = duplex(1024 * 1024);
    let task = tokio::spawn(async move {
        server
            .serve(tokio::io::split(server_io))
            .await
            .expect("server")
            .waiting()
            .await
            .expect("wait");
    });
    let client = ClientConfig::default()
        .serve(tokio::io::split(client_io))
        .await
        .expect("client");
    let listed = client.peer().list_tools(None).await.expect("tools/list");
    client.cancel().await.expect("close");
    task.await.expect("server task");
    listed.tools
}

fn string_param(name: &str, description: &str) -> ToolParam {
    ToolParam {
        name: name.to_string(),
        description: description.to_string(),
        param_type: "string".to_string(),
        required: false,
        enum_values: Vec::new(),
    }
}

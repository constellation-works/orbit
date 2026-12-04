//! The complete advertised builtin surface must not imply incomplete inputs.

use orbit_common::OrbitError;
use orbit_mcp::{McpHost, OrbitToolServer, canonical_mcp_tool_definitions};
use orbit_types::tool::{McpToolDefinition, ToolSessionContext};
use rmcp::ServiceExt;
use rmcp::model::ClientConfig;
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

#[tokio::test]
async fn descriptions_cover_brackets_and_enum_lists() {
    let server = OrbitToolServer::new(Arc::new(Surface));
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
    for tool in &listed.tools {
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
        }
    }
    client.cancel().await.expect("close");
    task.await.expect("server task");
}

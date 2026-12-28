//! [ORB-21263] Role surfaces: each `orbit mcp serve --role` stays within its
//! recorded size budget, so a role's context cost cannot quietly grow, and
//! the always-on core stays limited to workspace discovery.

use orbit_mcp::{canonical_mcp_tool_definitions, mcp_surface_report};
use orbit_types::tool::{McpRole, McpToolRules, McpToolset, McpToolsetSelection};
use serde_json::Value;

const BUDGETS: &str = include_str!("mcp_role_budgets.json");

struct RefusingHost;

impl orbit_mcp::McpHost for RefusingHost {
    fn list_mcp_tool_definitions(
        &self,
    ) -> Result<Vec<orbit_types::tool::McpToolDefinition>, orbit_common::OrbitError> {
        let mut definitions = canonical_mcp_tool_definitions()
            .map_err(|error| orbit_common::OrbitError::InvalidInput(error.to_string()))?;
        let mut definition = orbit_types::tool::McpToolDefinition::new(
            orbit_types::tool::ToolSchema {
                name: "orbit.example.tool".into(),
                description: "Example".into(),
                parameters: vec![],
                builtin: false,
                additional_properties: None,
            },
            orbit_types::tool::McpToolScope::Global,
        );
        definition.rules.toolset = McpToolset::RunBound;
        definitions.push(definition);
        Ok(definitions)
    }

    fn serves_tool_call(&self, _: &str, _: Option<&str>) -> bool {
        false
    }

    fn call_tool(
        &self,
        _: &str,
        _: Value,
        _: orbit_types::tool::ToolSessionContext,
    ) -> Result<Value, orbit_common::OrbitError> {
        unreachable!()
    }
}

#[test]
fn role_surface_budget() {
    let budgets: Value = serde_json::from_str(BUDGETS).expect("role budgets JSON");
    let surfaces = McpRole::ALL
        .into_iter()
        .map(|role| (role.as_str(), McpToolsetSelection::for_role(role)))
        .chain([("default", McpToolsetSelection::default_only())]);
    let mut over = Vec::new();
    for (name, selection) in surfaces {
        let report = mcp_surface_report(&selection).expect("surface report");
        let budget = &budgets[name];
        let max_tools = budget["max_tools"].as_u64().expect("max_tools") as usize;
        let max_tokens = budget["max_approx_tokens"]
            .as_u64()
            .expect("max_approx_tokens") as usize;
        let tool_overage = report.tools.saturating_sub(max_tools);
        let token_overage = report.approx_tokens.saturating_sub(max_tokens);
        if tool_overage > 0 || token_overage > 0 {
            let tool_budget = if tool_overage > 0 {
                format!("over by {tool_overage}")
            } else {
                "within budget".to_owned()
            };
            let token_budget = if token_overage > 0 {
                format!("over by {token_overage}")
            } else {
                "within budget".to_owned()
            };
            over.push(format!(
                "{name}: {} tools (limit {max_tools}, {tool_budget}); ~{} tokens (limit {max_tokens}, {token_budget})",
                report.tools, report.approx_tokens,
            ));
        }
    }
    assert!(
        over.is_empty(),
        "MCP role surfaces exceed their budgets. Reduce the listed role's MCP tool set or update its reviewed limits in crates/orbit-mcp/tests/boundary/mcp_role_budgets.json:\n{}",
        over.join("\n")
    );
}

#[test]
fn always_on_core_is_workspace_discovery_only() {
    let core = canonical_mcp_tool_definitions()
        .expect("canonical definitions")
        .into_iter()
        .filter(|definition| definition.rules.toolset == McpToolset::Core)
        .map(|definition| definition.schema.name)
        .collect::<Vec<_>>();
    assert_eq!(core, ["orbit.workspace.list"]);
}

#[test]
fn per_action_filter_respects_inner_host() {
    let selection = McpToolsetSelection::all();
    let definitions = canonical_mcp_tool_definitions().expect("definitions");
    let definition = definitions
        .iter()
        .find(|definition| {
            !definition.rules.action_toolsets.is_empty()
                && selection.enables_definition(&definition.rules, &definition.schema.name)
        })
        .expect("family");
    let action = definition
        .rules
        .action_toolsets
        .iter()
        .find(|(action, _)| {
            selection.enables_call(&definition.rules, &definition.schema.name, Some(action))
        })
        .expect("enabled action");
    let host = orbit_mcp::with_mcp_toolsets(std::sync::Arc::new(RefusingHost), selection);
    assert!(!host.serves_tool_call(&definition.schema.name, Some(&action.0)));
}

/// Family dispatch trims `action` before resolving it, so the per-action
/// toolset filter must trim too: a padded action resolves to its own
/// toolset (never the family's first), and an explicit `family:action`
/// grant admits the padded spelling.
#[test]
fn padded_action_resolves_to_its_trimmed_toolset_and_grant() {
    let artifact_rules = McpToolRules {
        toolset: McpToolset::TasksRead,
        action_toolsets: vec![
            ("get".to_string(), McpToolset::TasksRead),
            ("put".to_string(), McpToolset::TasksWrite),
        ],
        ..Default::default()
    };
    assert_eq!(
        artifact_rules.toolset_for_action(Some(" put ")),
        McpToolset::TasksWrite
    );
    assert_eq!(
        artifact_rules.toolset_for_action(Some(" get ")),
        McpToolset::TasksRead
    );
    assert_eq!(
        artifact_rules.toolset_for_action(None),
        McpToolset::TasksRead
    );

    let reader = McpToolsetSelection::for_role(McpRole::Reader);
    assert!(!reader.enables_call(&artifact_rules, "orbit.task.artifact", Some(" put ")));
    assert!(reader.enables_call(&artifact_rules, "orbit.task.artifact", Some(" get ")));

    let run_rules = McpToolRules {
        toolset: McpToolset::Runs,
        action_toolsets: vec![
            ("list".to_string(), McpToolset::Runs),
            ("resume".to_string(), McpToolset::Dispatch),
        ],
        ..Default::default()
    };
    // Only the action's own toolset enabled: the padded action is admitted
    // by that toolset, not refused under the family's first (`runs`).
    let dispatch = McpToolsetSelection::default_only()
        .with_names(["dispatch"])
        .expect("dispatch selection");
    assert!(dispatch.enables_call(&run_rules, "orbit.run", Some(" resume ")));
    // An explicit grant names the trimmed action.
    let granted = McpToolsetSelection::default_only()
        .with_names(["tool:orbit.run:resume"])
        .expect("grant selection");
    assert!(granted.enables_call(&run_rules, "orbit.run", Some(" resume ")));
}

#[test]
fn run_bound_refusal_uses_advertised_name_in_prose() {
    let tool = "orbit.example.tool";
    let host = orbit_mcp::with_mcp_toolsets(
        std::sync::Arc::new(RefusingHost),
        McpToolsetSelection::default_only(),
    );
    let error = host
        .call_tool(tool, serde_json::json!({}), Default::default())
        .expect_err("refused");
    let orbit_common::OrbitError::RemoteTool {
        message, payload, ..
    } = error
    else {
        panic!("remote refusal");
    };
    assert!(message.contains(&orbit_types::tool::mcp_advertised_tool_name(tool)));
    assert!(!message.contains(tool));
    assert_eq!(payload["tool"], tool);
}

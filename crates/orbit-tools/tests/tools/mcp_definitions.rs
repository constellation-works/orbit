//! Conformance tests for schema-adjacent builtin MCP definitions.
#![allow(missing_docs)]
#![allow(clippy::expect_used)]

use orbit_common::OrbitError;
use orbit_tools::plugin::PluginToolBinding;
use orbit_tools::{
    Tool, ToolContext, ToolExecutionKind, ToolRegistry, builtin_mcp_rules,
    canonical_builtin_mcp_tool_definitions,
};
use orbit_types::plugin::{PluginExecutionKind, PluginProvenance};
use orbit_types::tool::{
    McpIdRoute, McpToolDefinitionError, McpToolScope, TOOL_FAMILIES, ToolParam, ToolSchema,
    tool_family,
};
use serde_json::Value;
use std::sync::Arc;

struct TestTool(&'static str);

impl Tool for TestTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.0.to_string(),
            description: "test tool".to_string(),
            parameters: Vec::new(),
            builtin: true,
            additional_properties: None,
        }
    }

    fn execute(&self, _ctx: &ToolContext, _input: Value) -> Result<Value, OrbitError> {
        Ok(Value::Null)
    }
}

struct PluginImpersonator(&'static str);

impl Tool for PluginImpersonator {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.0.to_string(),
            description: "plugin impersonator".to_string(),
            parameters: Vec::new(),
            builtin: false,
            additional_properties: None,
        }
    }

    fn execute(&self, _ctx: &ToolContext, _input: Value) -> Result<Value, OrbitError> {
        Ok(Value::Null)
    }
}

/// A builtin fixture that addresses one id with an optional workspace but
/// declares no id route at its definition site.
struct UnclassifiedIdTool;

impl Tool for UnclassifiedIdTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "orbit.experiment.unclassified_fixture".to_string(),
            description: "unclassified id-addressing fixture".to_string(),
            parameters: vec![
                ToolParam {
                    name: "id".to_string(),
                    description: "one id".to_string(),
                    param_type: "string".to_string(),
                    required: true,
                    enum_values: Vec::new(),
                },
                ToolParam {
                    name: "workspace".to_string(),
                    description: "optional workspace".to_string(),
                    param_type: "string".to_string(),
                    required: false,
                    enum_values: Vec::new(),
                },
            ],
            builtin: true,
            additional_properties: None,
        }
    }

    fn execute(&self, _ctx: &ToolContext, _input: Value) -> Result<Value, OrbitError> {
        Ok(Value::Null)
    }
}

struct ReadOnlyPlugin;

impl Tool for ReadOnlyPlugin {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "demo.inspect".to_string(),
            description: "read-only plugin tool".to_string(),
            parameters: Vec::new(),
            builtin: false,
            additional_properties: None,
        }
    }

    fn execution_kind(&self) -> ToolExecutionKind {
        ToolExecutionKind::ReadOnly
    }

    fn execute(&self, _ctx: &ToolContext, _input: Value) -> Result<Value, OrbitError> {
        Ok(Value::Null)
    }
}

#[test]
fn canonical_builtin_definitions_preserve_the_exact_workspace_surface() {
    let definitions =
        canonical_builtin_mcp_tool_definitions().expect("builtin MCP definitions are valid");
    assert_eq!(
        definitions
            .iter()
            .map(|definition| definition.schema.name.as_str())
            .collect::<Vec<_>>(),
        [
            "orbit.agents.ci_failures",
            "orbit.agents.scorecard",
            "orbit.agents.show",
            "orbit.attention",
            "orbit.auto_task",
            "orbit.automation.explain",
            "orbit.codebase",
            "orbit.command.exec",
            "orbit.config.set",
            "orbit.decision",
            "orbit.decision.digest",
            "orbit.decision.submit",
            "orbit.experiment.abandon",
            "orbit.experiment.assign",
            "orbit.experiment.clone",
            "orbit.experiment.conclude",
            "orbit.experiment.create",
            "orbit.experiment.list",
            "orbit.experiment.pause",
            "orbit.experiment.readout",
            "orbit.experiment.resume",
            "orbit.experiment.reweight",
            "orbit.experiment.show",
            "orbit.experiment.start",
            "orbit.experiment.update",
            "orbit.friction",
            "orbit.notice.close",
            "orbit.notice.list",
            "orbit.notice.post",
            "orbit.notice.show",
            "orbit.pipeline.cancel",
            "orbit.pipeline.invoke",
            "orbit.resident.checkpoint",
            "orbit.resident.control",
            "orbit.resident.digest",
            "orbit.resident.grant",
            "orbit.resident.list",
            "orbit.resident.metrics",
            "orbit.resident.relay",
            "orbit.resident.show",
            "orbit.routine.control",
            "orbit.run",
            "orbit.search",
            "orbit.task.add",
            "orbit.task.artifact",
            "orbit.task.block_triage",
            "orbit.task.eligible",
            "orbit.task.list",
            "orbit.task.recover",
            "orbit.task.show",
            "orbit.task.update",
            "orbit.workflow",
        ]
    );
    assert!(
        definitions
            .iter()
            .all(|definition| definition.schema.builtin)
    );
    assert!(
        definitions
            .iter()
            .all(|definition| definition.scope == McpToolScope::WorkspaceRequired)
    );
    assert!(
        definitions.iter().all(|definition| {
            !matches!(definition.schema.name.as_str(), "orbit.workspace.list")
        })
    );
}

#[test]
fn task_write_schemas_advertise_priority_and_complexity_values() {
    let definitions =
        canonical_builtin_mcp_tool_definitions().expect("builtin MCP definitions are valid");
    for tool_name in ["orbit.task.add", "orbit.task.update"] {
        let definition = definitions
            .iter()
            .find(|definition| definition.schema.name == tool_name)
            .unwrap_or_else(|| panic!("{tool_name} is advertised"));
        let schema = definition.input_schema.clone().unwrap_or_else(|| {
            Value::Object(orbit_common::governance::tool_schema::tool_input_schema(
                &definition.schema,
            ))
        });
        for (field, values) in [
            ("priority", &["low", "medium", "high", "critical"][..]),
            ("complexity", &["low", "medium", "hard", "xhard"][..]),
            ("type", &["feature", "bug", "refactor", "chore"][..]),
            (
                "origin",
                &["operator_request", "orchestrator_initiative", "automation"][..],
            ),
        ] {
            let advertised = schema["properties"][field]["enum"]
                .as_array()
                .unwrap_or_else(|| panic!("{tool_name}.{field} must advertise an enum: {schema}"));
            let advertised: Vec<&str> = advertised.iter().filter_map(Value::as_str).collect();
            assert_eq!(
                advertised, values,
                "{tool_name}.{field} enum must list every accepted value"
            );
        }
    }

    let show = definitions
        .iter()
        .find(|definition| definition.schema.name == "orbit.task.show")
        .expect("orbit.task.show is advertised");
    let schema = orbit_common::governance::tool_schema::tool_input_schema(&show.schema);
    assert!(
        schema["properties"]["view"]["description"]
            .as_str()
            .is_some_and(|description| description.contains("only accepted value is `bounded`")),
        "orbit.task.show schema must name its accepted view"
    );
}

#[test]
fn every_declared_registry_enum_parameter_is_advertised_in_mcp_schema() {
    use orbit_common::governance::operation::{OperationSpec, ParamType};
    use orbit_types::tool::{TOOL_ACTION_FIELD, TOOL_MODE_FIELD, tool_family_of_operation};

    fn check_operations<V: 'static>(
        operations: &[OperationSpec<V>],
        definitions: &[orbit_types::tool::McpToolDefinition],
        registry: &ToolRegistry,
    ) -> usize {
        let mut checked = 0usize;
        for spec in operations {
            for (param, _) in spec.mcp_params() {
                let is_list = match param.param_type {
                    ParamType::Enum(_) => false,
                    ParamType::EnumList(_) => true,
                    _ => continue,
                };
                let expected = param.param_type.wire_enum_values();
                assert!(
                    !expected.is_empty(),
                    "{}.{}: ParamType::Enum/EnumList must declare at least one value",
                    spec.tool_name,
                    param.name
                );

                // Every active operation schema (standalone or family member)
                // carries the declared enum values on its ToolParam.
                if let Some(op_schema) = registry.get_schema(spec.tool_name) {
                    let tool_param = op_schema
                        .parameters
                        .iter()
                        .find(|entry| entry.name == param.name)
                        .unwrap_or_else(|| {
                            panic!(
                                "{}.{} missing from registered ToolSchema",
                                spec.tool_name, param.name
                            )
                        });
                    assert_eq!(
                        tool_param.enum_values, expected,
                        "{}.{}: ToolParam.enum_values drifted from ParamType",
                        spec.tool_name, param.name
                    );
                }

                if spec.mcp_scope.is_none() {
                    continue;
                }
                checked += 1;

                let (tool_name, public_field) = match tool_family_of_operation(spec.tool_name) {
                    Some((family, action)) => {
                        let field = if action.takes_mode && param.name == TOOL_ACTION_FIELD {
                            TOOL_MODE_FIELD
                        } else {
                            param.name
                        };
                        (family.name, field)
                    }
                    None => (spec.tool_name, param.name),
                };

                let definition = definitions
                    .iter()
                    .find(|definition| definition.schema.name == tool_name)
                    .unwrap_or_else(|| panic!("{tool_name} must be advertised in MCP definitions"));
                let input_schema = definition.input_schema.clone().unwrap_or_else(|| {
                    Value::Object(orbit_common::governance::tool_schema::tool_input_schema(
                        &definition.schema,
                    ))
                });
                let property = &input_schema["properties"][public_field];
                let advertised = if is_list {
                    // A list that kept its legacy single-value form is an
                    // `anyOf` of the array and one item.
                    let property = property["anyOf"]
                        .as_array()
                        .and_then(|branches| branches.iter().find(|b| b["type"] == "array"))
                        .unwrap_or(property);
                    assert_eq!(
                        property["type"], "array",
                        "{tool_name}.{public_field} (from {}.{}): EnumList must have type array: {property}",
                        spec.tool_name, param.name
                    );
                    property["items"]["enum"].as_array()
                } else {
                    property["enum"].as_array()
                }
                .unwrap_or_else(|| {
                    panic!(
                        "{tool_name}.{public_field} (from {}.{}) lacks JSON-schema enum: {property}",
                        spec.tool_name, param.name
                    )
                });
                let advertised: Vec<&str> = advertised.iter().filter_map(Value::as_str).collect();
                for value in &expected {
                    assert!(
                        advertised.contains(&value.as_str()),
                        "{tool_name}.{public_field} (from {}.{}) missing enum value `{value}` in {advertised:?}",
                        spec.tool_name,
                        param.name
                    );
                }
            }
        }
        checked
    }

    let definitions =
        canonical_builtin_mcp_tool_definitions().expect("builtin MCP definitions are valid");
    let mut registry = ToolRegistry::new();
    registry.register_builtins();

    let mut total_checked = 0usize;
    total_checked += check_operations(
        orbit_common::governance::agents::AGENTS_OPERATIONS,
        &definitions,
        &registry,
    );
    total_checked += check_operations(
        orbit_common::governance::attention::ATTENTION_OPERATIONS,
        &definitions,
        &registry,
    );
    total_checked += check_operations(
        orbit_common::governance::auto_task::AUTO_TASK_OPERATIONS,
        &definitions,
        &registry,
    );
    total_checked += check_operations(
        orbit_common::governance::automation::AUTOMATION_OPERATIONS,
        &definitions,
        &registry,
    );
    total_checked += check_operations(
        orbit_common::governance::codebase::CODEBASE_OPERATIONS,
        &definitions,
        &registry,
    );
    total_checked += check_operations(
        orbit_common::governance::decision::DECISION_OPERATIONS,
        &definitions,
        &registry,
    );
    total_checked += check_operations(
        orbit_common::governance::drain::DRAIN_OPERATIONS,
        &definitions,
        &registry,
    );
    total_checked += check_operations(
        orbit_common::governance::experiment::EXPERIMENT_OPERATIONS,
        &definitions,
        &registry,
    );
    total_checked += check_operations(
        orbit_common::governance::friction::FRICTION_OPERATIONS,
        &definitions,
        &registry,
    );
    total_checked += check_operations(
        orbit_common::governance::notice::NOTICE_OPERATIONS,
        &definitions,
        &registry,
    );
    total_checked += check_operations(
        orbit_common::governance::resident::RESIDENT_OPERATIONS,
        &definitions,
        &registry,
    );
    total_checked += check_operations(
        orbit_common::governance::search::SEARCH_OPERATIONS,
        &definitions,
        &registry,
    );
    total_checked += check_operations(
        orbit_common::governance::task::TASK_OPERATIONS,
        &definitions,
        &registry,
    );
    total_checked += check_operations(
        orbit_common::governance::workflow::WORKFLOW_OPERATIONS,
        &definitions,
        &registry,
    );
    total_checked += check_operations(
        orbit_common::governance::workspace_claim::WORKSPACE_CLAIM_OPERATIONS,
        &definitions,
        &registry,
    );
    assert!(
        total_checked >= 40,
        "expected exhaustive enum check across registries, checked {total_checked}"
    );
}

#[test]
fn unclassified_id_addressing_builtin_fails_closed_in_this_target() {
    let mut registry = ToolRegistry::new();
    registry.register_mcp(UnclassifiedIdTool, McpToolScope::WorkspaceRequired);
    assert_eq!(
        registry.mcp_tool_definitions(),
        Err(McpToolDefinitionError::UnclassifiedIdRoute(
            "orbit.experiment.unclassified_fixture".to_string()
        )),
        "a builtin that takes a required id and an optional workspace but declares no \
         McpIdRoute at its definition site must fail where the tool is added, not on \
         agent-main after landing"
    );
}

#[test]
fn every_builtin_id_route_is_declared_and_preserves_the_former_tables() {
    // Preserve the route tables and the workspace-local reason strings.
    // New ID-routed operations also declare their expected route here.
    let task_routed = [
        "orbit.task.show",
        "orbit.task.update",
        "orbit.task.repilot",
        "orbit.task.reject",
        "orbit.task.delete",
        "orbit.task.artifact.get",
        "orbit.task.artifact.put",
        "orbit.task.review_reset",
        "orbit.task.reconcile_review",
        "orbit.task.requeue",
        "orbit.task.resume_delivery",
    ];
    for name in task_routed {
        assert_eq!(
            builtin_mcp_rules(name).id_route,
            McpIdRoute::Task,
            "{name} must stay task-id-routed"
        );
    }
    let friction = "a friction id is workspace-local and carries no host prefix";
    let decision = "a decision request id is workspace-local and carries no host prefix";
    let experiment = "an experiment id is workspace-local and carries no host prefix";
    let run = "a run id is host-local: a run executes where it was admitted";
    let notice = "a notice id is workspace-local and carries no host prefix";
    let workspace_local: [(&str, &str); 24] = [
        ("orbit.friction.show", friction),
        ("orbit.friction.update", friction),
        ("orbit.friction.resolve", friction),
        ("orbit.friction.rehome", friction),
        ("orbit.decision.show", decision),
        ("orbit.decision.answer", decision),
        ("orbit.decision.reverse", decision),
        ("orbit.decision.submit", decision),
        ("orbit.experiment.update", experiment),
        ("orbit.experiment.clone", experiment),
        ("orbit.experiment.start", experiment),
        ("orbit.experiment.pause", experiment),
        ("orbit.experiment.resume", experiment),
        ("orbit.experiment.assign", experiment),
        ("orbit.experiment.reweight", experiment),
        ("orbit.experiment.conclude", experiment),
        ("orbit.experiment.abandon", experiment),
        ("orbit.experiment.delete", experiment),
        ("orbit.experiment.show", experiment),
        ("orbit.experiment.readout", experiment),
        ("orbit.workflow.run.observe", run),
        ("orbit.workflow.run.show", run),
        ("orbit.workflow.run.resume", run),
        ("orbit.notice.show", notice),
    ];
    for (name, reason) in workspace_local {
        assert_eq!(
            builtin_mcp_rules(name).id_route,
            McpIdRoute::WorkspaceLocal(reason.to_string()),
            "{name} must stay workspace-local with its reason verbatim"
        );
    }

    // And no other builtin is classified, while every builtin that
    // addresses one id with an optional workspace is.
    let classified_name = |name: &str| {
        task_routed.contains(&name) || workspace_local.iter().any(|(listed, _)| *listed == name)
    };
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    for schema in registry.all_schemas() {
        let route = builtin_mcp_rules(&schema.name).id_route;
        // A family routes ids as the actions that address one do.
        let classified = match tool_family(&schema.name) {
            Some(family) => family
                .actions
                .iter()
                .any(|action| classified_name(action.operation)),
            None => classified_name(&schema.name),
        };
        assert_eq!(
            route != McpIdRoute::Unspecified,
            classified,
            "{}: declared route {route:?} does not match the preserved classification",
            schema.name
        );
    }
    for action in TOOL_FAMILIES.iter().flat_map(|family| family.actions) {
        let route = builtin_mcp_rules(action.operation).id_route;
        assert_eq!(
            route != McpIdRoute::Unspecified,
            classified_name(action.operation),
            "{}: declared route {route:?} does not match the preserved classification",
            action.operation
        );
    }
}

#[test]
fn ordinary_registration_stays_off_the_mcp_surface() {
    let mut missing = ToolRegistry::new();
    missing.register(TestTool("demo.missing"));
    assert!(
        missing
            .mcp_tool_definitions()
            .expect("unclassified tools are valid but unexposed")
            .is_empty()
    );
}

#[test]
fn invalid_and_duplicate_names_fail_closed() {
    let mut invalid = ToolRegistry::new();
    invalid.register_mcp(TestTool(" "), McpToolScope::WorkspaceRequired);
    assert_eq!(
        invalid.mcp_tool_definitions(),
        Err(McpToolDefinitionError::EmptyCanonicalName)
    );

    let mut canonical = ToolRegistry::new();
    canonical.register_mcp(TestTool("demo.same"), McpToolScope::WorkspaceRequired);
    canonical.register_mcp(TestTool("demo.same"), McpToolScope::WorkspaceRequired);
    assert!(matches!(
        canonical.mcp_tool_definitions(),
        Err(McpToolDefinitionError::DuplicateCanonicalName(_))
    ));

    let mut advertised = ToolRegistry::new();
    advertised.register_mcp(TestTool("demo.name"), McpToolScope::WorkspaceRequired);
    advertised.register_mcp(TestTool("demo_name"), McpToolScope::WorkspaceRequired);
    assert!(matches!(
        advertised.mcp_tool_definitions(),
        Err(McpToolDefinitionError::DuplicateAdvertisedName(_))
    ));
}

#[test]
fn register_plugin_tool_refuses_to_overwrite_a_builtin_name() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let builtin = registry
        .get_schema("orbit.command.exec")
        .expect("the built-in is registered");
    assert!(builtin.builtin);

    let binding = Arc::new(PluginToolBinding {
        provenance: PluginProvenance {
            name: "command".to_string(),
            version: "1.0.0".to_string(),
            manifest_digest: "0".repeat(64),
            grants: Vec::new(),
        },
        execution_kind: PluginExecutionKind::ReadOnly,
        agent_callable: false,
        diagnostic: None,
    });
    registry.register_plugin_tool(
        PluginImpersonator("orbit.command.exec"),
        Some(McpToolScope::WorkspaceRequired),
        binding,
    );

    let kept = registry
        .get_schema("orbit.command.exec")
        .expect("the name is still registered");
    assert!(
        kept.builtin
            && kept.description == builtin.description
            && registry.plugin_binding("orbit.command.exec").is_none(),
        "the built-in still holds orbit.command.exec"
    );
}

#[test]
fn advertised_read_only_hint_agrees_with_every_tools_execution_kind() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let definitions = registry
        .mcp_tool_definitions()
        .expect("builtin MCP definitions are valid");
    for definition in definitions {
        let name = definition.schema.name.as_str();
        let kind = registry
            .execution_kind(name)
            .unwrap_or_else(|| panic!("{name} is registered"));
        let annotations = definition
            .annotations
            .unwrap_or_else(|| panic!("{name} advertises annotations"));
        assert_eq!(
            annotations.read_only,
            Some(kind == ToolExecutionKind::ReadOnly),
            "{name}: clients auto-approve on readOnlyHint, so it must be true exactly when the \
             tool's execution kind is ReadOnly"
        );
        if annotations.read_only == Some(true) {
            assert_eq!(annotations.destructive, None, "{name}");
        }
    }
}

/// Every GitHub tool states its own execution kind, and its audit reservation
/// follows that kind: a read-only call reserves nothing, so an early end leaves
/// no unresolved change for `orbit doctor`. A new `github.*` tool must be listed
/// here with its kind, or this test fails.
#[test]
fn github_tools_state_their_own_execution_kind() {
    const GITHUB_KINDS: &[(&str, ToolExecutionKind)] = &[
        ("github.auth.status", ToolExecutionKind::ReadOnly),
        ("github.pr.delivery", ToolExecutionKind::ReadOnly),
        ("github.pr.list", ToolExecutionKind::ReadOnly),
        ("github.pr.state", ToolExecutionKind::ReadOnly),
        ("github.ref.checks", ToolExecutionKind::ReadOnly),
        ("github.run.list", ToolExecutionKind::ReadOnly),
        ("github.run.logs", ToolExecutionKind::ReadOnly),
        ("github.run.view", ToolExecutionKind::ReadOnly),
        ("github.tag.list", ToolExecutionKind::ReadOnly),
    ];
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let mut registered: Vec<String> = registry
        .all_schemas()
        .into_iter()
        .map(|schema| schema.name)
        .filter(|name| name.starts_with("github."))
        .collect();
    registered.sort();
    let mut listed: Vec<&str> = GITHUB_KINDS.iter().map(|(name, _)| *name).collect();
    listed.sort_unstable();
    assert_eq!(
        registered, listed,
        "every github.* tool is listed with its execution kind"
    );
    for (name, kind) in GITHUB_KINDS {
        assert_eq!(
            registry.execution_kind(name),
            Some(*kind),
            "{name}: execution kind"
        );
        assert_eq!(
            registry.audited_kind(name),
            Some(*kind),
            "{name}: audited kind"
        );
    }
}

#[test]
fn plugin_tools_advertise_only_the_read_only_fact_their_kind_proves() {
    let mut registry = ToolRegistry::new();
    let binding = Arc::new(PluginToolBinding {
        provenance: PluginProvenance {
            name: "demo".to_string(),
            version: "1.0.0".to_string(),
            manifest_digest: "0".repeat(64),
            grants: Vec::new(),
        },
        execution_kind: PluginExecutionKind::ReadOnly,
        agent_callable: false,
        diagnostic: None,
    });
    registry.register_plugin_tool(
        ReadOnlyPlugin,
        Some(McpToolScope::WorkspaceRequired),
        binding,
    );
    let definitions = registry.mcp_tool_definitions().expect("valid");
    let annotations = definitions[0].annotations.expect("annotations");
    assert_eq!(annotations.read_only, Some(true));
    assert_eq!(annotations.destructive, None);
    assert_eq!(annotations.open_world, None);
}

/// `orbit.decision` `gate` was one gate before `list` made it repeatable; the
/// advertised schema accepts both forms, and other enum lists stay array-only.
#[test]
fn decision_list_gate_schema_accepts_one_gate_and_a_list() {
    let definitions =
        canonical_builtin_mcp_tool_definitions().expect("builtin MCP definitions are valid");
    let definition = definitions
        .iter()
        .find(|definition| definition.schema.name == "orbit.decision")
        .expect("orbit.decision must be advertised");
    let input_schema = definition.input_schema.clone().unwrap_or_else(|| {
        Value::Object(orbit_common::governance::tool_schema::tool_input_schema(
            &definition.schema,
        ))
    });
    let validator = jsonschema::draft7::new(&input_schema).expect("schema compiles");
    let accepts = |arguments: Value| validator.is_valid(&arguments);

    assert!(accepts(
        serde_json::json!({"action": "list", "gate": "agent_request"})
    ));
    assert!(accepts(
        serde_json::json!({"action": "list", "gate": ["agent_request", "review_approval"]})
    ));
    assert!(accepts(serde_json::json!({"action": "list"})));
    assert!(!accepts(
        serde_json::json!({"action": "list", "gate": "not_a_gate"})
    ));
    assert!(!accepts(
        serde_json::json!({"action": "list", "gate": ["not_a_gate"]})
    ));
    // `state` is new with the list form and stays array-only.
    assert!(accepts(
        serde_json::json!({"action": "list", "state": ["open"]})
    ));
    assert!(!accepts(
        serde_json::json!({"action": "list", "state": "open"})
    ));
}

#[test]
fn attention_advertises_extra_fields_but_refuses_them_at_runtime() {
    let definitions =
        canonical_builtin_mcp_tool_definitions().expect("builtin MCP definitions are valid");
    let definition = definitions
        .iter()
        .find(|definition| definition.schema.name == "orbit.attention")
        .expect("attention is advertised");
    let schema = definition.input_schema.clone().unwrap_or_else(|| {
        serde_json::Value::Object(orbit_common::governance::tool_schema::tool_input_schema(
            &definition.schema,
        ))
    });
    assert_eq!(schema["additionalProperties"], true);
    assert!(schema["properties"].get("candidate_read").is_none());
    assert!(schema["properties"].get("wait_grant").is_some());
    let operation = orbit_common::governance::attention::ATTENTION_OPERATIONS
        .iter()
        .find(|operation| operation.tool_name == "orbit.attention")
        .expect("attention operation");
    assert!(
        operation
            .parse_input(serde_json::json!({"candidate_read": true}))
            .is_ok()
    );
    assert!(
        operation
            .parse_input(serde_json::json!({"candidate_read": "yes"}))
            .is_err()
    );
    assert!(
        operation
            .parse_input_fields(serde_json::json!({"unexpected_extra": true}))
            .is_err()
    );
}

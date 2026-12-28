#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

#[path = "../github_log_goldens/mod.rs"]
mod github_log_goldens;

use orbit_common::governance::floor::{COUNCIL_RELEASES, act_call_floor_reason};
use orbit_tools::{ToolContext, ToolExecutionKind, ToolRegistry};
use orbit_types::tool::tool_family;
use std::collections::BTreeSet;

const RETIRED_AGENT_TOOL_NAMES: &[&str] = &[
    "git.push",
    "github.pr.comment",
    "github.pr.comment.reply",
    "github.pr.comments",
    "github.pr.create",
    "github.pr.merge",
    "github.pr.review",
    "github.pr.review.comment",
    "github.pr.view",
    "orbit.adr.add",
    "orbit.adr.show",
    "orbit.adr.list",
    "orbit.adr.restore",
    "orbit.adr.update",
    "orbit.adr.supersede",
    "orbit.state.get",
    "orbit.state.set",
];

const INACTIVE_TOOL_NAMES: &[&str] = &[
    // Candidate inspection stays on the CLI surface.
    "orbit.auto_task.show",
    "orbit.task.locks",
    "orbit.task.locks.release",
    "orbit.task.locks.reserve",
    // ORB-10709: workspace claim, a coordination hold like the task locks.
    "orbit.workspace.claim.acquire",
    "orbit.workspace.claim.release",
    "orbit.workspace.claim.show",
    // Admin/destructive ops — CLI path retains them, agent MCP surface does
    // not expose them.
    "orbit.task.delete",
    "orbit.task.lint",
];

/// Every active write is the operator's to approve unless it is on the
/// council's list, so a new tool starts with the operator; and each name on
/// the list is such a write.
#[test]
fn every_active_write_is_the_operators_unless_the_councils_list_names_it() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let writes = registry
        .all_schemas()
        .into_iter()
        .flat_map(|schema| match tool_family(&schema.name) {
            Some(family) => family
                .actions
                .iter()
                .map(|action| action.operation.to_string())
                .collect(),
            None => vec![schema.name],
        })
        .filter(|operation| {
            registry.is_active(operation)
                && registry.execution_kind(operation) != Some(ToolExecutionKind::ReadOnly)
        })
        .collect::<BTreeSet<_>>();
    assert!(writes.len() > COUNCIL_RELEASES.len(), "{writes:?}");
    for operation in &writes {
        let reason = act_call_floor_reason(operation, &serde_json::json!({}));
        assert_eq!(
            reason.is_none(),
            COUNCIL_RELEASES.contains(&operation.as_str()),
            "{operation}: {reason:?}"
        );
    }
    for listed in COUNCIL_RELEASES {
        assert!(writes.contains(*listed), "{listed} is no active write");
    }
}

#[test]
fn registry_validated_task_tools_reject_unknown_and_mistyped_fields_at_dispatch() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    // A family checks its action's required fields, then its operation's
    // schema checks every field, so each operation is probed directly.
    let mut schemas = registry
        .all_schemas()
        .into_iter()
        .flat_map(|schema| match tool_family(&schema.name) {
            Some(family) => family
                .actions
                .iter()
                .filter_map(|action| registry.get_schema(action.operation))
                .collect(),
            None => vec![schema],
        })
        .collect::<Vec<_>>();
    schemas.sort_by(|left, right| left.name.cmp(&right.name));
    // Pull checks its type-derived fingerprint before its request shape in
    // Core; runtime/distributed_drain/admission.rs exercises that boundary.
    let tasks = schemas
        .iter()
        .filter(|schema| schema.name.starts_with("orbit.task.") && schema.name != "orbit.task.pull")
        .collect::<Vec<_>>();
    assert!(
        !tasks.is_empty(),
        "task tools must be discovered from the live registry"
    );
    for schema in tasks {
        let assert_rejected = |field: &str, input| {
            let error = registry
                .execute(&schema.name, &ToolContext::default(), input)
                .expect_err("invalid task arguments must fail before domain execution");
            assert!(
                matches!(error, orbit_common::OrbitError::InvalidInput(_))
                    && error.to_string().contains(field),
                "{} must reject field {field} at dispatch, got {error:?}",
                schema.name,
            );
        };
        assert_rejected("unknown_probe", serde_json::json!({"unknown_probe": true}));
        for parameter in &schema.parameters {
            let invalid = if matches!(parameter.param_type.as_str(), "boolean" | "bool") {
                serde_json::json!({"wrong_type": true})
            } else {
                serde_json::json!(false)
            };
            assert_rejected(
                &parameter.name,
                serde_json::json!({&parameter.name: invalid}),
            );
        }
    }
}

#[test]
fn registry_validated_task_tools_accept_declared_input_aliases() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let mut checked = 0;
    for spec in orbit_common::governance::task::TASK_OPERATIONS {
        for param in spec.wire_params().filter(|param| !param.aliases.is_empty()) {
            for alias in param.aliases {
                checked += 1;
                // A mistyped alias is reported under the canonical name: the
                // alias got past the unknown-field check and was type-checked.
                let wrong = if matches!(
                    param.param_type,
                    orbit_common::governance::operation::ParamType::Boolean
                        | orbit_common::governance::operation::ParamType::Switch
                ) {
                    serde_json::json!({ *alias: "not-a-boolean" })
                } else {
                    serde_json::json!({ *alias: false })
                };
                let error = registry
                    .execute(spec.tool_name, &ToolContext::default(), wrong)
                    .expect_err("a mistyped alias must be refused");
                let message = error.to_string();
                assert!(
                    message.contains(param.name) && !message.contains("unknown"),
                    "{} alias {alias}: {message}",
                    spec.tool_name
                );
            }
        }
    }
    assert!(checked > 0, "task operations declare input aliases");

    let error = registry
        .execute(
            "orbit.task.artifact.get",
            &ToolContext::default(),
            serde_json::json!({"id": "X", "artifact_path": "a.txt"}),
        )
        .expect_err("no task host is attached");
    assert!(
        !error.to_string().contains("unknown"),
        "an alias must not be refused as an unknown field: {error}"
    );
}

#[test]
fn task_add_retired_fields_keep_their_replacement_hints_at_dispatch() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let add = orbit_common::governance::task::TASK_OPERATIONS
        .iter()
        .find(|spec| spec.tool_name == "orbit.task.add")
        .expect("task add operation is declared");

    for retired in add.retired_fields {
        let mut input = serde_json::json!({"title": "task", "description": "description"});
        input
            .as_object_mut()
            .expect("input is an object")
            .insert(retired.name.to_string(), serde_json::Value::Null);
        let error = registry
            .execute("orbit.task.add", &ToolContext::default(), input)
            .expect_err("retired fields must be refused");
        let message = error.to_string();
        assert!(
            message.contains(retired.name) && message.contains(retired.replacement),
            "retired field {} must retain its declared replacement, got {message}",
            retired.name
        );
    }

    let error = registry
        .execute(
            "orbit.task.add",
            &ToolContext::default(),
            serde_json::json!({"title": "task", "description": "description", "titel": "task"}),
        )
        .expect_err("unknown fields must still be refused");
    let message = error.to_string();
    assert!(message.contains("unknown field 'titel'"), "{message}");
    assert!(message.contains("(did you mean 'title'?)"), "{message}");
}

#[test]
fn artifact_get_refuses_write_target_fields_and_names_the_inline_and_file_routes() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let with_field = |field: &str, value: serde_json::Value| {
        let mut input = serde_json::json!({"id": "X", "path": "a.txt"});
        input[field] = value;
        input
    };

    for field in [
        "out",
        "output",
        "output_path",
        "dest_path",
        "dest",
        "destination",
        "destination_path",
        "save_path",
        "target_path",
    ] {
        let error = registry
            .execute(
                "orbit.task.artifact.get",
                &ToolContext::default(),
                with_field(field, serde_json::json!("a.bin")),
            )
            .expect_err("a write-target field is refused");
        let message = error.to_string();
        assert!(
            message.contains(&format!("unknown field '{field}'")),
            "{field} must be refused as an unknown field, got {message}"
        );
        assert!(
            message.contains("returns the artifact inline")
                && message.contains("orbit task artifact get <id> <path> --out <file>"),
            "{field} must name the inline return and the CLI file route, got {message}"
        );
    }

    let error = registry
        .execute(
            "orbit.task.artifact",
            &ToolContext::default(),
            serde_json::json!({"action": "get", "id": "X", "path": "a.txt", "dest_path": "a.bin"}),
        )
        .expect_err("a write-target field is refused on the family route too");
    assert!(
        error.to_string().contains("--out <file>"),
        "the family route must carry the file route, got {error}"
    );

    let error = registry
        .execute(
            "orbit.task.artifact",
            &ToolContext::default(),
            serde_json::json!({
                "action": "get",
                "id": "X",
                "path": "a.txt",
                "destination_path": "a.bin"
            }),
        )
        .expect_err("destination_path is refused on the family route too");
    assert!(
        error.to_string().contains("--out <file>"),
        "the family route must carry the file route for destination_path, got {error}"
    );

    let error = registry
        .execute(
            "orbit.task.artifact.get",
            &ToolContext::default(),
            serde_json::json!({"id": "X", "path": "a.txt"}),
        )
        .expect_err("no task host is attached");
    assert!(
        !error.to_string().contains("unknown"),
        "valid {{id, path}} reads must not be refused as unknown fields: {error}"
    );

    // A near-miss of a retired write-target field is refused as unknown and is
    // not steered to the retired name: the refusal lists the accepted fields.
    let error = registry
        .execute(
            "orbit.task.artifact.get",
            &ToolContext::default(),
            with_field("destinatio", serde_json::json!("a.bin")),
        )
        .expect_err("a near-miss of a retired write-target field is refused");
    let message = error.to_string();
    assert!(
        message.contains("unknown field 'destinatio'. Valid values: id, path, workspace"),
        "{message}"
    );
    assert!(!message.contains("did you mean"), "{message}");

    let error = registry
        .execute(
            "orbit.task.artifact.get",
            &ToolContext::default(),
            with_field("foo", serde_json::json!(true)),
        )
        .expect_err("an unrelated unknown field is refused");
    let message = error.to_string();
    assert!(
        message.contains("unknown field 'foo'. Valid values: id, path, workspace"),
        "{message}"
    );
    assert!(!message.contains("--out"), "{message}");
}

/// A near-miss of a retired field is refused as unknown without being
/// suggested back, because a retired field is refused by name: a hint toward it
/// sends the caller to a dead end.
#[test]
fn near_misses_of_retired_fields_are_not_suggested_back() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();

    let error = registry
        .execute(
            "orbit.task.add",
            &ToolContext::default(),
            serde_json::json!({
                "title": "task",
                "description": "description",
                "agents": ["claude"]
            }),
        )
        .expect_err("a near-miss of a retired field is refused");
    let message = error.to_string();
    assert!(message.contains("unknown field 'agents'"), "{message}");
    assert!(!message.contains("'agent'"), "{message}");

    for spec in orbit_common::governance::task::TASK_OPERATIONS {
        for retired in spec.retired_fields {
            let near_miss = format!("{}s", retired.name);
            if let Some(suggestion) = spec.suggest_unknown_field(&near_miss) {
                assert!(
                    spec.retired_fields
                        .iter()
                        .all(|other| other.name != suggestion),
                    "{} suggests retired field '{suggestion}' for '{near_miss}'",
                    spec.tool_name,
                );
            }
        }
    }
}

#[test]
fn unused_tools_are_not_registered_in_public_surface() {
    let names = registered_tool_names();

    for removed in [
        "git.commit",
        "git.stage_paths",
        "github.pr.checkout",
        "github.pr.checks",
        "github.pr.close",
        "github.repo.view",
        "net.http",
        "orbit.session_log.append",
        "orbit.session_log.list",
        "orbit.session_log.resolve",
        "proc.which",
        "time.now",
        "time.sleep",
    ] {
        assert!(
            !names.contains(removed),
            "removed tool still registered: {removed}"
        );
    }

    // Constructed without dotted literals so a repo-wide grep for the
    // retired fs family stays clean after ORB-10828 / ORB-10833.
    for op in [
        "read", "delete", "copy", "create", "ls", "mkdir", "move", "patch", "write",
    ] {
        let removed = format!("fs.{op}");
        assert!(
            !names.contains(removed.as_str()),
            "removed tool still registered: {removed}"
        );
    }

    for removed in RETIRED_AGENT_TOOL_NAMES {
        assert!(
            !names.contains(*removed),
            "retired agent tool still registered: {removed}"
        );
    }

    assert!(
        names.iter().all(|name| !name.starts_with("orbit.adr.")),
        "retired orbit.adr tool family still registered"
    );

    let removed_prefix = "orbit.semantic.";
    for removed in [
        "related",
        "search",
        "install",
        "uninstall",
        "stats",
        "index",
    ] {
        let name = format!("{removed_prefix}{removed}");
        assert!(
            !names.contains(name.as_str()),
            "removed tool still registered: {name}"
        );
    }

    assert!(
        names.iter().all(|name| !name.starts_with("orbit.docs.")),
        "retired orbit.docs tool family still registered"
    );
}

#[test]
fn retired_agent_tools_are_absent_from_every_registry_surface_and_dispatch() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let all_names = registry
        .all_schemas()
        .into_iter()
        .map(|schema| schema.name)
        .collect::<BTreeSet<_>>();

    for retired in RETIRED_AGENT_TOOL_NAMES {
        assert!(
            !all_names.contains(*retired),
            "retired agent tool remains inspectable: {retired}"
        );
        let error = registry
            .execute(retired, &ToolContext::default(), serde_json::json!({}))
            .expect_err("retired agent tool dispatch must fail");
        assert!(
            matches!(
                &error,
                orbit_common::OrbitError::NotFound {
                    kind: orbit_common::NotFoundKind::Tool,
                    id,
                    ..
                } if id == retired
            ),
            "retired tool must be refused as an unknown tool: {retired}: {error}"
        );
    }
}

/// The read-only GitHub discovery surface a CI-remediation body depends on.
///
/// `github.pr.list` was retired with the write-side PR tools; it is back
/// deliberately, as a read-only listing, because a body that cannot enumerate
/// open pull-request heads cannot tell a current failure from a stale one.
/// `github.pr.state`, `github.tag.list` and `github.ref.checks` joined it so a
/// resident cycle can see a pull request, a tag or a branch's required checks
/// through the host's credential, and `github.pr.delivery` so a sandboxed
/// attention read sees a stalled review delivery the same way. Nothing that
/// mutates GitHub joined it.
#[test]
fn read_only_github_ci_discovery_is_registered_and_write_operations_are_not() {
    let names = registered_tool_names();

    for retained in [
        "github.auth.status",
        "github.pr.delivery",
        "github.pr.list",
        "github.pr.state",
        "github.ref.checks",
        "github.run.list",
        "github.run.logs",
        "github.run.view",
        "github.tag.list",
    ] {
        assert!(
            names.contains(retained),
            "CI discovery tool missing from the agent surface: {retained}"
        );
    }

    for absent in [
        "github.pr.checkout",
        "github.pr.checks",
        "github.pr.close",
        "github.repo.view",
    ] {
        assert!(
            !names.contains(absent),
            "non-discovery github tool must stay unregistered: {absent}"
        );
    }
}

/// A bounded `github.run.logs` is the whole point of routing log reads through
/// a tool: an unbounded one would hand a multi-megabyte runner log straight to
/// the executing agent.
#[test]
fn run_logs_advertises_its_output_bound() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();

    let schema = registry
        .get_active_schema("github.run.logs")
        .expect("github.run.logs schema");
    assert!(
        schema
            .parameters
            .iter()
            .any(|param| param.name == "max_bytes" && !param.required),
        "github.run.logs must expose an optional output bound"
    );
}

#[test]
fn remote_discovery_is_not_registered_in_the_generic_tool_surface() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let all_names = registry
        .all_schemas()
        .into_iter()
        .map(|schema| schema.name)
        .collect::<BTreeSet<_>>();

    let remote_owned = "orbit.workspace.list";
    assert!(
        !all_names.contains(remote_owned),
        "Remote-owned discovery leaked into generic ToolRegistry: {remote_owned}"
    );
}

#[test]
fn workflow_critical_tools_remain_registered() {
    let names = registered_tool_names();

    for retained in [
        "orbit.pipeline.invoke",
        "orbit.pipeline.wait",
        "orbit.search",
        // Ship, land and the auto drain; run list, show, observe and resume.
        "orbit.workflow",
        "orbit.run",
        // Destructive administrative operations are inactive on the agent
        // surface; its inactive-classification is covered by
        // `inactive_ops_tools_*` and `INACTIVE_TOOL_NAMES` above. Claim and
        // handoff recovery are actions of this family.
        "orbit.task.recover",
        "orbit.task.artifact",
        "proc.spawn",
    ] {
        assert!(
            names.contains(retained),
            "workflow-critical tool missing: {retained}"
        );
    }
}

#[test]
fn inactive_ops_tools_are_hidden_from_default_registry_surface() {
    let names = registered_tool_names();

    for inactive in INACTIVE_TOOL_NAMES {
        assert!(
            !names.contains(*inactive),
            "inactive tool must be hidden from default registry schemas: {inactive}"
        );
    }
}

#[test]
fn inactive_ops_tools_remain_auditable_in_full_registry_surface() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let all_names = registry
        .all_schemas()
        .into_iter()
        .map(|schema| schema.name)
        .collect::<BTreeSet<_>>();

    for inactive in INACTIVE_TOOL_NAMES {
        assert!(
            all_names.contains(*inactive),
            "inactive tool must remain registered for inspection: {inactive}"
        );
        assert!(
            !registry.is_active(inactive),
            "inactive tool must be marked inactive in the registry: {inactive}"
        );
    }
}

#[test]
fn friction_tools_refuse_undeclared_fields_and_accept_declared_inputs() {
    use orbit_common::governance::operation::ParamType;

    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let refusal = |tool: &str, input| {
        registry
            .execute(tool, &ToolContext::default(), input)
            .expect_err("no friction host is attached")
            .to_string()
    };

    let mut aliases = 0;
    for spec in orbit_common::governance::friction::FRICTION_OPERATIONS {
        let tool = spec.tool_name;
        let message = refusal(tool, serde_json::json!({"unknown_probe": true}));
        assert!(
            message.contains("unknown field 'unknown_probe'"),
            "{tool}: {message}"
        );
        // `tags` declares no parameter, so its only close field is the
        // attribution key every builtin reads.
        let near_miss = spec.params().next().map_or("model", |param| param.name);
        let typo = format!("{near_miss}x");
        let message = refusal(tool, serde_json::json!({&typo: true}));
        assert!(
            message.contains(&format!("unknown field '{typo}'"))
                && message.contains(&format!("did you mean '{near_miss}'?")),
            "{tool}: {message}"
        );

        // Each declared parameter, under its own name and then under each
        // alias, gets past the field check.
        let value = |param_type: &ParamType| match param_type {
            ParamType::Boolean => serde_json::json!(true),
            ParamType::Integer => serde_json::json!(1),
            _ => serde_json::json!("x"),
        };
        let canonical: serde_json::Map<String, serde_json::Value> = spec
            .params()
            .map(|param| (param.name.to_string(), value(&param.param_type)))
            .collect();
        let mut inputs = vec![canonical.clone()];
        for param in spec.params() {
            for alias in param.aliases {
                aliases += 1;
                let mut input = canonical.clone();
                let supplied = input.remove(param.name).expect("declared parameter");
                input.insert((*alias).to_string(), supplied);
                inputs.push(input);
            }
        }
        for input in inputs {
            spec.parse_input(serde_json::Value::Object(input.clone()))
                .unwrap_or_else(|error| panic!("{tool} must accept {input:?}: {error}"));
            let message = refusal(tool, serde_json::Value::Object(input));
            assert!(!message.contains("unknown field"), "{tool}: {message}");
        }
    }
    assert!(aliases > 0, "friction operations declare input aliases");
}

#[test]
fn friction_surface_supports_artifact_triage() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let active: BTreeSet<String> = registry
        .schemas()
        .into_iter()
        .map(|schema| schema.name)
        .collect();
    let all: BTreeSet<String> = registry
        .all_schemas()
        .into_iter()
        .map(|schema| schema.name)
        .collect();

    assert!(
        active.contains("orbit.friction"),
        "agent-facing friction tool missing from active surface"
    );

    for removed in ["orbit.friction.delete", "orbit.friction.reject"] {
        assert!(
            !all.contains(removed),
            "destructive friction tool registered: {removed}"
        );
    }

    // Listing (agents use `orbit.search` with `kind: friction`), single-record
    // reads, the tag taxonomy, destructive resolution, and the
    // CLI spelling of a move remain CLI / dashboard only [ORB-10798].
    for cli_only in [
        "orbit.friction.list",
        "orbit.friction.rehome",
        "orbit.friction.show",
        "orbit.friction.tags",
        "orbit.friction.resolve",
    ] {
        assert!(
            !active.contains(cli_only),
            "{cli_only} must stay hidden from the default registry surface"
        );
        assert!(
            all.contains(cli_only),
            "{cli_only} must remain reachable via `runtime.run_tool`"
        );
    }

    let friction = tool_family("orbit.friction").expect("friction tool family");
    assert!(
        friction
            .actions
            .iter()
            .any(|action| action.operation == "orbit.friction.stats")
    );
    assert!(registry.is_active("orbit.friction.stats"));
    assert!(!all.contains("orbit.friction.stats"));
}

#[test]
fn task_delete_schema_exposes_optional_force_boolean() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();

    let schema = registry
        .get_schema("orbit.task.delete")
        .expect("task delete schema");
    let force_param = schema
        .parameters
        .iter()
        .find(|param| param.name == "force")
        .expect("force param");

    assert_eq!(force_param.param_type, "boolean");
    assert!(!force_param.required);
}

fn registered_tool_names() -> BTreeSet<String> {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    registry
        .schemas()
        .into_iter()
        .map(|schema| schema.name)
        .collect()
}

#[test]
fn advertised_tool_text_uses_only_placeholder_artifact_ids() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();

    for schema in registry.all_schemas() {
        for text in std::iter::once(schema.description.as_str()).chain(
            schema
                .parameters
                .iter()
                .map(|parameter| parameter.description.as_str()),
        ) {
            for prefix in ["ORB-", "ADR-", "L-"] {
                assert!(
                    !text.match_indices(prefix).any(|(index, _)| {
                        text.as_bytes()
                            .get(index + prefix.len())
                            .is_some_and(u8::is_ascii_digit)
                    }),
                    "tool {} advertises a concrete workspace-local artifact ID: {text}",
                    schema.name
                );
            }
            assert!(
                !text.as_bytes().windows(12).any(|window| {
                    window[0] == b'F'
                        && window[1..5].iter().all(u8::is_ascii_digit)
                        && window[5] == b'-'
                        && window[6..8].iter().all(u8::is_ascii_digit)
                        && window[8] == b'-'
                        && window[9..12].iter().all(u8::is_ascii_digit)
                }),
                "tool {} advertises a concrete workspace-local friction ID: {text}",
                schema.name
            );
        }
    }
}

/// The tools folded into a sibling are gone from every surface, and each
/// sibling carries the inputs that absorbed them.
#[test]
fn folded_tools_are_gone_and_their_siblings_take_the_inputs() {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let all: BTreeSet<String> = registry
        .all_schemas()
        .into_iter()
        .map(|schema| schema.name)
        .collect();
    for folded in [
        "orbit.workflow.run.workers",
        "orbit.workflow.run.delivery",
        "orbit.crew.list",
    ] {
        assert!(!all.contains(folded), "{folded} must not be registered");
    }
    let advertised: BTreeSet<String> = registry
        .mcp_tool_definitions()
        .expect("valid MCP definitions")
        .into_iter()
        .map(|definition| definition.schema.name)
        .collect();
    for cli_only in [
        "orbit.friction.list",
        "orbit.friction.rehome",
        "orbit.auto_task.toggle",
        "orbit.auto_task.delete",
    ] {
        assert!(!advertised.contains(cli_only), "{cli_only} is CLI-only");
    }
    // Two commands share the toggle tool; the call's `state` picks one.
    for (state, command) in [
        (json!({"state": "on"}), Some("orbit auto-task enable")),
        (json!({"state": "off"}), Some("orbit auto-task disable")),
        (json!({"state": "maybe"}), None),
        (json!({}), None),
    ] {
        assert_eq!(
            registry
                .cli_spelling("orbit.auto_task.toggle", &state)
                .as_deref(),
            command,
            "{state}"
        );
    }

    let params = |tool: &str| {
        registry
            .get_active_schema(tool)
            .unwrap_or_else(|| panic!("{tool} is active"))
            .parameters
            .into_iter()
            .map(|param| (param.name, param.param_type, param.required))
            .collect::<Vec<_>>()
    };
    let has = |tool: &str, name: &str, param_type: &str| {
        assert!(
            params(tool)
                .iter()
                .any(|(n, t, required)| n == name && t == param_type && !required),
            "{tool} must take optional {param_type} `{name}`"
        );
    };
    has("orbit.friction.update", "rehome_to", "string");
    has("orbit.friction.update", "move", "boolean");
    has("orbit.search", "query", "string");
    has("orbit.auto_task.update", "enabled", "boolean");
    has("orbit.auto_task.update", "expected_enabled", "boolean");
    has("orbit.workflow.auto", "id", "string");
    has("orbit.workflow.auto", "if_revision", "integer");
    has("orbit.workflow.auto", "reason", "string");
    has("orbit.task.show", "run_id", "string");
}

#[test]
fn unknown_task_tools_only_suggest_active_visible_and_granted_replacements() {
    use orbit_common::{NotFoundKind, OrbitError};
    use orbit_types::workflow::ActivityToolDenyPolicy;

    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    for (name, hint) in [
        ("orbit.task.get", Some("orbit.task.show")),
        (
            "orbit.task.artifact.list",
            Some("orbit.task.show with field: \"artifacts\""),
        ),
        ("orbit.workflow.run.get", None),
        ("orbit.auto_task.get", None),
        ("orbit.definitely.missing", None),
    ] {
        assert!(
            !registry.has(name),
            "the invented name must not be registered"
        );
        let error = registry
            .execute(name, &ToolContext::default(), serde_json::json!({}))
            .expect_err("unknown tools remain refused");
        assert!(
            matches!(&error, OrbitError::NotFound { kind: NotFoundKind::Tool, id, .. } if id == name)
        );
        let expected = match hint {
            Some(hint) => format!("tool not found: {name} (did you mean {hint}?)"),
            None => format!(
                "tool not found: {name}; see `orbit tool list` or MCP `tools/list` for valid tool names"
            ),
        };
        assert_eq!(error.to_string(), expected);
    }
    for context in [
        ToolContext {
            allowed_tools: vec!["orbit.task.get".into()],
            ..Default::default()
        },
        ToolContext {
            tool_deny_policy: Some(ActivityToolDenyPolicy {
                activity: "fixture".into(),
                disallow_list: vec!["orbit.task.show".into()],
            }),
            ..Default::default()
        },
    ] {
        let error = registry
            .execute("orbit.task.get", &context, serde_json::json!({}))
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "tool not found: orbit.task.get; see `orbit tool list` or MCP `tools/list` for valid tool names"
        );
    }
    registry.unregister("orbit.task.show");
    let error = registry
        .execute(
            "orbit.task.get",
            &ToolContext::default(),
            serde_json::json!({}),
        )
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "tool not found: orbit.task.get; see `orbit tool list` or MCP `tools/list` for valid tool names"
    );
}

#[test]
fn every_builtin_registry_description_is_within_length_bound() {
    const MAX_BUILTIN_TOOL_DESCRIPTION_CHARS: usize = 300;
    let mut registry = ToolRegistry::new();
    registry.register_builtins();

    let mut over = Vec::new();
    for schema in registry.all_schemas() {
        if !schema.builtin {
            continue;
        }
        let len = schema.description.chars().count();
        if len > MAX_BUILTIN_TOOL_DESCRIPTION_CHARS {
            over.push(format!("{len:>4} chars: {}", schema.name));
        }
    }
    assert!(
        over.is_empty(),
        "builtin registry tool descriptions must stay <= {MAX_BUILTIN_TOOL_DESCRIPTION_CHARS} \
         characters (move detailed policy/rules into the installed Orbit skill references):\n{}",
        over.join("\n")
    );
}

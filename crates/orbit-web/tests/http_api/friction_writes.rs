//! Dashboard friction writes reach the friction tools' input check, as the
//! CLI and MCP do: a field the tool does not declare is reported, not dropped
//! on the way.

use serde_json::{Value, json};

use super::support::{Fixture, isolated, json_ok};

const WORKSPACE: &str = "?workspace=ws_http_fixture";

/// The unknown-field audit rows written for `tool`, as `(field, tool)` pairs.
fn unknown_field_rows(fixture: &Fixture, tool: &str) -> Vec<(String, String)> {
    orbit_core::app::audit::list_audit_events(
        &fixture.runtime,
        None,
        Some(tool.to_string()),
        None,
        None,
        100,
    )
    .expect("list audit events")
    .into_iter()
    .filter(|event| event.command == "tool_input")
    .map(|event| {
        let arguments: Value =
            serde_json::from_str(event.arguments_json.as_deref().expect("audit arguments"))
                .expect("audit arguments JSON");
        (
            arguments["field"].as_str().expect("field").to_string(),
            arguments["tool_name"].as_str().expect("tool").to_string(),
        )
    })
    .collect()
}

#[test]
fn dashboard_friction_writes_forward_undeclared_fields_to_the_tool_entry() {
    isolated(
        "friction_writes::dashboard_friction_writes_forward_undeclared_fields_to_the_tool_entry",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);

            let created = json_ok(server.send(
                "POST",
                &format!("/api/frictions{WORKSPACE}"),
                json!({"body": "Dashboard friction with an extra field", "severity": "high"}),
            ));
            let id = created["id"].as_str().expect("friction id");
            assert_eq!(
                unknown_field_rows(&fixture, "orbit.friction.add"),
                [("severity".to_string(), "orbit.friction.add".to_string())]
            );

            let updated = json_ok(server.send(
                "PATCH",
                &format!("/api/frictions/{id}{WORKSPACE}"),
                json!({"status": "triaged", "priority": 1}),
            ));
            assert_eq!(updated["status"], "triaged");
            assert_eq!(
                unknown_field_rows(&fixture, "orbit.friction.update"),
                [("priority".to_string(), "orbit.friction.update".to_string())]
            );
        },
    );
}

#[test]
fn dashboard_friction_requests_write_no_invocation_audit_row() {
    isolated(
        "friction_writes::dashboard_friction_requests_write_no_invocation_audit_row",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);

            let created = json_ok(server.send(
                "POST",
                &format!("/api/frictions{WORKSPACE}"),
                json!({"body": "Dashboard friction audit fixture"}),
            ));
            let id = created["id"].as_str().expect("friction id");
            json_ok(server.get(&format!("/api/frictions{WORKSPACE}")));
            json_ok(server.send(
                "PATCH",
                &format!("/api/frictions/{id}{WORKSPACE}"),
                json!({"status": "triaged"}),
            ));

            let rows = orbit_core::app::audit::list_audit_events(
                &fixture.runtime,
                None,
                None,
                None,
                None,
                100,
            )
            .expect("list audit events")
            .into_iter()
            .filter(|event| {
                event.command == "friction"
                    || event
                        .tool_name
                        .as_deref()
                        .is_some_and(|tool| tool.starts_with("orbit.friction"))
            })
            .map(|event| (event.command, event.subcommand, event.tool_name))
            .collect::<Vec<_>>();
            assert!(
                rows.is_empty(),
                "the dashboard audits no friction call: {rows:?}"
            );
        },
    );
}

#[test]
fn dashboard_friction_routes_take_canonical_and_qualified_ids() {
    isolated(
        "friction_writes::dashboard_friction_routes_take_canonical_and_qualified_ids",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);

            let created = json_ok(server.send(
                "POST",
                &format!("/api/frictions{WORKSPACE}"),
                json!({"body": "Dashboard friction addressed three ways"}),
            ));
            let id = created["id"].as_str().expect("friction id");
            let canonical = created["canonical_id"].as_str().expect("canonical id");
            let qualified = format!(
                "{}:{id}",
                created["workspace_id"].as_str().expect("workspace id")
            );

            let shown = json_ok(server.get(&format!("/api/frictions/{canonical}{WORKSPACE}")));
            assert_eq!(shown["id"], id);
            assert_eq!(shown["canonical_id"], canonical);
            assert!(shown["tag_options"].is_array());

            let updated = json_ok(server.send(
                "PATCH",
                &format!("/api/frictions/{canonical}{WORKSPACE}"),
                json!({"status": "triaged"}),
            ));
            assert_eq!(updated["id"], id);
            assert_eq!(updated["status"], "triaged");
            let listed = json_ok(server.get(&format!("/api/frictions{WORKSPACE}")));
            assert_eq!(listed["stats"]["triaged"], 1, "{listed}");

            let resolved = json_ok(server.send(
                "POST",
                &format!("/api/frictions/{qualified}/resolve{WORKSPACE}"),
                json!({}),
            ));
            assert_eq!(resolved["canonical_id"], canonical);
            assert_eq!(resolved["status"], "resolved");
            let bare = json_ok(server.get(&format!("/api/frictions/{id}{WORKSPACE}")));
            assert_eq!(bare["status"], "resolved");
            let listed = json_ok(server.get(&format!("/api/frictions{WORKSPACE}")));
            assert_eq!(listed["stats"]["resolved"], 1, "{listed}");
        },
    );
}

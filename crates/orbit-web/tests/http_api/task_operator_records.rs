use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::test_support::fixture_engine::HostEnvironment;
use orbit_types::task::{TaskDecision, TaskStatus};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{OwedCriterion, PostDeployOutcome, PostDeployResult};
use serde_json::json;

use super::support::{Fixture, Server, error_code, isolated, json_ok, sent};

const WS: &str = "?workspace=ws_http_fixture";

fn dashboard_denials(
    fixture: &Fixture,
    operation: &str,
) -> Vec<orbit_types::telemetry::AuditEvent> {
    orbit_core::app::audit::list_audit_events_with_kind(
        fixture.runtime.stored(),
        None,
        None,
        Some(operation.into()),
        Some(AuditEventStatus::Denied),
        None,
        50,
    )
    .unwrap()
    .into_iter()
    .filter(|event| event.command == "dashboard.operations")
    .collect()
}

fn dashboard_audits_total(fixture: &Fixture) -> usize {
    orbit_core::app::audit::list_audit_events_with_kind(
        fixture.runtime.stored(),
        None,
        None,
        None,
        None,
        None,
        100,
    )
    .unwrap()
    .into_iter()
    .filter(|event| event.command == "dashboard.operations")
    .count()
}

fn task_mutation_audits(
    fixture: &Fixture,
    verb: &str,
    status: AuditEventStatus,
) -> Vec<orbit_types::telemetry::AuditEvent> {
    orbit_core::app::audit::list_audit_events(
        fixture.runtime.stored(),
        None,
        Some("task.mutation".into()),
        Some(status),
        None,
        50,
    )
    .unwrap()
    .into_iter()
    .filter(|event| event.subcommand.as_deref() == Some(verb))
    .collect()
}

fn send_raw_json(server: &Server, path: &str, body: &str) -> reqwest::blocking::Response {
    sent(
        "POST",
        path,
        server
            .request("POST", path)
            .header("origin", &server.origin)
            .header("content-type", "application/json")
            .body(body.to_string()),
    )
}

fn plain_task(fixture: &Fixture, title: &str) -> String {
    task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: title.into(),
            description: "operator record fixture".into(),
            acceptance_criteria: vec!["The fixture is observable.".into()],
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id
}

fn seed_pilot_receipt(fixture: &Fixture, id: &str, mut audit: serde_json::Value) {
    // The pilot seals the feasibility rules it ran under; a receipt without
    // the current digest is stale and holds no resolvable decision.
    audit["pilot_feasibility_rules"] =
        json!(orbit_core::test_support::pilot_feasibility_rules_digest());
    task::update_task_as_human(
        &fixture.runtime,
        id,
        TaskUpdateParams {
            comment: Some(format!("operation_id={}\n{}", "a".repeat(64), audit)),
            ..Default::default()
        },
        "task-pilot".to_string(),
    )
    .expect("record pilot receipt");
}

fn held_task(fixture: &Fixture) -> String {
    let id = task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: "Held validation work".into(),
            description: "Repair the fixture.".into(),
            acceptance_criteria: vec![
                "Run the live evaluation with `orbit.pipeline.invoke`.".into(),
            ],
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    seed_pilot_receipt(
        fixture,
        &id,
        json!({"assessment": {
            "task_id": id,
            "disposition": "selectors",
            "confidence": "high",
        }}),
    );
    id
}

fn owed_task(fixture: &Fixture) -> String {
    let criteria: Vec<String> = vec![
        "First criterion.".into(),
        "Measure p95 on the deployed build.".into(),
    ];
    let id = task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: "Merged with owed criterion".into(),
            description: "operator record fixture".into(),
            acceptance_criteria: criteria.clone(),
            status: Some(TaskStatus::Review),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let digest = orbit_common::security::release::sha256_hex(
        serde_json::json!(criteria).to_string().as_bytes(),
    );
    seed_pilot_receipt(
        fixture,
        &id,
        json!({
            "assessment": {"task_id": id, "disposition": "selectors", "confidence": "high"},
            "post_deploy": {
                "criteria": digest,
                "requirements": [{"criterion": 2, "host": "deploy-host", "command": "measure p95"}],
            },
        }),
    );
    HostEnvironment::admit_owed_criteria(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        &id,
        "run-fixture",
        &[OwedCriterion {
            criterion: 2,
            host: "deploy-host".into(),
            command: "measure p95".into(),
            target: "p95 <= 150 ms".into(),
            candidate_evidence: String::new(),
        }],
    )
    .expect("admit owed criterion");
    id
}

#[test]
fn operator_record_routes_gate_refusals_and_success() {
    isolated(
        "task_operator_records::operator_record_routes_gate_refusals_and_success",
        || {
            let fixture = Fixture::new();
            let held = held_task(&fixture);
            let plain = plain_task(&fixture, "plain");
            let owed = owed_task(&fixture);
            let pilot = |id: &str| format!("/api/tasks/{id}/pilot-admission{WS}");
            let deploy = |id: &str| format!("/api/tasks/{id}/post-deploy{WS}");
            let deploy_met = |id: &str, criterion: &str| {
                format!("/api/tasks/{id}/post-deploy/{criterion}/met{WS}")
            };

            // Without operator session: 403 with unchanged body plus one Denied
            // dashboard.operations row per refused request, and 403 before 400
            // on malformed ids or bodies.
            let anon = fixture.server(false);
            let denied_pilot = error_code(
                anon.send(
                    "POST",
                    &pilot(&held),
                    json!({"verdict":"clear","evidence":"checked"}),
                ),
                403,
                "authorization_denied",
            );
            assert_eq!(denied_pilot["operation"], json!("task.pilot_admission"));
            assert_eq!(denied_pilot["provenance"], json!("unknown"));
            assert!(
                denied_pilot["error"]
                    .as_str()
                    .is_some_and(|message| !message.is_empty()),
                "{denied_pilot}"
            );
            let denied_deploy = error_code(
                anon.send(
                    "POST",
                    &deploy(&owed),
                    json!({"criterion":2,"evidence":"measured"}),
                ),
                403,
                "authorization_denied",
            );
            assert_eq!(denied_deploy["operation"], json!("task.post_deploy"));
            assert_eq!(denied_deploy["provenance"], json!("unknown"));
            let denied_deploy_met = error_code(
                anon.send(
                    "POST",
                    &deploy_met(&owed, "2"),
                    json!({"evidence":"measured"}),
                ),
                403,
                "authorization_denied",
            );
            assert_eq!(denied_deploy_met["operation"], json!("task.post_deploy"));
            assert_eq!(denied_deploy_met["provenance"], json!("unknown"));

            // Non-operator gets 403 before 400 on bad ids and invalid bodies.
            for (url, body, expected_op) in [
                (
                    pilot("bad!id"),
                    json!({"verdict":"clear","evidence":"checked"}),
                    "task.pilot_admission",
                ),
                (pilot(&held), json!({}), "task.pilot_admission"),
                (
                    pilot(&held),
                    json!({"verdict":"clear","evidence":"  "}),
                    "task.pilot_admission",
                ),
                (
                    deploy("bad!id"),
                    json!({"criterion":2,"evidence":"measured"}),
                    "task.post_deploy",
                ),
                (deploy(&owed), json!({}), "task.post_deploy"),
                (deploy(&owed), json!({"criterion":2}), "task.post_deploy"),
                (
                    deploy_met("bad!id", "2"),
                    json!({"evidence":"measured"}),
                    "task.post_deploy",
                ),
                (
                    deploy_met(&owed, "not-a-number"),
                    json!({"evidence":"measured"}),
                    "task.post_deploy",
                ),
            ] {
                let before = dashboard_denials(&fixture, expected_op).len();
                let denied = error_code(anon.send("POST", &url, body), 403, "authorization_denied");
                assert_eq!(denied["operation"], json!(expected_op), "{url}: {denied}");
                assert_eq!(denied["provenance"], json!("unknown"), "{url}: {denied}");
                let rows = dashboard_denials(&fixture, expected_op);
                assert_eq!(rows.len(), before + 1, "{url}: {rows:?}");
                let target = url.split('/').nth(3).unwrap();
                assert!(
                    rows.iter()
                        .any(|row| row.target_id.as_deref() == Some(target))
                );
                assert!(rows.iter().all(|row| row.error_message.is_some()));
            }

            let pilot_denials = dashboard_denials(&fixture, "task.pilot_admission");
            assert_eq!(pilot_denials.len(), 4, "{pilot_denials:?}");
            let deploy_denials = dashboard_denials(&fixture, "task.post_deploy");
            assert_eq!(deploy_denials.len(), 7, "{deploy_denials:?}");
            assert!(
                task_mutation_audits(&fixture, "pilot_admission", AuditEventStatus::Denied)
                    .is_empty()
            );
            assert!(
                task_mutation_audits(&fixture, "post_deploy", AuditEventStatus::Denied).is_empty()
            );

            let dashboard_audits_before_operator = dashboard_audits_total(&fixture);
            let operator = fixture.server(true);
            error_code(
                operator.send("POST", &pilot(&held), json!({})),
                400,
                "pilot_admission_verdict_invalid",
            );
            error_code(
                operator.send("POST", &deploy(&owed), json!({})),
                400,
                "post_deploy_criterion_required",
            );
            error_code(
                operator.send(
                    "POST",
                    &deploy_met(&owed, "bad"),
                    json!({"evidence":"measured"}),
                ),
                400,
                "post_deploy_criterion_required",
            );
            // Operator still gets 400 on a malformed id.
            assert_eq!(
                operator
                    .send(
                        "POST",
                        &pilot("bad!id"),
                        json!({"verdict":"clear","evidence":"checked"}),
                    )
                    .status()
                    .as_u16(),
                400
            );
            assert_eq!(
                operator
                    .send(
                        "POST",
                        &deploy("bad!id"),
                        json!({"criterion":2,"evidence":"measured"}),
                    )
                    .status()
                    .as_u16(),
                400
            );
            assert_eq!(
                operator
                    .send(
                        "POST",
                        &deploy_met("bad!id", "2"),
                        json!({"evidence":"measured"}),
                    )
                    .status()
                    .as_u16(),
                400
            );
            let assert_hold = |id: &str, expected: bool| {
                let record = json_ok(operator.get(&format!("/api/tasks/{id}{WS}")));
                assert_eq!(record["status"], "backlog");
                assert_eq!(record["pilot_warnings"], json!([]));
                assert_eq!(record["resolvable_pilot_admission_hold"], expected);
            };
            // Admission-held backlog records must advertise controls even
            // though their promotion-only warning array is empty.
            assert_hold(&held, true);
            assert_hold(&plain, false);
            // Empty evidence refused, nothing written.
            let held_history = task::get_task_history(fixture.runtime.stored(), &held)
                .unwrap()
                .len();
            error_code(
                operator.send(
                    "POST",
                    &pilot(&held),
                    json!({"verdict":"clear","evidence":"  "}),
                ),
                400,
                "pilot_admission_evidence_required",
            );
            assert_eq!(
                task::get_task_history(fixture.runtime.stored(), &held)
                    .unwrap()
                    .len(),
                held_history
            );
            let owed_history = task::get_task_history(fixture.runtime.stored(), &owed)
                .unwrap()
                .len();
            error_code(
                operator.send("POST", &deploy(&owed), json!({"criterion":2})),
                400,
                "post_deploy_evidence_required",
            );
            assert_eq!(
                task::get_task_history(fixture.runtime.stored(), &owed)
                    .unwrap()
                    .len(),
                owed_history,
                "the empty-evidence post-deploy refusal wrote no history"
            );

            // No matching hold / criterion that does not exist: 409, no write.
            let plain_history = task::get_task_history(fixture.runtime.stored(), &plain)
                .unwrap()
                .len();
            error_code(
                operator.send(
                    "POST",
                    &pilot(&plain),
                    json!({"verdict":"clear","evidence":"checked"}),
                ),
                409,
                "pilot_admission_no_matching_hold",
            );
            for criterion in [0, 1] {
                error_code(
                    operator.send(
                        "POST",
                        &deploy(&owed),
                        json!({"criterion":criterion,"evidence":"measured"}),
                    ),
                    409,
                    "post_deploy_criterion_not_owed",
                );
            }
            error_code(
                operator.send(
                    "POST",
                    &deploy(&plain),
                    json!({"criterion":2,"evidence":"measured"}),
                ),
                409,
                "post_deploy_criterion_not_owed",
            );
            assert_eq!(
                task::get_task_history(fixture.runtime.stored(), &owed)
                    .unwrap()
                    .len(),
                owed_history
            );
            assert_eq!(
                task::get_task_history(fixture.runtime.stored(), &plain)
                    .unwrap()
                    .len(),
                plain_history
            );

            // Clear hold: human comment core accepts, resolution recorded.
            let resp = operator.send(
                "POST",
                &pilot(&held),
                json!({"verdict":"clear","evidence":"Operator ran the live evaluation."}),
            );
            assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().unwrap());
            let history = task::get_task_history(fixture.runtime.stored(), &held).unwrap();
            assert!(
                history
                    .iter()
                    .any(|e| e.event == "operator_validation_resolved" && e.by == "dashboard"),
                "history should show operator_validation_resolved by dashboard: {history:?}"
            );
            let comments = task::get_task_comments(fixture.runtime.stored(), &held).unwrap();
            assert!(
                comments.iter().any(|c| c.message
                    == "task-pilot-admission: clear\nOperator ran the live evaluation."),
                "comments should carry the exact grammar: {comments:?}"
            );
            assert_hold(&held, false);

            // Approve anyway: same route, override verdict.
            let held2 = held_task(&fixture);
            let resp = operator.send(
                "POST",
                &pilot(&held2),
                json!({"verdict":"approve-anyway","evidence":"Operator accepts the risk."}),
            );
            assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().unwrap());
            let history = task::get_task_history(fixture.runtime.stored(), &held2).unwrap();
            assert!(
                history
                    .iter()
                    .any(|e| e.event == "operator_validation_resolved"),
                "approve-anyway should resolve the hold: {history:?}"
            );
            assert_hold(&held2, false);

            // Native-OS admission holds use the same public read/action pair.
            // This fixture tests the record, not a native host's capability.
            for verdict in ["clear", "approve-anyway"] {
                let native = plain_task(&fixture, "Native validation held");
                let task = task::get_task(fixture.runtime.stored(), &native).unwrap();
                let criteria = orbit_common::security::release::sha256_hex(
                    json!(task.acceptance_criteria).to_string().as_bytes(),
                );
                seed_pilot_receipt(
                    &fixture,
                    &native,
                    json!({
                        "assessment": {"task_id": native, "disposition": "selectors"},
                        "native_os_hold": {
                            "criteria": criteria,
                            "requirements": [{"criterion": 1, "os": "macos"}],
                        },
                    }),
                );
                assert_hold(&native, true);
                let response = operator.send(
                    "POST",
                    &pilot(&native),
                    json!({"verdict":verdict,"evidence":"Operator verified native evaluation."}),
                );
                assert_eq!(
                    response.status().as_u16(),
                    200,
                    "{}",
                    response.text().unwrap()
                );
                assert_hold(&native, false);
                let history = task::get_task_history(fixture.runtime.stored(), &native).unwrap();
                assert!(history.iter().any(|entry| {
                    entry.event == "native_os_requirement_resolved" && entry.by == "dashboard"
                }));
            }

            // Mark met: settles the owed criterion as the CLI comment does.
            let resp = operator.send(
                "POST",
                &deploy(&owed),
                json!({"criterion":2,"evidence":"Measured p95 121 ms over 20 samples."}),
            );
            assert_eq!(resp.status().as_u16(), 200, "{}", resp.text().unwrap());
            let history = task::get_task_history(fixture.runtime.stored(), &owed).unwrap();
            let expected_result = PostDeployResult {
                criterion: 2,
                outcome: PostDeployOutcome::Met,
                evidence: "Measured p95 121 ms over 20 samples.".into(),
            };
            let recorded = history
                .iter()
                .find(|e| e.event == "post_deploy_recorded" && e.by == "dashboard")
                .expect("history should show post_deploy_recorded by dashboard");
            assert_eq!(
                recorded.decision,
                Some(TaskDecision::PostDeployResult(expected_result.clone())),
                "dashboard post_deploy_recorded should carry typed decision: {recorded:?}"
            );
            assert_eq!(
                recorded.note,
                Some(serde_json::to_string(&expected_result).unwrap()),
                "dashboard post_deploy_recorded should keep identical note: {recorded:?}"
            );
            // Operator path keeps task.mutation audit rows (success and failure)
            // and writes no additional dashboard.operations rows.
            assert_eq!(
                task_mutation_audits(&fixture, "pilot_admission", AuditEventStatus::Failure).len(),
                1
            );
            assert_eq!(
                task_mutation_audits(&fixture, "pilot_admission", AuditEventStatus::Success).len(),
                4
            );
            assert_eq!(
                task_mutation_audits(&fixture, "post_deploy", AuditEventStatus::Failure).len(),
                3
            );
            assert_eq!(
                task_mutation_audits(&fixture, "post_deploy", AuditEventStatus::Success).len(),
                1
            );
            assert_eq!(
                dashboard_audits_total(&fixture),
                dashboard_audits_before_operator
            );
        },
    );
}

#[test]
fn malformed_record_bodies_are_authorized_before_json_rejection() {
    isolated(
        "task_operator_records::malformed_record_bodies_are_authorized_before_json_rejection",
        || {
            let fixture = Fixture::new();
            let held = held_task(&fixture);
            let owed = owed_task(&fixture);
            let ws = "?workspace=ws_http_fixture";
            let cases = [
                (
                    format!("/api/tasks/{held}/pilot-admission{ws}"),
                    "{",
                    "task.pilot_admission",
                ),
                (
                    format!("/api/tasks/{held}/pilot-admission{ws}"),
                    r#"{"verdict":123}"#,
                    "task.pilot_admission",
                ),
                (
                    format!("/api/tasks/{owed}/post-deploy{ws}"),
                    "{",
                    "task.post_deploy",
                ),
                (
                    format!("/api/tasks/{owed}/post-deploy{ws}"),
                    r#"{"criterion":"not-a-number"}"#,
                    "task.post_deploy",
                ),
                (
                    format!("/api/tasks/{owed}/post-deploy/2/met{ws}"),
                    "{",
                    "task.post_deploy",
                ),
                (
                    format!("/api/tasks/{owed}/post-deploy/2/met{ws}"),
                    r#"{"evidence":123}"#,
                    "task.post_deploy",
                ),
            ];

            let anon = fixture.server(false);
            for (url, body, operation) in &cases {
                let before = dashboard_denials(&fixture, operation).len();
                let denied =
                    error_code(send_raw_json(&anon, url, body), 403, "authorization_denied");
                assert_eq!(denied["operation"], json!(operation), "{url}: {denied}");
                let rows = dashboard_denials(&fixture, operation);
                assert_eq!(rows.len(), before + 1, "{url}: {rows:?}");
                let target = url.split('/').nth(3).unwrap();
                assert!(
                    rows.iter()
                        .any(|row| row.target_id.as_deref() == Some(target)),
                    "{url}: {rows:?}"
                );
                assert!(rows.iter().all(|row| row.error_message.is_some()));
            }
            assert_eq!(dashboard_denials(&fixture, "task.pilot_admission").len(), 2);
            assert_eq!(dashboard_denials(&fixture, "task.post_deploy").len(), 4);
            assert!(
                task_mutation_audits(&fixture, "pilot_admission", AuditEventStatus::Denied)
                    .is_empty()
            );
            assert!(
                task_mutation_audits(&fixture, "post_deploy", AuditEventStatus::Denied).is_empty()
            );

            let operator = fixture.server(true);
            for (url, body, operation) in &cases {
                let before = dashboard_denials(&fixture, operation).len();
                assert_eq!(
                    send_raw_json(&operator, url, body).status().as_u16(),
                    400,
                    "{url}"
                );
                assert_eq!(
                    dashboard_denials(&fixture, operation).len(),
                    before,
                    "operator malformed body added a Denied dashboard.operations row for {url}"
                );
            }
        },
    );
}

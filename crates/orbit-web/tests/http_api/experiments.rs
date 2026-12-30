//! Analytics › Experiments authoring routes against the real server: only an
//! operator session may create, edit or start an experiment. Each write runs
//! core's lifecycle function, so core's refusals come back with core's text
//! and every write records one event with actor `dashboard` and the reason.

use orbit_core::app::experiment;
use orbit_core::app::task;
use orbit_types::telemetry::AuditEventStatus;
use serde_json::{Value, json};
use std::fs;

use super::support::{Fixture, error_code, isolated, json_ok, sent};

const LIST: &str = "/api/diagnostics/experiments?workspace=ws_http_fixture";

fn route(path: &str) -> String {
    format!("/api/diagnostics/experiments{path}?workspace=ws_http_fixture")
}

fn draft() -> Value {
    json!({
        "name": "trial",
        "hypothesis": "A second arm changes nothing measurable.",
        "arms": [
            { "name": "control", "control": true },
            { "name": "treatment", "weight": 2 },
        ],
        "population": { "complexity": ["medium"] },
        "reason": "first draft",
    })
}

fn refusal(response: reqwest::blocking::Response, status: u16) -> String {
    let actual = response.status().as_u16();
    let body: Value = response.json().expect("refusal JSON");
    assert_eq!(actual, status, "{body}");
    body["error"].as_str().expect("refusal text").to_string()
}

#[test]
fn experiment_authoring_routes_are_operator_only_and_record_core_events() {
    isolated(
        "experiments::experiment_authoring_routes_are_operator_only_and_record_core_events",
        || {
            let fixture = Fixture::new();
            {
                let agent = fixture.server(false);
                let list = json_ok(agent.get(LIST));
                assert_eq!(
                    list["authoring"]["create"]["authorized"],
                    json!(false),
                    "{list}"
                );
                for (method, path) in [
                    ("POST", route("")),
                    ("PATCH", route("/trial")),
                    ("POST", route("/trial/start")),
                ] {
                    let denied = error_code(
                        agent.send(method, &path, draft()),
                        403,
                        "authorization_denied",
                    );
                    assert!(
                        denied["operation"]
                            .as_str()
                            .is_some_and(|id| id.starts_with("experiment.")),
                        "{method} {path}: {denied}"
                    );
                }
                assert_eq!(json_ok(agent.get(LIST))["experiments"], json!([]));
            }

            let server = fixture.server(true);
            let list = json_ok(server.get(LIST));
            for action in ["create", "update", "start"] {
                assert_eq!(
                    list["authoring"][action]["authorized"],
                    json!(true),
                    "{list}"
                );
            }
            assert!(
                list["authoring"]["metrics"]
                    .as_array()
                    .is_some_and(|metrics| metrics.contains(&json!("first_pass_acceptance"))),
                "{list}"
            );

            let created = json_ok(server.send("POST", &route(""), draft()));
            assert_eq!(created["status"], json!("draft"), "{created}");
            assert_eq!(created["arms"][1]["weight"], json!(2), "{created}");
            let id = created["id"].as_str().expect("experiment id").to_string();
            let one = route(&format!("/{id}"));
            let start = route(&format!("/{id}/start"));
            let readout = route(&format!("/{id}/readout"));

            let mut oversized = draft();
            oversized["name"] = json!("oversized");
            oversized["max_days"] = json!(u32::MAX);
            assert!(
                refusal(server.send("POST", &route(""), oversized), 400).contains("`max_days`")
            );
            assert!(
                refusal(
                    server.send("PATCH", &one, json!({ "max_days": u32::MAX })),
                    400
                )
                .contains("`max_days`")
            );

            let unknown = refusal(
                server.send("PATCH", &one, json!({ "primary_metric": "speed" })),
                400,
            );
            assert!(
                unknown
                    .starts_with("`primary_metric` names unknown metric `speed`; expected one of "),
                "core's refusal text: {unknown}"
            );
            let updated = json_ok(server.send(
                "PATCH",
                &one,
                json!({ "primary_metric": "first_pass_acceptance", "max_days": 14, "reason": "pick a metric" }),
            ));
            assert_eq!(updated["primary_metric"], json!("first_pass_acceptance"));

            let disabled = server.send("POST", &start, json!({ "reason": "go" }));
            assert_eq!(disabled.status().as_u16(), 409);
            let disabled: Value = disabled.json().unwrap();
            assert_eq!(
                disabled["error"],
                json!(
                    "experiment `trial` cannot start: experiments are disabled in this workspace (`experiments.enabled` is false)"
                ),
                "{disabled}"
            );

            let config = fixture.work.join("config.toml");
            let mut text = fs::read_to_string(&config).unwrap_or_default();
            text.push_str("\n[experiments]\nenabled = true\n");
            fs::write(&config, text).unwrap();

            // Seed the value a legacy writer could have persisted, without
            // bypassing any public boundary under test.
            let seed_horizon = |days: u32| {
                fixture.runtime.stored().sqlite_store().unwrap().with_transaction(|tx| {
                    tx.connection()
                        .execute(
                            "UPDATE experiments SET max_days = ?1 WHERE id = ?2 AND workspace_id = ?3",
                            (days, &id, "ws_http_fixture"),
                        )
                        .map_err(|error| orbit_common::OrbitError::Store(error.to_string()))?;
                    Ok(())
                }).unwrap();
            };
            seed_horizon(u32::MAX);
            assert!(
                refusal(server.send("POST", &start, json!({ "reason": "go" })), 400)
                    .contains("`max_days`")
            );
            assert_eq!(json_ok(server.get(&one))["status"], "draft");
            seed_horizon(14);

            let started = json_ok(server.send("POST", &start, json!({ "reason": "go" })));
            assert_eq!(started["status"], json!("running"), "{started}");
            let start_at =
                chrono::DateTime::parse_from_rfc3339(started["events"][2]["at"].as_str().unwrap())
                    .unwrap();
            assert_eq!(
                started["horizon_at"],
                (start_at + chrono::Duration::days(14)).to_rfc3339()
            );

            let locked = refusal(
                server.send("PATCH", &one, json!({ "hypothesis": "x" })),
                400,
            );
            assert!(
                locked.starts_with("experiment `trial` is running: its arms, overlays, population, metrics and sample rules are editable only in draft"),
                "core's refusal text: {locked}"
            );

            let shown = json_ok(server.get(&one));
            let events = shown["events"].as_array().expect("events");
            let summary = events
                .iter()
                .map(|event| {
                    (
                        event["kind"].as_str().unwrap_or_default(),
                        event["actor"].as_str().unwrap_or_default(),
                        event["reason"].as_str().unwrap_or_default(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(
                summary,
                [
                    ("created", "dashboard", "first draft"),
                    ("updated", "dashboard", "pick a metric"),
                    ("started", "dashboard", "go"),
                ],
                "one event per accepted write, refusals record none: {shown}"
            );

            seed_horizon(u32::MAX);
            let historical = json_ok(server.get(&one));
            assert_eq!(historical["max_days"], u32::MAX);
            assert_eq!(historical["horizon_at"], Value::Null);
            let historical = json_ok(server.get(&readout));
            assert_eq!(historical["experiment"]["max_days"], u32::MAX);
            assert_eq!(historical["experiment"]["horizon_at"], Value::Null);
            assert_eq!(historical["verdict"]["horizon_reached"], false);
            assert!(
                historical["warnings"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|warning| warning["kind"] == "horizon_unavailable")
            );
            seed_horizon(14);
            // The detail response exposes the ordinary horizon using the
            // same calendar and origin as the public runtime readout.
            let ordinary =
                experiment::experiment_readout(fixture.runtime.stored(), &id, None).unwrap();
            assert_eq!(
                ordinary.experiment.horizon_at.as_deref(),
                started["horizon_at"].as_str()
            );
        },
    );
}

/// A per-line primary's cumulative series is the ratio of accumulated
/// numerators over accumulated reviewable lines, not a blank series and
/// not a mean of per-task ratios; zero-line and unavailable tasks are out.
#[test]
fn experiment_cumulative_series_is_ratio_of_sums_for_per_line_primary() {
    isolated(
        "experiments::experiment_cumulative_series_is_ratio_of_sums_for_per_line_primary",
        || {
            use orbit_core::app::experiment::{
                ExperimentActor, ExperimentChange, ExperimentDefinitionInput,
            };
            use orbit_core::app::task::TaskAddParams;
            use orbit_core::test_support::fixture_store::contract::{
                DiffClassCounts, ExperimentAssignment, ExperimentEventRow, ExperimentWrite,
                ExperimentWriteOutcome, LandedDiffSource, LandedDiffStats, ReviewableLines,
            };
            use orbit_types::task::{TaskComplexity, TaskStatus, TaskType};
            use orbit_types::telemetry::{InvocationTrace, TokenUsage};

            let fixture = Fixture::new();
            let config = fixture.work.join("config.toml");
            let mut text = fs::read_to_string(&config).unwrap_or_default();
            text.push_str("\n[experiments]\nenabled = true\n");
            fs::write(&config, text).unwrap();
            let runtime = &fixture.runtime;
            let actor = ExperimentActor {
                actor: "per-line-cumulative-test".into(),
                reason: None,
            };
            let experiment = experiment::create_experiment(
                runtime.stored(),
                "per-line-cumulative",
                ExperimentDefinitionInput {
                    arms: Some(json!([
                        { "name": "control", "control": true, "weight": 1 },
                        { "name": "treatment", "weight": 1 }
                    ])),
                    primary_metric: Some("cost_per_line".into()),
                    guardrails: Some(json!({"lines_changed": "+0"})),
                    min_sample: Some(2),
                    ..ExperimentDefinitionInput::default()
                },
                actor.clone(),
            )
            .unwrap();
            experiment::change_experiment(runtime, &experiment.id, ExperimentChange::Start, actor)
                .unwrap();
            let readout_path = route(&format!("/{}/readout", experiment.id));
            let server = fixture.server(false);
            let running = json_ok(server.get(&readout_path));
            let running_until = chrono::DateTime::parse_from_rfc3339(
                running["cumulative"]["window"]["until"]
                    .as_str()
                    .expect("running cumulative window end"),
            )
            .unwrap();
            assert!(
                chrono::Utc::now() - running_until.with_timezone(&chrono::Utc)
                    < chrono::Duration::seconds(30),
                "running cumulative window should end at now: {running}"
            );

            let mut seq = 0u64;
            let history_start = chrono::Utc::now() - chrono::Duration::weeks(3);
            let mut measured = |arm: &str, cost: f64, lines: u64| {
                seq += 1;
                let assigned_at = history_start + chrono::Duration::hours((seq - 1) as i64 * 8);
                let task = task::add_task(
                    runtime,
                    TaskAddParams {
                        title: format!("per-line cumulative {arm}"),
                        complexity: TaskComplexity::Low,
                        task_type: Some(TaskType::Chore),
                        status: Some(TaskStatus::Done),
                        ..TaskAddParams::default()
                    },
                )
                .unwrap();
                let workspace_id = runtime.base().workspace_id().unwrap();
                runtime
                    .stored()
                    .sqlite_store()
                    .unwrap()
                    .write(|tx| {
                        orbit_core::app::experiment::assign_experiments(
                            tx,
                            &workspace_id,
                            &task.id,
                            orbit_core::app::experiment::AssignmentMode::AdmitEnabled,
                            &|records, _, _| {
                                let record = records
                                    .iter()
                                    .find(|record| record.experiment.id == experiment.id)
                                    .unwrap();
                                let arm_row =
                                    record.arms.iter().find(|row| row.name == arm).unwrap();
                                Ok(vec![ExperimentAssignment {
                                    experiment: experiment.id.clone(),
                                    task_id: task.id.to_string(),
                                    arm: Some(arm.into()),
                                    segment: Some(1),
                                    digest: Some(arm_row.overlay_digest.clone()),
                                    assigned_at,
                                    forced: false,
                                    exclusion_reason: None,
                                }])
                            },
                        )
                    })
                    .unwrap();
                runtime
                    .stored()
                    .stores()
                    .jobs()
                    .insert_job_run(
                        "task_local_pipeline",
                        1,
                        chrono::Utc::now(),
                        Some(json!({ "task_ids": [task.id.to_string()] })),
                        None,
                    )
                    .unwrap();
                runtime
                    .stored().insert_invocation_trace_record(
                        &orbit_core::test_support::fixture_store::contract::InvocationInsertParams {
                            agent_execution_id: None,
                            job_run_id: format!("fixture-{}", task.id),
                            account: None,
                            activity_id: "agent_implement".into(),
                            agent: "codex".into(),
                            provider: None,
                            model: Some("gpt-6.1-sol".into()),
                            task_ids: vec![task.id.to_string()],
                            trace: InvocationTrace {
                                usage: TokenUsage::default(),
                                provider_cost_usd: Some(cost),
                                ..InvocationTrace::default()
                            },
                        },
                    )
                    .unwrap();
                runtime
                    .stored()
                    .sqlite_store()
                    .unwrap()
                    .write(|tx| {
                        tx.landed_diff().put(&LandedDiffStats {
                            workspace_id,
                            task_id: task.id.to_string(),
                            base_commit: format!("{:040x}", seq * 2),
                            landed_commit: format!("{:040x}", seq * 2 + 1),
                            landed_at: chrono::Utc::now(),
                            recorded_at: chrono::Utc::now(),
                            job_run_id: None,
                            source: LandedDiffSource::Landing,
                            crew: None,
                            model: None,
                            complexity: None,
                            task_type: None,
                            code: DiffClassCounts {
                                added: lines,
                                deleted: 0,
                                files: 1,
                            },
                            tests: DiffClassCounts::default(),
                            other: DiffClassCounts::default(),
                            reviewable: Some(ReviewableLines {
                                added: lines,
                                deleted: 0,
                            }),
                        })
                    })
                    .unwrap();
                task.id.to_string()
            };
            // Control 10/100 + 30/50 = 40/150; treatment 2/10 + 9/30 = 11/40.
            measured("control", 10.0, 100);
            measured("control", 30.0, 50);
            measured("treatment", 2.0, 10);
            measured("treatment", 9.0, 30);
            measured("control", 99.0, 0);

            let body = json_ok(server.get(&route(&format!("/{}/readout", experiment.id))));
            let cumulative = &body["cumulative"];
            assert_eq!(cumulative["metric"], json!("cost_per_line"), "{body}");
            for (arm, want) in [("control", 40.0 / 150.0), ("treatment", 11.0 / 40.0)] {
                let points = cumulative["arms"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|entry| entry["arm"] == json!(arm))
                    .unwrap()["points"]
                    .as_array()
                    .unwrap()
                    .clone();
                let last = points.last().unwrap();
                assert_eq!(last["n"], json!(2), "{arm}: {cumulative}");
                let value = last["value"].as_f64().expect("non-null cumulative value");
                assert!((value - want).abs() < 1e-9, "{arm}: {value} != {want}");
            }

            experiment::change_experiment(
                runtime,
                &experiment.id,
                ExperimentChange::Pause,
                ExperimentActor {
                    actor: "cumulative-window-test".into(),
                    reason: None,
                },
            )
            .unwrap();
            let paused = json_ok(server.get(&readout_path));
            let paused_until = chrono::DateTime::parse_from_rfc3339(
                paused["cumulative"]["window"]["until"]
                    .as_str()
                    .expect("paused cumulative window end"),
            )
            .unwrap();
            assert!(
                chrono::Utc::now() - paused_until.with_timezone(&chrono::Utc)
                    < chrono::Duration::seconds(30),
                "paused cumulative window should end at now: {paused}"
            );
            experiment::change_experiment(
                runtime,
                &experiment.id,
                ExperimentChange::Resume,
                ExperimentActor {
                    actor: "cumulative-window-test".into(),
                    reason: None,
                },
            )
            .unwrap();

            let conclusion_at = history_start + chrono::Duration::hours(48);
            let store = fixture.runtime.stored().sqlite_store().unwrap();
            let snapshot = store.read().unwrap();
            let record = snapshot
                .experiment()
                .get("ws_http_fixture", &experiment.id)
                .unwrap()
                .expect("running experiment record");
            let mut concluded = record.experiment.clone();
            concluded.status = "concluded".into();
            concluded.revision += 1;
            concluded.updated_at = conclusion_at;
            let write = ExperimentWrite {
                experiment: concluded.clone(),
                arms: None,
                event: ExperimentEventRow {
                    seq: concluded.revision,
                    kind: "concluded".into(),
                    from_status: Some(record.experiment.status.clone()),
                    to_status: Some("concluded".into()),
                    segment: concluded.segment,
                    actor: "cumulative-window-test".into(),
                    at: conclusion_at,
                    reason: None,
                    detail_json: "{}".into(),
                },
                expected_revision: Some(record.experiment.revision),
                running_limit: None,
            };
            drop(snapshot);
            assert_eq!(
                store
                    .write(|tx| experiment::write_experiment(tx, &write))
                    .unwrap(),
                ExperimentWriteOutcome::Written
            );

            let historical = json_ok(server.get(&readout_path));
            let terminal_at = chrono::DateTime::parse_from_rfc3339(
                historical["experiment"]["terminal_at"]
                    .as_str()
                    .expect("historical terminal timestamp"),
            )
            .unwrap()
            .with_timezone(&chrono::Utc);
            assert!(
                (terminal_at - conclusion_at).num_milliseconds().abs() <= 1,
                "{historical}"
            );
            let until = chrono::DateTime::parse_from_rfc3339(
                historical["cumulative"]["window"]["until"]
                    .as_str()
                    .expect("historical cumulative window end"),
            )
            .unwrap();
            assert_eq!(
                until.with_timezone(&chrono::Utc),
                terminal_at,
                "{historical}"
            );
            for arm in historical["cumulative"]["arms"].as_array().unwrap() {
                for point in arm["points"].as_array().unwrap() {
                    let start = chrono::DateTime::parse_from_rfc3339(
                        point["start"].as_str().expect("cumulative bucket start"),
                    )
                    .unwrap();
                    assert!(
                        start.with_timezone(&chrono::Utc) <= terminal_at,
                        "post-conclusion bucket in {arm}: {historical}"
                    );
                }
            }

            let abandoned_experiment = experiment::create_experiment(
                runtime.stored(),
                "abandoned-cumulative",
                ExperimentDefinitionInput::default(),
                ExperimentActor {
                    actor: "cumulative-window-test".into(),
                    reason: None,
                },
            )
            .unwrap();
            experiment::change_experiment(
                runtime,
                &abandoned_experiment.id,
                ExperimentChange::Abandon,
                ExperimentActor {
                    actor: "cumulative-window-test".into(),
                    reason: None,
                },
            )
            .unwrap();
            let abandoned =
                json_ok(server.get(&route(&format!("/{}/readout", abandoned_experiment.id))));
            assert_eq!(
                abandoned["experiment"]["status"], "abandoned",
                "{abandoned}"
            );
            let abandoned_terminal = chrono::DateTime::parse_from_rfc3339(
                abandoned["experiment"]["terminal_at"]
                    .as_str()
                    .expect("abandoned terminal timestamp"),
            )
            .unwrap();
            let abandoned_until = chrono::DateTime::parse_from_rfc3339(
                abandoned["cumulative"]["window"]["until"]
                    .as_str()
                    .expect("abandoned cumulative window end"),
            )
            .unwrap();
            assert_eq!(abandoned_until, abandoned_terminal, "{abandoned}");
        },
    );
}

/// Pause and resume from the dashboard: an operator moves a running
/// experiment to paused and back through core, each change recording its
/// event with actor `dashboard` and the reason; a session without operator
/// authority is refused before anything changes; and a change the state does
/// not allow is core's refusal, leaving the experiment as it was.
#[test]
fn experiment_pause_and_resume_routes_are_operator_only_and_record_core_events() {
    isolated(
        "experiments::experiment_pause_and_resume_routes_are_operator_only_and_record_core_events",
        || {
            let fixture = Fixture::new();
            let config = fixture.work.join("config.toml");
            let mut text = fs::read_to_string(&config).unwrap_or_default();
            text.push_str("\n[experiments]\nenabled = true\n");
            fs::write(&config, text).unwrap();

            let id = {
                let server = fixture.server(true);
                let mut body = draft();
                body["primary_metric"] = json!("first_pass_acceptance");
                let created = json_ok(server.send("POST", &route(""), body));
                let id = created["id"].as_str().expect("experiment id").to_string();
                let started = json_ok(server.send(
                    "POST",
                    &route(&format!("/{id}/start")),
                    json!({ "reason": "go" }),
                ));
                assert_eq!(started["status"], json!("running"), "{started}");
                id
            };
            let one = route(&format!("/{id}"));
            let pause = route(&format!("/{id}/pause"));
            let resume = route(&format!("/{id}/resume"));

            {
                let agent = fixture.server(false);
                for (path, operation) in
                    [(&pause, "experiment.pause"), (&resume, "experiment.resume")]
                {
                    let denied = error_code(
                        agent.send("POST", path, json!({ "reason": "sneak" })),
                        403,
                        "authorization_denied",
                    );
                    assert_eq!(denied["operation"], json!(operation), "{path}: {denied}");
                }
            }

            let server = fixture.server(true);
            let list = json_ok(server.get(LIST));
            for action in ["pause", "resume"] {
                assert_eq!(
                    list["authoring"][action]["authorized"],
                    json!(true),
                    "{list}"
                );
            }

            let refused = refusal(
                server.send("POST", &resume, json!({ "reason": "early" })),
                400,
            );
            assert_eq!(
                refused,
                "cannot resume experiment `trial`: it is running, and only a paused experiment can resume"
            );

            let paused =
                json_ok(server.send("POST", &pause, json!({ "reason": "hold for review" })));
            assert_eq!(paused["status"], json!("paused"), "{paused}");

            let refused = refusal(
                server.send("POST", &pause, json!({ "reason": "again" })),
                400,
            );
            assert_eq!(
                refused,
                "cannot pause experiment `trial`: it is paused, and only a running experiment can pause"
            );
            assert_eq!(json_ok(server.get(&one))["status"], json!("paused"));

            let resumed = json_ok(server.send("POST", &resume, json!({ "reason": "review done" })));
            assert_eq!(resumed["status"], json!("running"), "{resumed}");

            let shown = json_ok(server.get(&one));
            let summary = shown["events"]
                .as_array()
                .expect("events")
                .iter()
                .map(|event| {
                    (
                        event["kind"].as_str().unwrap_or_default(),
                        event["actor"].as_str().unwrap_or_default(),
                        event["reason"].as_str().unwrap_or_default(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(
                summary,
                [
                    ("created", "dashboard", "first draft"),
                    ("started", "dashboard", "go"),
                    ("paused", "dashboard", "hold for review"),
                    ("resumed", "dashboard", "review done"),
                ],
                "one event per accepted change, refusals record none: {shown}"
            );
        },
    );
}

fn dashboard_rows(
    fixture: &Fixture,
    operation: &str,
    status: AuditEventStatus,
) -> Vec<orbit_types::telemetry::AuditEvent> {
    orbit_core::app::audit::list_audit_events_with_kind(
        fixture.runtime.stored(),
        None,
        None,
        Some(operation.into()),
        Some(status),
        None,
        50,
    )
    .unwrap()
    .into_iter()
    .filter(|event| event.command == "dashboard.operations")
    .collect()
}

fn send_raw(
    server: &super::support::Server,
    method: &str,
    path: &str,
    body: &str,
) -> reqwest::blocking::Response {
    sent(
        method,
        path,
        server
            .request(method, path)
            .header("origin", &server.origin)
            .header("content-type", "application/json")
            .body(body.to_string()),
    )
}

/// Every experiment write is authorized and audited by the experiment app:
/// an operator's write succeeds and records one `dashboard.operations` row;
/// a session without operator authority is refused with a Denied row whether
/// its body is valid or malformed, and the 403 comes before the 400.
#[test]
fn experiment_dashboard_writes_are_authorized_and_audited_by_the_app() {
    isolated(
        "experiments::experiment_dashboard_writes_are_authorized_and_audited_by_the_app",
        || {
            let fixture = Fixture::new();
            let config = fixture.work.join("config.toml");
            let mut text = fs::read_to_string(&config).unwrap_or_default();
            text.push_str("\n[experiments]\nenabled = true\n");
            fs::write(&config, text).unwrap();

            let operator = fixture.server(true);
            let mut body = draft();
            body["primary_metric"] = json!("first_pass_acceptance");
            let created = json_ok(operator.send("POST", &route(""), body));
            let id = created["id"].as_str().expect("experiment id").to_string();
            let one = route(&format!("/{id}"));
            let lifecycle = |verb: &str| route(&format!("/{id}/{verb}"));
            json_ok(operator.send("PATCH", &one, json!({ "reason": "tune" })));
            json_ok(operator.send("POST", &lifecycle("start"), json!({ "reason": "go" })));
            json_ok(operator.send("POST", &lifecycle("pause"), json!({ "reason": "hold" })));
            json_ok(operator.send("POST", &lifecycle("resume"), json!({ "reason": "again" })));
            let concluded =
                json_ok(operator.send("POST", &lifecycle("conclude"), json!({ "reason": "done" })));
            assert_eq!(concluded["status"], json!("concluded"), "{concluded}");

            let operations = [
                "experiment.create",
                "experiment.update",
                "experiment.start",
                "experiment.pause",
                "experiment.resume",
                "experiment.conclude",
            ];
            for operation in operations {
                assert_eq!(
                    dashboard_rows(&fixture, operation, AuditEventStatus::Success).len(),
                    1,
                    "operator {operation} records one admitted row"
                );
                assert!(
                    dashboard_rows(&fixture, operation, AuditEventStatus::Denied).is_empty(),
                    "operator {operation} records no denial"
                );
            }
            // A malformed operator body is the request's fault: no row.
            let malformed = send_raw(&operator, "POST", &lifecycle("conclude"), "{");
            assert_eq!(malformed.status().as_u16(), 400);
            assert_eq!(
                refusal(
                    operator.send("POST", &lifecycle("conclude"), json!({ "reason": " " })),
                    400
                ),
                "conclude needs a reason; it is recorded with the decision"
            );
            for operation in operations {
                assert!(
                    dashboard_rows(&fixture, operation, AuditEventStatus::Denied).is_empty(),
                    "operator {operation} bad bodies record no denial"
                );
            }

            let agent = fixture.server(false);
            let routes = [
                ("POST", route(""), "experiment.create"),
                ("PATCH", one.clone(), "experiment.update"),
                ("POST", lifecycle("start"), "experiment.start"),
                ("POST", lifecycle("pause"), "experiment.pause"),
                ("POST", lifecycle("resume"), "experiment.resume"),
                ("POST", lifecycle("conclude"), "experiment.conclude"),
            ];
            for (method, path, operation) in &routes {
                // A valid body: refused by the app, one Denied row.
                let denied = error_code(
                    agent.send(method, path, json!({ "reason": "sneak" })),
                    403,
                    "authorization_denied",
                );
                assert_eq!(denied["operation"], json!(operation), "{path}: {denied}");
                assert_eq!(
                    dashboard_rows(&fixture, operation, AuditEventStatus::Denied).len(),
                    1,
                    "{operation} valid body"
                );
                // Malformed JSON: 403 before 400, a second Denied row.
                let malformed = send_raw(&agent, method, path, "{");
                assert_eq!(malformed.status().as_u16(), 403, "{operation} malformed");
                assert_eq!(
                    dashboard_rows(&fixture, operation, AuditEventStatus::Denied).len(),
                    2,
                    "{operation} malformed body"
                );
            }
            // A conclude without a reason is also refused before it is bad.
            let blank = agent.send("POST", &lifecycle("conclude"), json!({ "reason": " " }));
            assert_eq!(blank.status().as_u16(), 403);
            assert_eq!(
                dashboard_rows(&fixture, "experiment.conclude", AuditEventStatus::Denied).len(),
                3
            );
            // Nothing the refused sessions sent changed the experiment.
            let shown = json_ok(operator.get(&one));
            assert_eq!(shown["status"], json!("concluded"), "{shown}");
        },
    );
}

#[test]
fn experiment_conclude_validates_arm_and_reason_and_normalizes_winner() {
    isolated(
        "experiments::experiment_conclude_validates_arm_and_reason_and_normalizes_winner",
        || {
            let fixture = Fixture::new();
            let config = fixture.work.join("config.toml");
            let mut text = fs::read_to_string(&config).unwrap_or_default();
            text.push_str("\n[experiments]\nenabled = true\n");
            fs::write(&config, text).unwrap();

            let server = fixture.server(true);
            let start_fresh = |name: &str| {
                let mut body = draft();
                body["name"] = json!(name);
                body["primary_metric"] = json!("first_pass_acceptance");
                let created = json_ok(server.send("POST", &route(""), body));
                let id = created["id"].as_str().expect("experiment id").to_string();
                let started = json_ok(server.send(
                    "POST",
                    &route(&format!("/{id}/start")),
                    json!({ "reason": "start" }),
                ));
                assert_eq!(started["status"], json!("running"), "{started}");
                id
            };
            let task_count = || {
                orbit_core::app::task::list_tasks(fixture.runtime.stored())
                    .unwrap()
                    .len()
            };
            let assert_unchanged = |id: &str, before_tasks: usize| {
                let shown = json_ok(server.get(&route(&format!("/{id}"))));
                assert_eq!(shown["status"], json!("running"), "{shown}");
                assert!(shown["concluded_arm"].is_null(), "{shown}");
                assert!(
                    shown["events"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|event| event["kind"] != "concluded"),
                    "{shown}"
                );
                assert_eq!(task_count(), before_tasks);
            };

            let before_tasks = task_count();

            // Blank arm and blank reason are refused without mutating state.
            let refused_id = start_fresh("conclude-refusals");
            let refused_url = route(&format!("/{refused_id}/conclude"));
            for blank_arm in ["", "   "] {
                let message = refusal(
                    server.send(
                        "POST",
                        &refused_url,
                        json!({ "arm": blank_arm, "reason": "done" }),
                    ),
                    400,
                );
                assert_eq!(message, "`arm` must not be empty");
                assert_unchanged(&refused_id, before_tasks);
            }
            for blank_reason in ["", "   "] {
                let message = refusal(
                    server.send("POST", &refused_url, json!({ "reason": blank_reason })),
                    400,
                );
                assert_eq!(
                    message,
                    "conclude needs a reason; it is recorded with the decision"
                );
                assert_unchanged(&refused_id, before_tasks);
            }

            // Omitted arm and JSON null conclude with no winner or promotion task.
            let omitted_id = start_fresh("conclude-omitted");
            let omitted = json_ok(server.send(
                "POST",
                &route(&format!("/{omitted_id}/conclude")),
                json!({ "reason": "  no winner  " }),
            ));
            assert_eq!(omitted["status"], json!("concluded"), "{omitted}");
            assert!(omitted["concluded_arm"].is_null(), "{omitted}");
            let omitted_event = omitted["events"].as_array().unwrap().last().unwrap();
            assert_eq!(omitted_event["kind"], json!("concluded"));
            assert_eq!(omitted_event["actor"], json!("dashboard"));
            assert_eq!(omitted_event["reason"], json!("no winner"));
            assert!(omitted_event["detail"].get("promotion_task").is_none());
            assert_eq!(task_count(), before_tasks);

            let null_id = start_fresh("conclude-null");
            let nulled = json_ok(server.send(
                "POST",
                &route(&format!("/{null_id}/conclude")),
                json!({ "arm": Value::Null, "reason": "null winner" }),
            ));
            assert_eq!(nulled["status"], json!("concluded"), "{nulled}");
            assert!(nulled["concluded_arm"].is_null(), "{nulled}");
            let null_event = nulled["events"].as_array().unwrap().last().unwrap();
            assert_eq!(null_event["kind"], json!("concluded"));
            assert_eq!(null_event["actor"], json!("dashboard"));
            assert_eq!(null_event["reason"], json!("null winner"));
            assert!(null_event["detail"].get("promotion_task").is_none());
            assert_eq!(task_count(), before_tasks);

            // Trimmed winner and reason keep promotion and response shape.
            let winner_id = start_fresh("conclude-winner");
            let won = json_ok(server.send(
                "POST",
                &route(&format!("/{winner_id}/conclude")),
                json!({ "arm": "  treatment  ", "reason": "  clear win  " }),
            ));
            assert_eq!(won["status"], json!("concluded"), "{won}");
            assert_eq!(won["concluded_arm"], json!("treatment"), "{won}");
            let win_event = won["events"].as_array().unwrap().last().unwrap();
            assert_eq!(win_event["kind"], json!("concluded"));
            assert_eq!(win_event["actor"], json!("dashboard"));
            assert_eq!(win_event["reason"], json!("clear win"));
            assert_eq!(win_event["detail"]["arm"], json!("treatment"));
            let promotion_id = win_event["detail"]["promotion_task"]
                .as_str()
                .expect("promotion task id");
            let promotion = task::get_task(fixture.runtime.stored(), promotion_id).unwrap();
            assert!(
                promotion
                    .title
                    .contains("Promote experiment conclude-winner arm treatment"),
                "{}",
                promotion.title
            );
            assert_eq!(task_count(), before_tasks + 1);
        },
    );
}

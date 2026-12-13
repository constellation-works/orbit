use axum::http::{StatusCode, header};
use orbit_core::app::auto_task::AutoTaskAddParams;
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_types::task::TaskStatus;
use orbit_types::task::{TaskComplexity, TaskPriority, TaskType};
use orbit_types::workflow::{AutoTaskSchedule, AutoTaskTemplate, DedupePolicy, JobRunState};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::sync::Arc;

use super::support::{Fixture, isolated};

fn chore_params(name: &str) -> AutoTaskAddParams {
    AutoTaskAddParams {
        name: name.to_string(),
        description: format!("Definition {name}"),
        schedule: AutoTaskSchedule::every_minutes(60),
        template: AutoTaskTemplate {
            title: format!("Chore {name}"),
            description: "Recurring chore body.".to_string(),
            acceptance_criteria: vec!["The chore is observable.".to_string()],
            task_type: TaskType::Chore,
            tags: vec![],
            required_tools: Vec::new(),
            context_files: Vec::new(),
            priority: TaskPriority::Medium,
            complexity: Some(TaskComplexity::Medium),
            crew: None,
            status: TaskStatus::Backlog,
        },
        dedupe: DedupePolicy::SkipIfOpen,
    }
}

#[test]
fn toggle_denies_a_caller_without_operator_capability() {
    isolated(
        "audit_contracts::toggle_denies_a_caller_without_operator_capability",
        || {
            let fixture = Fixture::new();
            let params = chore_params("nightly");
            let create_url = "/api/auto-tasks/create?workspace=ws_http_fixture";
            let request = json!({
                "name": params.name,
                "description": params.description,
                "schedule": params.schedule,
                "template": params.template,
                "dedupe": params.dedupe,
                "enabled": false,
            });
            {
                let operator = fixture.server(true);
                let created = operator.send("POST", create_url, request.clone());
                assert_eq!(created.status(), StatusCode::CREATED);
                let saved =
                    orbit_core::app::auto_task::auto_task_show(fixture.runtime.base(), "nightly")
                        .unwrap()
                        .unwrap();
                assert!(!saved.enabled);
                assert_eq!(saved.schedule, params.schedule);
                assert_eq!(saved.template, params.template);
                assert_eq!(saved.description, params.description);
                assert_eq!(saved.dedupe, params.dedupe);

                let expected = orbit_core::app::auto_task::auto_task_add(&fixture.runtime, params)
                    .unwrap_err();
                let refused = operator.send("POST", create_url, request);
                assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
                assert_eq!(
                    refused.json::<Value>().unwrap()["error"],
                    expected.to_string()
                );
                assert_eq!(
                    orbit_core::app::auto_task::auto_task_show(fixture.runtime.base(), "nightly")
                        .unwrap()
                        .unwrap(),
                    saved
                );
            }
            let server = fixture.server(false);
            let response = server.send(
                "POST",
                "/api/auto-tasks/toggle?workspace=ws_http_fixture",
                json!({"name":"nightly","expected_enabled":false,"enabled":true}),
            );
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            let json: Value = response.json().unwrap();
            assert_eq!(json["code"], "authorization_denied");
            assert_eq!(json["operation"], "auto_task.toggle");
            assert!(
                !orbit_core::app::auto_task::auto_task_show(fixture.runtime.base(), "nightly")
                    .unwrap()
                    .unwrap()
                    .enabled
            );
        },
    );
}

#[test]
fn require_localhost_origin_rejects_prefix_match() {
    isolated(
        "audit_contracts::require_localhost_origin_rejects_prefix_match",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            for (index, origin) in ["http://localhost.evil.com", "http://127.0.0.1.evil.com"]
                .into_iter()
                .enumerate()
            {
                let run = fixture.seed_run(
                    &format!("jrun-web-cancel-prefix-{index}"),
                    "web_cancel_prefix",
                    JobRunState::Pending,
                );
                let response = server
                    .request(
                        "POST",
                        &format!("/api/runs/{}/cancel?workspace=ws_http_fixture", run.run_id),
                    )
                    .header("origin", origin)
                    .json(&json!({}))
                    .send()
                    .unwrap();
                assert_eq!(response.status(), StatusCode::FORBIDDEN);
                assert_eq!(
                    orbit_core::app::run::show_job_run(&fixture.runtime, &run.run_id)
                        .unwrap()
                        .state,
                    JobRunState::Pending
                );
            }
        },
    );
}

#[test]
fn require_localhost_origin_rejects_forged_host_get_without_origin() {
    isolated(
        "audit_contracts::require_localhost_origin_rejects_forged_host_get_without_origin",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let response = server
                .request("GET", "/api/tasks?workspace=ws_http_fixture")
                .header("host", "attacker.example:7878")
                .send()
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert_eq!(response.headers()["x-content-type-options"], "nosniff");
            assert_eq!(
                response.json::<Value>().unwrap()["error"],
                "cross-origin requests not allowed"
            );
        },
    );
}

#[test]
fn dashboard_shell_and_assets_validate_host_and_origin() {
    isolated(
        "audit_contracts::dashboard_shell_and_assets_validate_host_and_origin",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            // `origin` is `http://127.0.0.1:<port>`; the approved Host values reuse its port.
            let authority = server.origin.trim_start_matches("http://").to_owned();
            let port = authority.rsplit_once(':').unwrap().1.to_owned();
            for route in ["/", "/static/app.js"] {
                for host in [
                    "attacker.example:7878",
                    "localhost.evil.com",
                    "localhost:not-a-port",
                    "",
                ] {
                    let response = server
                        .request("GET", route)
                        .header("host", host)
                        .send()
                        .unwrap();
                    assert_eq!(
                        response.status(),
                        StatusCode::FORBIDDEN,
                        "{route} with Host {host:?}"
                    );
                    assert_eq!(
                        response.headers()["x-content-type-options"],
                        "nosniff",
                        "{route} with Host {host:?}"
                    );
                }
                for (host, matching_origin, nonmatching_origin) in [
                    (
                        format!("127.0.0.1:{port}"),
                        format!("http://127.0.0.1:{port}"),
                        format!("http://localhost:{port}"),
                    ),
                    (
                        format!("localhost:{port}"),
                        format!("http://localhost:{port}"),
                        format!("http://127.0.0.1:{port}"),
                    ),
                    (
                        format!("[::1]:{port}"),
                        format!("http://[::1]:{port}"),
                        format!("http://localhost:{port}"),
                    ),
                ] {
                    let response = server
                        .request("GET", route)
                        .header("host", &host)
                        .send()
                        .unwrap();
                    assert_eq!(
                        response.status(),
                        StatusCode::OK,
                        "{route} with approved Host {host}"
                    );
                    let headers = response.headers();
                    assert!(
                        headers.contains_key(header::CONTENT_SECURITY_POLICY),
                        "{route} keeps the dashboard CSP"
                    );
                    assert_eq!(headers[header::CACHE_CONTROL], "no-cache", "{route}");
                    assert!(headers.contains_key(header::ETAG), "{route}");

                    let response = server
                        .request("GET", route)
                        .header("host", &host)
                        .header("origin", &matching_origin)
                        .send()
                        .unwrap();
                    assert_eq!(
                        response.status(),
                        StatusCode::OK,
                        "{route} with approved Host {host} and matching Origin {matching_origin}"
                    );

                    for origin in ["null".to_owned(), nonmatching_origin] {
                        let response = server
                            .request("GET", route)
                            .header("host", &host)
                            .header("origin", &origin)
                            .send()
                            .unwrap();
                        assert_eq!(
                            response.status(),
                            StatusCode::FORBIDDEN,
                            "{route} with approved Host {host} and invalid or nonmatching Origin {origin}"
                        );
                    }
                }
            }
            // reqwest always sends Host, so a request without one goes over a raw socket.
            let mut stream = std::net::TcpStream::connect(&authority).unwrap();
            stream
                .write_all(b"GET / HTTP/1.0\r\nConnection: close\r\n\r\n")
                .unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).unwrap();
            assert_eq!(
                reply.split_whitespace().nth(1),
                Some("403"),
                "a request without Host is refused: {reply}"
            );
        },
    );
}

#[test]
fn list_run_events_rejects_path_traversal_id() {
    isolated(
        "audit_contracts::list_run_events_rejects_path_traversal_id",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let response =
                server.get("/api/runs/..%2F..%2Fetc%2Fpasswd/events?workspace=ws_http_fixture");
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        },
    );
}

#[test]
fn dashboard_cancel_requeues_with_reason_by_default_and_can_keep_blocked_state() {
    isolated(
        "audit_contracts::dashboard_cancel_requeues_with_reason_by_default_and_can_keep_blocked_state",
        || {
            let fixture = Fixture::new();
            std::fs::create_dir_all(fixture.runtime.base().paths().repo_root.join("src")).unwrap();
            std::fs::write(
                fixture
                    .runtime
                    .base()
                    .paths()
                    .repo_root
                    .join("src/candidate.rs"),
                "",
            )
            .unwrap();
            let server = fixture.server(true);

            for (run_id, block, expected_status) in [
                ("jrun-web-cancel-backlog", false, TaskStatus::Backlog),
                ("jrun-web-cancel-blocked", true, TaskStatus::Blocked),
            ] {
                let runtime = Arc::new(fixture.runtime.clone());
                let run = fixture.seed_run(run_id, "task_pr_pipeline", JobRunState::Pending);
                let task = task::add_task(
                    &runtime,
                    TaskAddParams {
                        title: "dashboard cancelled task".into(),
                        description: "candidate should remain available".into(),
                        plan: "Resume the candidate after cancellation".into(),
                        context_files: vec!["file:src/candidate.rs".into()],
                        status: Some(TaskStatus::Backlog),
                        priority: TaskPriority::Medium,
                        complexity: TaskComplexity::Low,
                        task_type: Some(TaskType::Bug),
                        ..TaskAddParams::default()
                    },
                )
                .expect("create task");
                task::update_task_as_human(
                    &runtime,
                    &task.id,
                    TaskUpdateParams {
                        status: Some(TaskStatus::InProgress),
                        job_run_id: Some(Some(run.run_id.clone())),
                        ..TaskUpdateParams::default()
                    },
                    "test operator".into(),
                )
                .expect("couple task to run");

                let body = if block {
                    json!({
                        "reason": "preserve this candidate for later",
                        "block": true,
                    })
                } else {
                    json!({"reason": "preserve this candidate for later"})
                };
                let response = server.send(
                    "POST",
                    &format!("/api/runs/{}/cancel?workspace=ws_http_fixture", run.run_id),
                    body,
                );
                assert_eq!(response.status(), StatusCode::OK);
                let response = response.json::<Value>().unwrap();
                assert_eq!(response["outcome"], "cancelled");
                let task_after_cancel =
                    task::get_task(runtime.stored(), &task.id).expect("task after cancel");
                assert_eq!(task_after_cancel.status, expected_status);
                assert_eq!(
                    task_after_cancel.plan,
                    "Resume the candidate after cancellation"
                );
                assert_eq!(
                    task_after_cancel.context_files,
                    vec!["file:src/candidate.rs".to_string()]
                );
                let policy = orbit_core::app::run::read_run_state(runtime.stored(), &run.run_id)
                    .expect("run state")
                    .and_then(|state| state.task_cancellation_policy)
                    .expect("durable cancellation policy");
                assert_eq!(policy.block, block);
                let history =
                    task::get_task_history(runtime.stored(), &task.id).expect("task history");
                let entry = history.last().expect("cancellation history");
                assert_eq!(entry.from_status, Some(TaskStatus::InProgress));
                assert_eq!(entry.to_status, Some(expected_status));
                assert_eq!(
                    entry.event,
                    if block {
                        "workflow_run_failed"
                    } else {
                        "workflow_run_cancelled"
                    }
                );
            }
        },
    );
}

#[test]
fn api_and_static_responses_carry_baseline_security_headers() {
    isolated(
        "audit_contracts::api_and_static_responses_carry_baseline_security_headers",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            for uri in [
                "/api/tasks?workspace=ws_http_fixture",
                "/static/dashboard.css",
                "/no-such-route",
            ] {
                let response = server.get(uri);
                let headers = response.headers();
                assert_eq!(headers["x-content-type-options"], "nosniff", "{uri}");
                assert_eq!(headers["referrer-policy"], "no-referrer", "{uri}");
                assert_eq!(
                    headers["cross-origin-resource-policy"], "same-origin",
                    "{uri}"
                );
            }
            assert!(
                server
                    .get("/static/dashboard.css")
                    .headers()
                    .contains_key("content-security-policy"),
                "static assets keep their CSP"
            );
        },
    );
}

#[test]
fn dashboard_routes_emit_csp() {
    isolated("audit_contracts::dashboard_routes_emit_csp", || {
        let fixture = Fixture::new();
        let server = fixture.server(true);
        let assets = include_str!("../../src/assets.rs");
        let mut routes = vec!["/"];
        for line in assets.lines() {
            let line = line.trim();
            if let Some(route) = line
                .strip_prefix('"')
                .and_then(|s| s.split('"').next())
                .filter(|s| s.starts_with("/static/"))
            {
                routes.push(route);
            }
        }
        // CSS's inline tuple is the only registration not on its own line.
        routes.push("/static/dashboard.css");
        let expected = server.get("/").headers()[header::CONTENT_SECURITY_POLICY].clone();
        let policy = expected.to_str().expect("dashboard CSP is visible ASCII");
        // Structural safety guard: plugin iframe navigation must stay on the
        // dashboard origin, or a sandboxed plugin page could load an external
        // document without the frame controller tearing it down.
        for directive in ["frame-src 'self'", "child-src 'self'"] {
            assert!(
                policy.contains(directive),
                "dashboard CSP must contain `{directive}` so plugin iframe navigation to external origins fails closed"
            );
        }
        for route in routes {
            let response = server.get(route);
            assert_eq!(response.status(), StatusCode::OK, "{route}");
            assert_eq!(
                response.headers().get(header::CONTENT_SECURITY_POLICY),
                Some(&expected),
                "{route} route must emit the dashboard CSP"
            );
        }
    });
}

#[test]
fn force_cancel_exposes_stopped_and_unstopped_local_children() {
    isolated(
        "audit_contracts::force_cancel_exposes_stopped_and_unstopped_local_children",
        || {
            use chrono::Utc;
            use orbit_types::workflow::{ChildDispatch, PipelineState};
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let runtime = Arc::new(fixture.runtime.clone());
            let drain = fixture.seed_run(
                "jrun-web-local-drain",
                "workspace_auto_pipeline",
                orbit_types::workflow::JobRunState::Pending,
            );
            let mut failed = fixture.seed_run(
                "jrun-web-unstopped-child",
                "task_auto_pipeline",
                orbit_types::workflow::JobRunState::Running,
            );
            failed.pid = Some(server.pid());
            runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .write(|tx| {
                    tx.job_run()
                        .put(&runtime.base().workspace_id().unwrap(), &failed, None)
                })
                .unwrap();
            let stopped = fixture.seed_run(
                "jrun-web-stopped-child",
                "task_auto_pipeline",
                orbit_types::workflow::JobRunState::Pending,
            );
            let mut state = PipelineState::new(drain.run_id.clone(), drain.job_id, json!({}));
            for child in [&failed.run_id, &stopped.run_id] {
                state.record_child_dispatch(ChildDispatch::submitted(
                    child.clone(),
                    "task_auto_pipeline".into(),
                    "dispatch".into(),
                    false,
                    true,
                    Utc::now(),
                ));
            }
            orbit_core::app::run::write_run_state(runtime.stored(), &drain.run_id, &state).unwrap();
            let response = server.send(
                "POST",
                &format!(
                    "/api/runs/{}/cancel?workspace=ws_http_fixture",
                    drain.run_id
                ),
                json!({"force":true}),
            );
            assert_eq!(response.status(), StatusCode::OK);
            let body = response.json::<Value>().unwrap();
            assert_eq!(body["outcome"], "cancelled");
            assert_eq!(body["final_state"], "cancelled");
            assert_eq!(body["forced_runs"], json!([stopped.run_id]));
            assert_eq!(body["unstopped_children"][0]["child_run_id"], failed.run_id);
            assert!(
                body["unstopped_children"][0]["reason"]
                    .as_str()
                    .unwrap()
                    .contains("could not confirm")
            );
            assert_eq!(
                orbit_core::app::run::show_job_run(&runtime, &failed.run_id)
                    .unwrap()
                    .state
                    .to_string(),
                "running"
            );
        },
    );
}

//! Dashboard task writes run the core add/update pre-flight and return its
//! warnings, as the CLI and the task tools do. Warnings are identified by the
//! record they name, never by their wording.

use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::test_support::fixture_store;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::JobRunState;
use serde_json::{Value, json};

use super::support::Server;
use super::support::{Fixture, error_code, isolated, json_ok};

const WORKSPACE: &str = "?workspace=ws_http_fixture";

/// The `warnings` a write returned, empty when the key is absent.
fn warnings(body: &Value) -> Vec<String> {
    body.get("warnings")
        .map(|warnings| {
            warnings
                .as_array()
                .expect("warnings array")
                .iter()
                .map(|warning| warning.as_str().expect("warning text").to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn seed(fixture: &Fixture, title: &str, status: TaskStatus) -> String {
    task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: title.to_string(),
            description: format!("Fixture task: {title}."),
            status: Some(status),
            ..Default::default()
        },
    )
    .expect("seed task")
    .id
}

/// A disabled required tool, a parent or dependency this host cannot read
/// and a non-chore task with no `context_files` warn on add; an unreadable
/// dependency warns on update; the latest task-pilot receipt's blockers warn
/// on approval.
#[test]
fn dashboard_task_writes_return_the_core_preflight_warnings() {
    isolated(
        "task_writes::dashboard_task_writes_return_the_core_preflight_warnings",
        || {
            let fixture = Fixture::new();
            let required_tool = "orbit.search";
            orbit_core::adapter::command::disable_tool(fixture.runtime.host(), required_tool)
                .expect("disable required tool");
            let server = fixture.server(true);

            let created = json_ok(server.send(
                "POST",
                &format!("/api/tasks{WORKSPACE}"),
                json!({
                    "title": "Feature filed without scope",
                    "description": "Exercises the add pre-flight.",
                    "complexity": "low",
                    "task_type": "feature",
                    "required_tools": [required_tool],
                    "parent_id": "EXT-99999",
                    "dependencies": ["EXT-99998"],
                }),
            ));
            let added = warnings(&created);
            assert_eq!(added.len(), 4, "{created}");
            for named in [required_tool, "EXT-99999", "EXT-99998", "context_files"] {
                assert!(
                    added.iter().any(|warning| warning.contains(named)),
                    "a warning names `{named}`: {created}"
                );
            }

            let chore_without_scope = json_ok(server.send(
                "POST",
                &format!("/api/tasks{WORKSPACE}"),
                json!({
                    "title": "Chore filed without scope",
                    "description": "Exercises missing-context warnings for the default task type.",
                    "complexity": "low",
                }),
            ));
            let chore_warnings = warnings(&chore_without_scope);
            assert_eq!(chore_warnings.len(), 1, "{chore_without_scope}");
            assert!(
                chore_warnings[0].contains("context_files"),
                "a default chore warns about missing context: {chore_without_scope}"
            );

            let clean = json_ok(server.send(
                "POST",
                &format!("/api/tasks{WORKSPACE}"),
                json!({
                    "title": "No-diff chore without scope",
                    "description": "Exercises a clean add that needs no file scope.",
                    "complexity": "low",
                    "tags": ["no-diff-expected"],
                }),
            ));
            assert!(clean.get("warnings").is_none(), "{clean}");
            let id = clean["id"].as_str().expect("task id").to_string();

            let updated = json_ok(server.send(
                "PATCH",
                &format!("/api/tasks/{id}{WORKSPACE}"),
                json!({ "dependencies": ["EXT-99997"] }),
            ));
            let update_warnings = warnings(&updated);
            assert_eq!(update_warnings.len(), 1, "{updated}");
            assert!(update_warnings[0].contains("EXT-99997"), "{updated}");

            let blocker = "Await operator credentials before executing the repair";
            task::update_task_as_human(
                &fixture.runtime,
                &id,
                TaskUpdateParams {
                    comment: Some(format!(
                        "operation_id={}\n{}",
                        "a".repeat(64),
                        json!({"assessment": {"blocked_by": [blocker]}})
                    )),
                    ..Default::default()
                },
                "task-pilot".to_string(),
            )
            .expect("record pilot receipt");
            let approved = json_ok(server.send(
                "POST",
                &format!("/api/tasks/{id}/approve{WORKSPACE}"),
                json!({}),
            ));
            assert_eq!(approved["status"], json!("backlog"), "{approved}");
            assert!(
                warnings(&approved)
                    .iter()
                    .any(|warning| warning.contains(blocker)),
                "approval returns the pilot blocker: {approved}"
            );
        },
    );
}

/// A creation or readiness-field write that leaves the task in the
/// backlog with no footprint warns on the dashboard too: the warning is
/// the task's own backlog readiness gap with its fix. Metadata writes do
/// not repeat it.
#[test]
fn dashboard_backlog_writes_without_context_warn_about_the_missing_file_lock() {
    isolated(
        "task_writes::dashboard_backlog_writes_without_context_warn_about_the_missing_file_lock",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let footprint_warning = |task: &Value| -> Value {
                let gaps = task["readiness"]["gaps"]
                    .as_array()
                    .expect("readiness gaps");
                let gap = gaps
                    .iter()
                    .find(|gap| gap["code"] == json!("missing_context_files"))
                    .unwrap_or_else(|| panic!("missing_context_files gap: {task}"));
                json!([format!(
                    "{} Fix: {}.",
                    gap["message"].as_str().expect("gap message"),
                    gap["fix"].as_str().expect("gap fix")
                )])
            };

            let created = json_ok(server.send(
                "POST",
                &format!("/api/tasks{WORKSPACE}"),
                json!({
                    "title": "Backlog work",
                    "description": "Filed straight into the backlog.",
                    "complexity": "low",
                    "status": "backlog",
                }),
            ));
            assert_eq!(
                created["warnings"],
                footprint_warning(&created),
                "{created}"
            );

            let id = created["id"].as_str().expect("task id");
            let updated = json_ok(server.send(
                "PATCH",
                &format!("/api/tasks/{id}{WORKSPACE}"),
                json!({ "priority": "high" }),
            ));
            assert!(updated.get("warnings").is_none(), "{updated}");
            assert_eq!(updated["readiness"], created["readiness"], "{updated}");

            // A subsequent readiness-field write still warns; unrelated
            // writes must not hide a later edit that keeps the
            // missing-context gap.
            let edited = json_ok(server.send(
                "PATCH",
                &format!("/api/tasks/{id}{WORKSPACE}"),
                json!({ "complexity": "medium" }),
            ));
            assert_eq!(edited["warnings"], footprint_warning(&edited), "{edited}");
        },
    );
}

/// `force` stays the dashboard's human override: the lifecycle table refuses
/// reopening a done task, the override applies it and records it, and the
/// write still returns its warnings.
#[test]
fn dashboard_force_still_overrides_the_lifecycle_table() {
    isolated(
        "task_writes::dashboard_force_still_overrides_the_lifecycle_table",
        || {
            let fixture = Fixture::new();
            let id = seed(&fixture, "Delivered work", TaskStatus::Done);
            let server = fixture.server(true);
            let uri = format!("/api/tasks/{id}{WORKSPACE}");

            let refused = server.send("PATCH", &uri, json!({ "status": "backlog" }));
            assert_eq!(refused.status().as_u16(), 400);

            let forced =
                json_ok(server.send("PATCH", &uri, json!({ "status": "backlog", "force": true })));
            assert_eq!(forced["status"], json!("backlog"), "{forced}");
            assert_eq!(warnings(&forced).len(), 1, "{forced}");
            assert!(
                forced["history"]
                    .as_array()
                    .expect("history")
                    .iter()
                    .any(|entry| entry["event"] == json!("forced")),
                "the override is recorded: {forced}"
            );
        },
    );
}

/// A governed status change on a run-owned task returns the structured
/// force-overridable code; `force: true` retries it, records it as forced
/// and leaves the owning run untouched.
#[test]
fn dashboard_status_change_on_a_run_owned_task_offers_the_force_override() {
    isolated(
        "task_writes::dashboard_status_change_on_a_run_owned_task_offers_the_force_override",
        || {
            let fixture = Fixture::new();
            let id = seed(&fixture, "Run-owned status change", TaskStatus::Proposed);
            let run = own_pending(&fixture, &id);
            let server = fixture.server(true);
            let uri = format!("/api/tasks/{id}{WORKSPACE}");

            let refused = server.send("PATCH", &uri, json!({ "status": "backlog" }));
            assert_eq!(refused.status().as_u16(), 400);
            let body: Value = refused.json().expect("error body");
            assert_eq!(body["code"], json!("force_overridable"), "{body}");
            assert_eq!(body["guard"], json!("run_still_owns_task"), "{body}");
            assert_eq!(body["run_id"], json!(run.run_id), "{body}");
            assert_eq!(body["run_state"], json!("pending"), "{body}");
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &id)
                    .expect("task")
                    .status,
                TaskStatus::Proposed,
                "a refused change writes nothing"
            );

            let forced =
                json_ok(server.send("PATCH", &uri, json!({ "status": "backlog", "force": true })));
            assert_eq!(forced["status"], json!("backlog"), "{forced}");
            assert!(
                forced["history"]
                    .as_array()
                    .expect("history")
                    .iter()
                    .any(|entry| entry["event"] == json!("forced")),
                "the override is recorded as forced: {forced}"
            );
            assert_eq!(
                orbit_core::app::run::show_job_run(&fixture.runtime, &run.run_id)
                    .expect("run")
                    .state,
                JobRunState::Pending,
                "forcing does not cancel the owning run"
            );
        },
    );
}

/// Archiving through the archive button refuses a run-owned task with the
/// same structured code, and `force: true` archives it as forced.
#[test]
fn dashboard_archive_of_a_run_owned_task_offers_the_force_override() {
    isolated(
        "task_writes::dashboard_archive_of_a_run_owned_task_offers_the_force_override",
        || {
            let fixture = Fixture::new();
            let id = seed(&fixture, "Run-owned archive", TaskStatus::Backlog);
            let run = own_pending(&fixture, &id);
            let server = fixture.server(true);
            let uri = format!("/api/tasks/{id}/archive{WORKSPACE}");

            let refused = server.send("POST", &uri, json!({}));
            assert_eq!(refused.status().as_u16(), 400);
            let body: Value = refused.json().expect("error body");
            assert_eq!(body["code"], json!("force_overridable"), "{body}");
            assert_eq!(body["guard"], json!("run_still_owns_task"), "{body}");
            assert_eq!(body["run_id"], json!(run.run_id), "{body}");
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &id)
                    .expect("task")
                    .status,
                TaskStatus::Backlog,
                "a refused archive writes nothing"
            );

            let archived = json_ok(server.send("POST", &uri, json!({ "force": true })));
            assert_eq!(archived["ok"], json!(true), "{archived}");
            let task = json_ok(server.get(&format!("/api/tasks/{id}{WORKSPACE}")));
            assert_eq!(task["status"], json!("archived"), "{task}");
            assert!(
                task["history"]
                    .as_array()
                    .expect("history")
                    .iter()
                    .any(|entry| entry["event"] == json!("forced")),
                "the forced archive is recorded as forced: {task}"
            );
            assert_eq!(
                orbit_core::app::run::show_job_run(&fixture.runtime, &run.run_id)
                    .expect("run")
                    .state,
                JobRunState::Pending,
                "forcing does not cancel the owning run"
            );
        },
    );
}

/// The owning-run relaxation of the update context check needs a caller
/// bound to the task's run, calling from a linked worktree of the workspace.
/// The server here is exactly that process: it runs from a linked worktree
/// inside the managed run's environment. A dashboard request is not that
/// run's caller, so a task the run owns still gets the strict check, with its
/// escape named; a handler that took its binding from the server process
/// would relax it.
#[test]
fn dashboard_update_of_a_run_owned_task_keeps_the_strict_context_check() {
    isolated(
        "task_writes::dashboard_update_of_a_run_owned_task_keeps_the_strict_context_check",
        || {
            let fixture = Fixture::new();
            let id = seed(&fixture, "Run-owned task", TaskStatus::Proposed);
            task::update_task_with_identity(
                &fixture.runtime,
                &id,
                TaskUpdateParams {
                    job_run_id: Some(Some("jrun-dashboard-owner".to_string())),
                    ..Default::default()
                },
                None,
                None,
            )
            .expect("bind task to a run");
            let server = fixture.server_in_linked_worktree_of_run(true, "jrun-dashboard-owner");

            let refused = server.send(
                "PATCH",
                &format!("/api/tasks/{id}{WORKSPACE}"),
                json!({ "context_files": ["file:src/not_yet.rs"] }),
            );
            assert_eq!(refused.status().as_u16(), 400);
            let refused: Value = refused.json().expect("error body");
            let error = refused["error"].as_str().expect("error message");
            assert!(
                error.contains("file:src/not_yet.rs") && error.contains("allow_missing_context"),
                "{refused}"
            );
            assert!(
                task::get_task(fixture.runtime.stored(), &id)
                    .expect("task")
                    .context_files
                    .is_empty()
            );
        },
    );
}

/// Operator approval refuses while a non-terminal local run lists the task in
/// `input.task_ids`, and leaves status, comments, and history unchanged. The
/// task has no `job_run_id` and no execution claim. Once that run is terminal,
/// the same action approves.
#[test]
fn dashboard_approval_refuses_while_a_local_run_owns_the_task() {
    isolated(
        "task_writes::dashboard_approval_refuses_while_a_local_run_owns_the_task",
        || {
            let fixture = Fixture::new();
            let proposed = seed(
                &fixture,
                "Proposed while a run owns it",
                TaskStatus::Proposed,
            );
            let review = seed(&fixture, "Review while a run owns it", TaskStatus::Backlog);
            task::update_task_as_human(
                &fixture.runtime,
                &review,
                TaskUpdateParams {
                    status: Some(TaskStatus::InProgress),
                    ..Default::default()
                },
                "dashboard-fixture".to_string(),
            )
            .expect("move the review fixture to in-progress");
            task::update_task_as_human(
                &fixture.runtime,
                &review,
                TaskUpdateParams {
                    status: Some(TaskStatus::Review),
                    execution_summary: Some("Delivered for review.".to_string()),
                    ..Default::default()
                },
                "dashboard-fixture".to_string(),
            )
            .expect("move the review fixture to review");

            let mut proposed_run = own_pending(&fixture, &proposed);
            let mut review_run = own_pending(&fixture, &review);
            for id in [&proposed, &review] {
                let task = task::get_task(fixture.runtime.stored(), id).expect("task");
                assert!(task.job_run_id.is_none(), "{id}");
                assert!(
                    task::inspect_execution_claims(fixture.runtime.stored())
                        .expect("claims")
                        .iter()
                        .all(|inspection| inspection.claim.task_id != *id),
                    "{id} has an execution claim"
                );
            }

            let server = fixture.server(true);
            assert_approval_refused(&server, &proposed, &proposed_run.run_id);
            assert_approval_refused(&server, &review, &review_run.run_id);

            proposed_run.state = JobRunState::Cancelled;
            review_run.state = JobRunState::Success;
            fixture.save_run(&proposed_run);
            fixture.save_run(&review_run);

            let approved = json_ok(server.send(
                "POST",
                &format!("/api/tasks/{proposed}/approve{WORKSPACE}"),
                json!({}),
            ));
            assert_eq!(approved["status"], json!("backlog"), "{approved}");
            let done = json_ok(server.send(
                "POST",
                &format!("/api/tasks/{review}/approve{WORKSPACE}"),
                json!({}),
            ));
            assert_eq!(done["status"], json!("done"), "{done}");
        },
    );
}

#[test]
fn dashboard_approval_preserves_open_revision_decisions() {
    isolated(
        "task_writes::dashboard_approval_preserves_open_revision_decisions",
        || {
            use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
            use orbit_types::task::{
                DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest,
            };
            let fixture = Fixture::new();
            let proposed = seed(&fixture, "Decision on proposal", TaskStatus::Proposed);
            let review = seed(&fixture, "Decision on review", TaskStatus::Backlog);
            for status in [TaskStatus::InProgress, TaskStatus::Review] {
                task::update_task_as_human(
                    &fixture.runtime,
                    &review,
                    TaskUpdateParams {
                        status: Some(status),
                        execution_summary: Some("Delivered for review.".into()),
                        ..Default::default()
                    },
                    "dashboard-fixture".into(),
                )
                .expect("move review fixture");
            }
            let server = fixture.server(true);
            for id in [&proposed, &review] {
                let task = task::get_task(fixture.runtime.stored(), id).expect("task");
                let request = DecisionRequest::new(
                    id.clone(),
                    DecisionGate::AgentRequest,
                    vec![
                        DecisionAnswer {
                            id: "approve".into(),
                            label: "Approve".into(),
                            consequence: "Accept".into(),
                            option: None,
                            risk_tier: Default::default(),
                            acts: Vec::new(),
                        },
                        DecisionAnswer {
                            id: "reject".into(),
                            label: "Reject".into(),
                            consequence: "Decline".into(),
                            option: None,
                            risk_tier: Default::default(),
                            acts: Vec::new(),
                        },
                    ],
                    DecisionBinding::for_task(&task, None),
                    "agent_request".into(),
                    chrono::Utc::now(),
                );
                orbit_core::test_support::EngineHost::new(&fixture.runtime)
                    .apply_task_automation_update(
                        id,
                        TaskAutomationUpdate {
                            append_history: vec![request.history_entry("system")],
                            ..Default::default()
                        },
                    )
                    .expect("record decision");
                let path = format!("/api/tasks/{id}{WORKSPACE}");
                let before = json_ok(server.get(&path));
                assert_eq!(
                    before["open_decisions"][0]["binding"]["kind"],
                    "task_revision"
                );
                let listed = json_ok(server.get(&format!("/api/tasks{WORKSPACE}")));
                let row = listed["items"]
                    .as_array()
                    .expect("items")
                    .iter()
                    .find(|row| row["id"] == *id)
                    .expect("task row");
                assert_eq!(row["open_decisions"][0]["id"], request.id);
                let refused = server.send(
                    "POST",
                    &format!("/api/tasks/{id}/approve{WORKSPACE}"),
                    json!({"comment":"must not persist"}),
                );
                assert!(!refused.status().is_success());
                let body: Value = refused.json().expect("refusal");
                let error = body["error"].as_str().expect("error");
                assert!(
                    error.contains(&request.id) && error.to_lowercase().contains("answer"),
                    "{body}"
                );
                let after = json_ok(server.get(&path));
                for field in ["status", "comments", "history"] {
                    assert_eq!(after[field], before[field], "{field}");
                }
            }
            let plain = seed(&fixture, "No decision", TaskStatus::Proposed);
            let approved = json_ok(server.send(
                "POST",
                &format!("/api/tasks/{plain}/approve{WORKSPACE}"),
                json!({}),
            ));
            assert_eq!(approved["status"], "backlog");
        },
    );
}

fn own_pending(fixture: &Fixture, task_id: &str) -> orbit_types::workflow::JobRun {
    let mut run = fixture.seed_run(
        &format!("jrun-owner-{task_id}"),
        "fixture",
        JobRunState::Pending,
    );
    run.input = Some(json!({ "task_ids": [task_id] }));
    fixture.save_run(&run);
    run
}

fn assert_approval_refused(server: &Server, id: &str, run_id: &str) {
    let path = format!("/api/tasks/{id}{WORKSPACE}");
    let before = json_ok(server.get(&path));
    let refused = server.send(
        "POST",
        &format!("/api/tasks/{id}/approve{WORKSPACE}"),
        json!({
            "comment": "must not persist",
            "note": "must not persist",
        }),
    );
    assert_eq!(refused.status().as_u16(), 400);
    let body: Value = refused.json().expect("error body");
    let error = body["error"].as_str().expect("error message");
    assert!(
        error.contains(run_id),
        "dashboard approval must name owning run {run_id}: {body}"
    );
    let after = json_ok(server.get(&path));
    assert_eq!(after["status"], before["status"], "{after}");
    assert_eq!(after["comments"], before["comments"], "{after}");
    assert_eq!(after["history"], before["history"], "{after}");
}

/// PATCH rejects an unknown decision atomically and shares the core storage contract.
#[test]
fn dashboard_pr_status_admission() {
    isolated("task_writes::dashboard_pr_status_admission", || {
        let fixture = Fixture::new();
        let id = seed(&fixture, "Review decision admission", TaskStatus::Proposed);
        let server = fixture.server(true);
        let uri = format!("/api/tasks/{id}{WORKSPACE}");
        let before = json_ok(server.get(&uri));
        let refused = server.send(
            "PATCH",
            &uri,
            json!({
                "pr_status": "aproved", "title": "must not persist", "comment": "must not persist"
            }),
        );
        assert_eq!(refused.status().as_u16(), 400);
        let body: Value = refused.json().unwrap();
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("unknown PR status 'aproved'"),
            "{body}"
        );
        let after = json_ok(server.get(&uri));
        for field in ["title", "pr_status", "comments", "history"] {
            assert_eq!(after[field], before[field], "{field}");
        }
        for value in [
            "approve",
            "approved",
            "request-changes",
            "request_changes",
            "changes-requested",
            "changes_requested",
            " APPROVED ",
            " ApPrOvEd ",
            " ReQuEsT-ChAnGeS ",
            "",
            "   ",
        ] {
            if value.trim().is_empty() {
                json_ok(server.send("PATCH", &uri, json!({"pr_status": "approve"})));
            }
            json_ok(server.send("PATCH", &uri, json!({"pr_status": value})));
            let expected = (!value.trim().is_empty()).then_some(value.trim());
            assert_eq!(
                json_ok(server.get(&uri))["pr_status"],
                json!(expected),
                "{value:?}"
            );
        }
        json_ok(server.send("PATCH", &uri, json!({"pr_status": "approve"})));
        json_ok(server.send("PATCH", &uri, json!({"pr_status": null})));
        assert!(json_ok(server.get(&uri))["pr_status"].is_null());
    });
}

/// The dashboard lists a task's open decision request and answers it
/// through the same core apply step as the CLI: the chosen block-triage
/// option lands as a human comment, the task returns to backlog, and the
/// request reads `answered`. A second answer is refused.
#[test]
fn dashboard_answers_a_decision_request_as_human() {
    isolated(
        "task_writes::dashboard_answers_a_decision_request_as_human",
        || {
            use orbit_core::test_support::fixture_engine::RunLifecycle;
            use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
            use orbit_types::task::{
                DecisionAnswer, DecisionBinding, DecisionGate, DecisionOption, DecisionRequest,
                DecisionRewrite,
            };

            let fixture = Fixture::new();
            let id = seed(&fixture, "Blocked awaiting a decision", TaskStatus::Blocked);
            let history = task::get_task_history(fixture.runtime.stored(), &id).unwrap();
            let blocked_at = history
                .iter()
                .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
                .expect("seeded blocked task records its block")
                .at;
            let request = DecisionRequest::new(
                id.clone(),
                DecisionGate::BlockTriage,
                vec![
                    DecisionAnswer {
                        risk_tier: Default::default(),
                        id: "1".to_string(),
                        label: "Drop criterion 2".to_string(),
                        consequence: "the old API stays retired".to_string(),
                        option: Some(DecisionOption {
                            summary: "Drop criterion 2".to_string(),
                            rewrite: Some(DecisionRewrite {
                                description: None,
                                acceptance_criteria: Some(vec!["Recovered.".to_string()]),
                            }),
                            action: None,
                        }),
                        acts: Vec::new(),
                    },
                    DecisionAnswer {
                        risk_tier: Default::default(),
                        id: "dismiss".to_string(),
                        label: "Dismiss".to_string(),
                        consequence: "Leave blocked, stop asking for this episode.".to_string(),
                        option: None,
                        acts: Vec::new(),
                    },
                ],
                DecisionBinding::BlockEpisode {
                    episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
                },
                "block_triage".to_string(),
                chrono::Utc::now(),
            );
            let request_id = request.id.clone();
            orbit_core::test_support::EngineHost::new(&fixture.runtime)
                .apply_task_automation_update(
                    &id,
                    TaskAutomationUpdate {
                        append_history: vec![request.history_entry("system")],
                        ..Default::default()
                    },
                )
                .expect("record the decision request");

            let server = fixture.server(true);
            let listed = json_ok(server.get(&format!("/api/decisions{WORKSPACE}")));
            assert_eq!(listed["total"], 1, "{listed}");
            assert_eq!(listed["items"][0]["id"], request_id);
            assert_eq!(listed["items"][0]["state"], "open");
            // The dashboard shows each option's meaning from this read, since the
            // task detail's `open_decisions` carries answer ids only.
            let for_task =
                json_ok(server.get(&format!("/api/decisions?task_id={id}&{}", &WORKSPACE[1..])));
            assert_eq!(for_task["items"][0]["answers"][0]["id"], "1", "{for_task}");
            assert_eq!(
                for_task["items"][0]["answers"][0]["label"],
                "Drop criterion 2"
            );
            assert_eq!(
                for_task["items"][0]["answers"][0]["consequence"],
                "the old API stays retired"
            );
            assert_eq!(for_task["items"][0]["answers"][1]["label"], "Dismiss");

            let detail = json_ok(server.get(&format!("/api/tasks/{id}{WORKSPACE}")));
            assert_eq!(detail["open_decisions"][0]["id"], request_id, "{detail}");
            assert_eq!(detail["open_decisions"][0]["gate"], "block_triage");

            // Answering is the operator session's: the read says so to each
            // session, and the write is refused without it.
            let may_answer = |server: &Server| {
                let shown = json_ok(server.get(&format!("/api/decisions/{request_id}{WORKSPACE}")));
                shown["capabilities"]["decision_answer"].clone()
            };
            assert_eq!(
                may_answer(&server),
                json!({"authorized": true, "reason": null})
            );
            let plain = fixture.server(false);
            let withheld = may_answer(&plain);
            assert_eq!(withheld["authorized"], false, "{withheld}");
            assert!(
                withheld["reason"]
                    .as_str()
                    .unwrap()
                    .contains("orbit web serve --operator"),
                "{withheld}"
            );
            let denied = error_code(
                plain.send(
                    "POST",
                    &format!("/api/decisions/{request_id}/answer{WORKSPACE}"),
                    json!({"answer": "1"}),
                ),
                403,
                "authorization_denied",
            );
            assert_eq!(denied["operation"], "decision.answer", "{denied}");
            let unchanged = json_ok(plain.get(&format!("/api/tasks/{id}{WORKSPACE}")));
            for field in ["status", "comments", "history", "open_decisions"] {
                assert_eq!(unchanged[field], detail[field], "{field} is as it was");
            }

            let answered = json_ok(server.send(
                "POST",
                &format!("/api/decisions/{request_id}/answer{WORKSPACE}"),
                json!({"answer": "1", "note": "Criterion 2 goes."}),
            ));
            assert_eq!(answered["request"]["state"], "answered", "{answered}");
            assert_eq!(answered["request"]["resolution"]["answer_id"], "1");
            assert_eq!(answered["request"]["resolution"]["answered_by"], "human");

            let after = json_ok(server.get(&format!("/api/tasks/{id}{WORKSPACE}")));
            assert_eq!(after["status"], "backlog", "{after}");
            assert!(
                after["open_decisions"].is_null(),
                "the answered request leaves open_decisions: {after}"
            );
            assert!(
                after["comments"].as_array().unwrap().iter().any(|comment| {
                    comment["by"] == "human"
                        && comment["message"]
                            .as_str()
                            .unwrap_or_default()
                            .starts_with("Decision answer:")
                }),
                "the answer lands as a human comment: {after}"
            );

            let refused = server.send(
                "POST",
                &format!("/api/decisions/{request_id}/answer{WORKSPACE}"),
                json!({"answer": "1"}),
            );
            assert!(
                !refused.status().is_success(),
                "a second answer is refused: {}",
                refused.status()
            );
            let still = json_ok(server.get(&format!("/api/tasks/{id}{WORKSPACE}")));
            assert_eq!(
                still["comments"], after["comments"],
                "the refusal changed nothing"
            );
            assert_eq!(
                still["history"], after["history"],
                "the refusal changed nothing"
            );
        },
    );
}

/// ORB-26919: Web status updates stamp `surface: "web"` and the operator
/// session `caller` in task history, accept both legacy payloads without
/// `note`/`surface`/`caller` and hold transitions carrying `note`, write an
/// owner-side `task.mutation` audit row, and load alongside pre-change
/// `events.jsonl` rows that lack the new fields.
#[test]
fn web_status_updates_record_surface_caller_note_audit_and_preserve_legacy_events() {
    isolated(
        "task_writes::web_status_updates_record_surface_caller_note_audit_and_preserve_legacy_events",
        || {
            let fixture = Fixture::new();
            let id = seed(&fixture, "Trace web status move", TaskStatus::Proposed);

            // Append a pre-change event row (no `surface` or `caller` keys)
            // directly to `events.jsonl` to prove older history still loads.
            let registry = fixture_store::maintenance::task_registry::TaskRegistryStore::open(
                &fixture_store::maintenance::task_registry::task_registry_path(
                    &fixture.runtime.base().global_root(),
                ),
            )
            .expect("open task registry");
            let events_path = registry
                .find_task_binding(&id)
                .expect("read task binding")
                .expect("task binding")
                .canonical_path
                .join("events.jsonl");
            let mut raw_events =
                std::fs::read_to_string(&events_path).expect("read seeded events.jsonl");
            if !raw_events.ends_with('\n') {
                raw_events.push('\n');
            }
            raw_events.push_str(
                &serde_json::to_string(&json!({
                    "schema_version": 1,
                    "event_id": "evt-legacy-pre-26919",
                    "at": "2026-11-01T00:00:00Z",
                    "by": "human:legacy",
                    "type": "status_changed",
                    "note": "legacy pre-change transition",
                    "from_status": "proposed",
                    "to_status": "proposed"
                }))
                .expect("serialize legacy event"),
            );
            raw_events.push('\n');
            std::fs::write(&events_path, raw_events).expect("append legacy event");

            let server = fixture.server(true);
            let uri = format!("/api/tasks/{id}{WORKSPACE}");

            // 1. Client payload without `note` / `surface` / `caller` is accepted.
            let backlog =
                json_ok(server.send("PATCH", &uri, json!({ "status": "backlog", "force": true })));
            assert_eq!(backlog["status"], json!("backlog"), "{backlog}");

            // 2. Hold move to `blocked` carrying `note` records `surface`,
            //    `caller` (`web-operator-...`), and `note` in history.
            let hold_note = "Holding for upstream contract verification";
            let blocked = json_ok(server.send(
                "PATCH",
                &uri,
                json!({ "status": "blocked", "note": hold_note }),
            ));
            assert_eq!(blocked["status"], json!("blocked"), "{blocked}");

            let history = blocked["history"].as_array().expect("history array");
            let legacy = history
                .iter()
                .find(|entry| entry["by"] == json!("human:legacy"))
                .unwrap_or_else(|| panic!("legacy event missing: {blocked}"));
            assert!(legacy.get("surface").is_none(), "{legacy}");
            assert!(legacy.get("caller").is_none(), "{legacy}");

            let hold_entry = history
                .iter()
                .rev()
                .find(|entry| {
                    entry["event"] == json!("status_changed")
                        && entry["to_status"] == json!("blocked")
                })
                .unwrap_or_else(|| panic!("blocked status_changed entry missing: {blocked}"));
            assert_eq!(hold_entry["surface"], json!("web"), "{hold_entry}");
            let web_caller = hold_entry["caller"]
                .as_str()
                .unwrap_or_else(|| panic!("web caller missing: {hold_entry}"));
            assert!(
                web_caller.starts_with("web-operator-"),
                "unexpected web caller `{web_caller}`: {hold_entry}"
            );
            assert_eq!(hold_entry["note"], json!(hold_note), "{hold_entry}");

            // `note` without `status` is rejected cleanly as 400.
            let invalid_note = server.send("PATCH", &uri, json!({ "note": "orphan note" }));
            assert_eq!(invalid_note.status().as_u16(), 400);
            let body: Value = invalid_note.json().unwrap();
            assert!(
                body["error"].as_str().unwrap().contains(
                    "`note` requires a status change; use `comment` for free-form discussion"
                ),
                "{body}"
            );
            let unchanged = server.send(
                "PATCH",
                &uri,
                json!({ "status": "blocked", "note": "orphan note" }),
            );
            assert_eq!(unchanged.status().as_u16(), 400);
            let body: Value = unchanged.json().unwrap();
            assert!(
                body["error"].as_str().unwrap().contains(
                    "`note` requires a status change; use `comment` for free-form discussion"
                ),
                "{body}"
            );

            // 3. Owning host recorded `task.mutation` audit rows for the web writes.
            let audits = orbit_core::app::audit::list_audit_events(
                fixture.runtime.stored(),
                None,
                Some("task.mutation".to_string()),
                None,
                None,
                20,
            )
            .expect("list task.mutation audit rows");
            let task_audits = audits
                .iter()
                .filter(|event| event.target_id.as_deref() == Some(id.as_str()))
                .collect::<Vec<_>>();
            assert_eq!(task_audits.len(), 4, "{audits:?}");
            for row in &task_audits {
                assert_eq!(row.command, "task.mutation");
                assert_eq!(row.subcommand.as_deref(), Some("update"));
                assert_eq!(row.target_type.as_deref(), Some("task"));
                assert_eq!(row.origin_session_id.as_deref(), Some(web_caller));
                let args: Value =
                    serde_json::from_str(row.arguments_json.as_deref().expect("arguments_json"))
                        .expect("parse arguments_json");
                assert_eq!(args["surface"], json!("web"), "{args}");
                assert_eq!(args["caller"], json!(web_caller), "{args}");
            }
        },
    );
}

/// Every history event that changed the task's status, oldest first.
fn status_events(body: &Value) -> Vec<&Value> {
    body["history"]
        .as_array()
        .expect("history")
        .iter()
        .filter(|entry| {
            !entry["from_status"].is_null() && entry["from_status"] != entry["to_status"]
        })
        .collect()
}

fn record_pilot_blocker(fixture: &Fixture, id: &str, blocker: &str) {
    task::update_task_as_human(
        &fixture.runtime,
        id,
        TaskUpdateParams {
            comment: Some(format!(
                "operation_id={}\n{}",
                "a".repeat(64),
                json!({"assessment": {"blocked_by": [blocker]}})
            )),
            ..Default::default()
        },
        "task-pilot".to_string(),
    )
    .expect("record pilot receipt");
}

/// Moving a proposal to the backlog through `PATCH` is its approval: it is
/// recorded as one, with the caller's note, and returns the pilot's blockers.
/// Forced and human-crew moves keep their own record, as do moves from any
/// other status.
#[test]
fn dashboard_status_write_to_backlog_records_the_proposal_approval() {
    isolated(
        "task_writes::dashboard_status_write_to_backlog_records_the_proposal_approval",
        || {
            use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
            use orbit_types::task::{
                DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest,
            };
            let fixture = Fixture::new();
            std::fs::write(
                fixture.work.join("config.toml"),
                "[crews.ops]\nkind = \"human\"\ndescription = \"Operator work\"\n",
            )
            .expect("human crew config");
            // The fixture's agent envelope would make the writer an agent; the
            // human-crew row needs the person at the dashboard.
            let server = fixture.server_with_envs(
                true,
                &[
                    ("ORBIT_AGENT_NAME", std::ffi::OsStr::new("")),
                    ("ORBIT_AGENT_MODEL", std::ffi::OsStr::new("")),
                    ("ORBIT_ACTOR", std::ffi::OsStr::new("human:fixture")),
                ],
            );
            let patch = |id: &str, body: Value| {
                json_ok(server.send("PATCH", &format!("/api/tasks/{id}{WORKSPACE}"), body))
            };
            let blocker = "Await operator credentials before executing the repair";
            let blocker_warning = format!("Task-pilot blocker: {blocker}");
            let blockers = |body: &Value| {
                warnings(body)
                    .into_iter()
                    .filter(|warning| warning.starts_with("Task-pilot blocker:"))
                    .collect::<Vec<_>>()
            };

            // The approval takes the caller's note and field edits.
            let blocked_by = seed(&fixture, "Blocked proposal", TaskStatus::Proposed);
            record_pilot_blocker(&fixture, &blocked_by, blocker);
            let approved = patch(
                &blocked_by,
                json!({"status": "backlog", "note": "Ship it", "title": "Edited on approval"}),
            );
            assert_eq!(approved["status"], "backlog", "{approved}");
            assert_eq!(approved["title"], "Edited on approval", "{approved}");
            assert_eq!(
                blockers(&approved),
                [blocker_warning.as_str()],
                "{approved}"
            );
            // The blocker, and the empty footprint once.
            assert_eq!(warnings(&approved).len(), 2, "{approved}");
            let events = status_events(&approved);
            assert_eq!(events.len(), 1, "{approved}");
            assert_eq!(events[0]["event"], "proposal_approved", "{approved}");
            assert_eq!(events[0]["note"], "Ship it", "{approved}");

            let clean = seed(&fixture, "Clean proposal", TaskStatus::Proposed);
            let approved = patch(&clean, json!({"status": "backlog"}));
            assert!(blockers(&approved).is_empty(), "{approved}");
            assert_eq!(warnings(&approved).len(), 1, "{approved}");
            assert_eq!(status_events(&approved)[0]["event"], "proposal_approved");

            let forced_task = seed(&fixture, "Forced proposal", TaskStatus::Proposed);
            record_pilot_blocker(&fixture, &forced_task, blocker);
            let forced = patch(&forced_task, json!({"status": "backlog", "force": true}));
            assert_eq!(status_events(&forced)[0]["event"], "forced", "{forced}");
            assert!(blockers(&forced).is_empty(), "{forced}");

            let human = seed(&fixture, "Human crew proposal", TaskStatus::Proposed);
            record_pilot_blocker(&fixture, &human, blocker);
            patch(&human, json!({"crew": "ops"}));
            let moved = patch(&human, json!({"status": "backlog"}));
            let event = status_events(&moved)[0];
            assert_eq!(event["event"], "forced", "{moved}");
            assert!(
                event["note"].as_str().expect("bypass note").contains("ops"),
                "{moved}"
            );
            assert!(blockers(&moved).is_empty(), "{moved}");

            // An open revision-bound decision is the Approve control's
            // refusal, not the status write's.
            let decided = seed(&fixture, "Decision on proposal", TaskStatus::Proposed);
            let answer = |id: &str| DecisionAnswer {
                id: id.into(),
                label: id.into(),
                consequence: id.into(),
                option: None,
                risk_tier: Default::default(),
                acts: Vec::new(),
            };
            let request = DecisionRequest::new(
                decided.clone(),
                DecisionGate::AgentRequest,
                vec![answer("approve"), answer("reject")],
                DecisionBinding::for_task(
                    &task::get_task(fixture.runtime.stored(), &decided).expect("task"),
                    None,
                ),
                "agent_request".into(),
                chrono::Utc::now(),
            );
            orbit_core::test_support::EngineHost::new(&fixture.runtime)
                .apply_task_automation_update(
                    &decided,
                    TaskAutomationUpdate {
                        append_history: vec![request.history_entry("system")],
                        ..Default::default()
                    },
                )
                .expect("record decision");
            let approved = patch(&decided, json!({"status": "backlog"}));
            assert_eq!(status_events(&approved)[0]["event"], "proposal_approved");

            for from in [TaskStatus::Blocked, TaskStatus::Someday] {
                let id = seed(&fixture, "Returning work", from);
                record_pilot_blocker(&fixture, &id, blocker);
                let moved = patch(&id, json!({"status": "backlog"}));
                assert_eq!(
                    status_events(&moved)[0]["event"],
                    "status_changed",
                    "{moved}"
                );
                assert!(blockers(&moved).is_empty(), "{moved}");
            }

            // The operator's start stays a plain update.
            let started = seed(&fixture, "Operator start", TaskStatus::Backlog);
            let moved = patch(&started, json!({"status": "in-progress", "plan": "Do it."}));
            assert_eq!(
                status_events(&moved)[0]["event"],
                "status_changed",
                "{moved}"
            );
        },
    );
}

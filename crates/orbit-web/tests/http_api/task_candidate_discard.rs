use chrono::Utc;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::test_support::fixture_engine::RunLifecycle;
use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
use orbit_types::task::TaskStatus;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::PipelineState;
use orbit_types::workflow::{JobRun, JobRunState, JobTargetType};
use serde_json::{Value, json};

use super::support::{Fixture, error_code, isolated, run_step, save_record_step};

fn task(fixture: &Fixture, status: TaskStatus, title: &str) -> String {
    task::add_task(
        fixture.runtime.run(),
        TaskAddParams {
            title: title.into(),
            description: "candidate fixture".into(),
            status: Some(status),
            ..Default::default()
        },
    )
    .unwrap()
    .id
}

/// Gives a `Running` run a verified owner: this test process's pid and its start
/// identity token. `started_at` is backdated past the startup grace, so the run
/// stays live because its owner is verified, not because the test is fast.
fn own_running_run(run: &mut JobRun) {
    run.pid = Some(std::process::id());
    run.pid_start_time =
        orbit_common::process::identity::process_start_identity_token(std::process::id());
    run.started_at = Some(Utc::now() - chrono::Duration::seconds(60));
}

fn seed_candidate(fixture: &Fixture, id: &str, name: &str, state: JobRunState) {
    let mut run = fixture.seed_run(name, "task_pr_pipeline", state);
    run.input = Some(json!({"task_id": id, "task_ids": [id]}));
    if state == JobRunState::Running {
        own_running_run(&mut run);
    }
    fixture.save_run(&run);
    let mut pipeline = PipelineState::new(
        run.run_id.clone(),
        run.job_id.clone(),
        run.input.clone().unwrap(),
    );
    pipeline.pipeline["push"] = json!({"branch":"orbit/fixture", "head_sha":"abc"});
    orbit_core::app::run::write_run_state(fixture.runtime.stored(), &run.run_id, &pipeline)
        .unwrap();
}

#[test]
fn discard_candidate_from_open_states_and_refuse_live_run() {
    isolated(
        "task_candidate_discard::discard_candidate_from_open_states_and_refuse_live_run",
        || {
            let fixture = Fixture::new();
            let ids: Vec<_> = [
                TaskStatus::InProgress,
                TaskStatus::Review,
                TaskStatus::Backlog,
            ]
            .into_iter()
            .enumerate()
            .map(|(i, status)| {
                let id = task(&fixture, status, &format!("candidate {i}"));
                seed_candidate(
                    &fixture,
                    &id,
                    &format!("jrun-published-{i}"),
                    JobRunState::Failed,
                );
                id
            })
            .collect();
            // This later delivery stopped at the candidate-resume gate. Held is a
            // terminal job state; it must not be treated as an executing worker.
            let mut held =
                fixture.seed_run("jrun-resume-held", "task_pr_pipeline", JobRunState::Held);
            held.input = Some(json!({"task_id": ids[0], "task_ids": [ids[0]]}));
            fixture.save_run(&held);
            orbit_core::test_support::EngineHost::new(fixture.runtime.run())
                .apply_task_automation_update(
                    &ids[0],
                    TaskAutomationUpdate {
                        job_run_id: Some(held.run_id.clone()),
                        ..Default::default()
                    },
                )
                .unwrap();
            let mut step = run_step(
                JobTargetType::Activity,
                "resume_candidate",
                JobRunState::Failed,
            );
            step.error_code = Some("delivery_source_repair_decision".into());
            step.error_message = Some("published candidate lacks a unique requeue binding".into());
            save_record_step(&fixture, &held, &step);
            let empty = task(&fixture, TaskStatus::Backlog, "without candidate");
            let empty_review = task(&fixture, TaskStatus::Review, "review without candidate");
            let done_with_candidate = task(&fixture, TaskStatus::Done, "done with candidate");
            seed_candidate(
                &fixture,
                &done_with_candidate,
                "jrun-done-candidate",
                JobRunState::Failed,
            );
            let archived_with_candidate =
                task(&fixture, TaskStatus::Backlog, "archived with candidate");
            task::archive_task_as_operator(fixture.runtime.run(), &archived_with_candidate, false)
                .unwrap();
            seed_candidate(
                &fixture,
                &archived_with_candidate,
                "jrun-archived-candidate",
                JobRunState::Failed,
            );
            let blocked_plain = task(&fixture, TaskStatus::Blocked, "blocked without discard");
            let parent_running = task(&fixture, TaskStatus::InProgress, "live parent");
            seed_candidate(
                &fixture,
                &parent_running,
                "jrun-old-parent",
                JobRunState::Failed,
            );
            let mut parent = fixture.seed_run(
                "jrun-live-parent",
                "task_auto_pipeline",
                JobRunState::Running,
            );
            parent.input = Some(json!({"task_ids": [parent_running]}));
            own_running_run(&mut parent);
            fixture.save_run(&parent);
            let running = task(&fixture, TaskStatus::InProgress, "live candidate");
            seed_candidate(&fixture, &running, "jrun-live", JobRunState::Running);
            let ws = "?workspace=ws_http_fixture";
            let requeue = |id: &str| format!("/api/tasks/{id}/requeue{ws}");
            let detail = |id: &str| format!("/api/tasks/{id}{ws}&detail_candidate=true");
            let anon = fixture.server(false);
            let denied = error_code(
                anon.send(
                    "POST",
                    &requeue(&ids[0]),
                    json!({"reason":"fresh", "discard_candidate":true}),
                ),
                403,
                "authorization_denied",
            );
            assert_eq!(denied["operation"], json!("task.requeue"));
            assert_eq!(denied["provenance"], json!("unknown"));
            let denials: Vec<_> = orbit_core::app::audit::list_audit_events_with_kind(
                fixture.runtime.stored(),
                None,
                None,
                Some("task.requeue".into()),
                Some(AuditEventStatus::Denied),
                None,
                20,
            )
            .unwrap()
            .into_iter()
            .filter(|event| event.command == "dashboard.operations")
            .collect();
            assert_eq!(denials.len(), 1, "{denials:?}");
            assert_eq!(denials[0].target_id.as_deref(), Some(ids[0].as_str()));
            assert!(
                denials[0]
                    .arguments_json
                    .as_deref()
                    .unwrap_or_default()
                    .contains("\"discard_candidate\":true"),
                "{denials:?}"
            );
            let operator = fixture.server(true);
            let id = &ids[0];
            let plain: Value = operator
                .get(&format!("/api/tasks/{id}{ws}"))
                .json()
                .unwrap();
            assert!(plain.get("published_candidate").is_none());
            let page: Value = operator
                .get(&format!(
                    "/api/tasks{ws}&group=status&detail={id}&detail_candidate=true"
                ))
                .json()
                .unwrap();
            assert_eq!(page["detail"]["published_candidate"], true, "{page}");
            let no_candidate: Value = operator.get(&detail(&empty)).json().unwrap();
            assert_eq!(no_candidate["published_candidate"], false);
            // Blank reason hits the shared core reason invariant and keeps HTTP 400.
            let review_history_before =
                task::get_task_history(fixture.runtime.stored(), &ids[1]).unwrap();
            let blank = error_code(
                operator.send(
                    "POST",
                    &requeue(&ids[1]),
                    json!({"reason":"   ", "discard_candidate":true}),
                ),
                400,
                "requeue_reason_required",
            );
            assert_eq!(
                blank["error"],
                json!(orbit_common::REQUEUE_REASON_REQUIRED_MESSAGE)
            );
            assert_eq!(
                task::get_task_history(fixture.runtime.stored(), &ids[1])
                    .unwrap()
                    .len(),
                review_history_before.len()
            );
            // Non-discard requeue stays blocked-only even when a review task has a candidate.
            error_code(
                operator.send(
                    "POST",
                    &requeue(&ids[1]),
                    json!({"reason":"resume review", "discard_candidate":false}),
                ),
                409,
                "requeue_refused",
            );
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &ids[1])
                    .unwrap()
                    .status,
                TaskStatus::Review
            );
            assert_eq!(
                task::get_task_history(fixture.runtime.stored(), &ids[1])
                    .unwrap()
                    .len(),
                review_history_before.len()
            );
            // Blocked requeue without discard keeps its existing behavior.
            let blocked_resp = operator.send(
                "POST",
                &requeue(&blocked_plain),
                json!({"reason":"retry blocked", "discard_candidate":false}),
            );
            assert_eq!(blocked_resp.status().as_u16(), 200);
            let blocked_body: Value = blocked_resp.json().unwrap();
            assert_eq!(blocked_body["status"], json!("backlog"));
            assert_eq!(blocked_body["candidate_discarded"], json!(false));
            assert!(blocked_body["discard_closure"].is_null());
            // Terminal tasks and non-blocked tasks without a candidate stay
            // refused without changing history.
            for (refused_id, expected_status, expected_phrase) in [
                (
                    &done_with_candidate,
                    TaskStatus::Done,
                    "only a blocked task",
                ),
                (
                    &archived_with_candidate,
                    TaskStatus::Archived,
                    "only a blocked task",
                ),
                (&empty, TaskStatus::Backlog, "no candidate to discard"),
                (&empty_review, TaskStatus::Review, "no candidate to discard"),
            ] {
                let before_history =
                    task::get_task_history(fixture.runtime.stored(), refused_id).unwrap();
                let payload = error_code(
                    operator.send(
                        "POST",
                        &requeue(refused_id),
                        json!({"reason":"fresh", "discard_candidate":true}),
                    ),
                    409,
                    "requeue_refused",
                );
                assert!(
                    payload["error"]
                        .as_str()
                        .unwrap_or_default()
                        .contains(expected_phrase),
                    "{refused_id}: {payload}"
                );
                assert_eq!(
                    task::get_task(fixture.runtime.stored(), refused_id)
                        .unwrap()
                        .status,
                    expected_status
                );
                assert_eq!(
                    task::get_task_history(fixture.runtime.stored(), refused_id)
                        .unwrap()
                        .len(),
                    before_history.len()
                );
            }
            for id in &ids {
                let before: Value = operator.get(&detail(id)).json().unwrap();
                assert_eq!(before["published_candidate"], true, "{before}");
                let response = operator.send(
                    "POST",
                    &requeue(id),
                    json!({"reason":"start over", "discard_candidate":true}),
                );
                assert_eq!(
                    response.status().as_u16(),
                    200,
                    "{}",
                    response.text().unwrap()
                );
                let body: Value = response.json().unwrap();
                assert_eq!(body["id"], json!(id));
                assert_eq!(body["status"], json!("backlog"));
                assert_eq!(body["candidate_discarded"], json!(true));
                assert_eq!(body["discard_closure"], json!("settled"));
                assert!(body["resumes"].is_null());
                assert!(
                    body["next_step"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("implements fresh"),
                    "{body}"
                );
                let task = task::get_task(fixture.runtime.stored(), id).unwrap();
                assert_eq!(task.status, TaskStatus::Backlog);
                let history = task::get_task_history(fixture.runtime.stored(), id).unwrap();
                assert!(
                    history
                        .iter()
                        .any(|e| e.by == "dashboard" && e.event == "candidate_discarded")
                );
                assert!(history.iter().any(|e| e.by == "dashboard"
                    && e.event == "operator_requeued"
                    && e.note.as_deref().unwrap_or_default().contains("start over")));
                assert!(
                    task::get_task_comments(fixture.runtime.stored(), id)
                        .unwrap()
                        .iter()
                        .any(|c| c.by == "dashboard" && c.message.contains("start over"))
                );
                let after: Value = operator.get(&detail(id)).json().unwrap();
                assert_eq!(after["published_candidate"], false, "{after}");
            }
            assert_eq!(
                orbit_core::app::run::show_job_run(fixture.runtime.run(), "jrun-resume-held")
                    .unwrap()
                    .state,
                JobRunState::Held
            );
            let parent_history =
                task::get_task_history(fixture.runtime.stored(), &parent_running).unwrap();
            error_code(
                operator.send(
                    "POST",
                    &requeue(&parent_running),
                    json!({"reason":"fresh", "discard_candidate":true}),
                ),
                409,
                "requeue_refused",
            );
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &parent_running)
                    .unwrap()
                    .status,
                TaskStatus::InProgress
            );
            assert_eq!(
                task::get_task_history(fixture.runtime.stored(), &parent_running)
                    .unwrap()
                    .len(),
                parent_history.len()
            );
            let before = task::get_task(fixture.runtime.stored(), &running).unwrap();
            let history = task::get_task_history(fixture.runtime.stored(), &running).unwrap();
            error_code(
                operator.send(
                    "POST",
                    &requeue(&running),
                    json!({"reason":"fresh", "discard_candidate":true}),
                ),
                409,
                "requeue_refused",
            );
            let after = task::get_task(fixture.runtime.stored(), &running).unwrap();
            assert_eq!(after.status, before.status);
            assert_eq!(
                task::get_task_history(fixture.runtime.stored(), &running)
                    .unwrap()
                    .len(),
                history.len()
            );
            assert_eq!(
                orbit_core::app::run::show_job_run(fixture.runtime.run(), "jrun-live")
                    .unwrap()
                    .state,
                JobRunState::Running
            );
        },
    );
}

#[cfg(unix)]
#[test]
fn running_run_without_owner_after_grace_reconciles_to_interrupted() {
    isolated(
        "task_candidate_discard::running_run_without_owner_after_grace_reconciles_to_interrupted",
        || {
            let fixture = Fixture::new();
            let mut run =
                fixture.seed_run("jrun-unowned", "task_pr_pipeline", JobRunState::Running);
            run.started_at = Some(Utc::now() - chrono::Duration::seconds(60));
            fixture.save_run(&run);
            assert_eq!(
                orbit_core::app::run::show_job_run(fixture.runtime.run(), "jrun-unowned")
                    .unwrap()
                    .state,
                JobRunState::Interrupted
            );
        },
    );
}

#[cfg(unix)]
#[test]
fn discard_closes_held_tasks_undelivered_pull_request() {
    use orbit_types::task::ExternalRef;
    use std::os::unix::fs::PermissionsExt;

    isolated(
        "task_candidate_discard::discard_closes_held_tasks_undelivered_pull_request",
        || {
            let fixture = Fixture::new();
            let id = task(&fixture, TaskStatus::Review, "held publication");
            seed_candidate(&fixture, &id, "jrun-source", JobRunState::Failed);
            let mut held = fixture.seed_run("jrun-held", "task_pr_pipeline", JobRunState::Held);
            held.input = Some(json!({"task_id": id, "task_ids": [id]}));
            fixture.save_run(&held);
            orbit_core::test_support::EngineHost::new(fixture.runtime.run())
                .apply_task_automation_update(
                    &id,
                    TaskAutomationUpdate {
                        job_run_id: Some(held.run_id.clone()),
                        external_refs: vec![ExternalRef::github_pr("17".to_string()).unwrap()],
                        ..Default::default()
                    },
                )
                .unwrap();
            let bin = fixture.path("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let closed = fixture.path("closed-pr");
            let script = format!(
                r##"#!/bin/sh
case "$1 $2" in
 'pr list') printf '%s\n' '[{{"number":17,"headRefName":"orbit/{id}-aaaa1111","body":"Delivers {id}.","author":{{"login":"orbit-bot"}}}}]' ;;
 'api user') echo orbit-bot ;;
 'pr close') printf '%s\n' "$3" > '{closed}' ;;
 'pr view') echo '{{"number":17,"state":"OPEN"}}' ;;
 *) exit 1 ;;
esac
"##,
                closed = closed.display()
            );
            std::fs::write(bin.join("gh"), script).unwrap();
            std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
            let server = fixture.server_with_path(true, &bin);
            let response = server.send(
                "POST",
                &format!("/api/tasks/{id}/requeue?workspace=ws_http_fixture"),
                json!({"reason":"discard stale work", "discard_candidate":true}),
            );
            assert_eq!(response.status().as_u16(), 200);
            let body: Value = response.json().unwrap();
            assert_eq!(body["discard_closure"], "settled");
            assert_eq!(std::fs::read_to_string(closed).unwrap().trim(), "17");
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &id)
                    .unwrap()
                    .status,
                TaskStatus::Backlog
            );
            let history = task::get_task_history(fixture.runtime.stored(), &id).unwrap();
            assert!(
                history
                    .iter()
                    .any(|event| event.event == "pull_request_closed")
            );
            assert!(history.iter().any(|event| {
                event.by == "dashboard"
                    && event
                        .note
                        .as_deref()
                        .unwrap_or_default()
                        .contains("discard stale work")
            }));
        },
    );
}

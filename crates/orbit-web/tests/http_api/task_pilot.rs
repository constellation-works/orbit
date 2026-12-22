use orbit_core::app::run::JobRunListParams;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::JobRunState;
use serde_json::json;

use super::support::{Fixture, error_code, isolated};

/// Run pilot refuses every case the pipeline's explicit mode would not assess,
/// and an unauthorized session, before any run exists or any task changes.
#[test]
fn run_pilot_refuses_without_submitting_or_changing_the_task() {
    isolated(
        "task_pilot::run_pilot_refuses_without_submitting_or_changing_the_task",
        || {
            let fixture = Fixture::new();
            fixture.job("task_pilot_pipeline");
            fixture.job("task_auto_pipeline");
            let add = |title: &str, status: TaskStatus| {
                task::add_task(
                    &fixture.runtime,
                    TaskAddParams {
                        title: title.into(),
                        description: "run pilot refusal fixture".into(),
                        status: Some(status),
                        ..Default::default()
                    },
                )
                .unwrap()
            };
            let held = add("held by a pilot", TaskStatus::Proposed);
            let admitted = add("admitted to delivery", TaskStatus::Backlog);
            let retired = add("retired", TaskStatus::Proposed);
            task::archive_task_as_operator(&fixture.runtime, &retired.id, false).unwrap();
            let mut pilot = fixture.seed_run(
                "jrun-pilot-live",
                "task_pilot_pipeline",
                JobRunState::Pending,
            );
            pilot.input = Some(json!({"task_ids": [held.id]}));
            fixture.save_run(&pilot);
            let mut ship =
                fixture.seed_run("jrun-ship-live", "task_auto_pipeline", JobRunState::Pending);
            ship.input = Some(json!({"mode": "local", "task_ids": [admitted.id]}));
            fixture.save_run(&ship);

            let operator = fixture.server(true);
            let before =
                orbit_core::app::run::list_job_runs(&fixture.runtime, JobRunListParams::default())
                    .unwrap();
            let pilot_uri = |id: &str| format!("/api/tasks/{id}/pilot?workspace=ws_http_fixture");

            let payload = error_code(
                operator.send("POST", &pilot_uri(&held.id), json!({})),
                409,
                "task_pilot_already_running",
            );
            assert!(payload.get("reason").is_none(), "{payload}");
            assert!(
                payload["error"]
                    .as_str()
                    .unwrap()
                    .contains("jrun-pilot-live")
            );
            error_code(
                operator.send("POST", &pilot_uri(&admitted.id), json!({})),
                409,
                "task_pilot_delivery_running",
            );
            error_code(
                operator.send("POST", &pilot_uri(&retired.id), json!({})),
                409,
                "task_pilot_unsupported_status",
            );
            assert_eq!(
                operator
                    .send("POST", &pilot_uri("ORB-99999"), json!({}))
                    .status()
                    .as_u16(),
                404
            );
            error_code(
                fixture
                    .server(false)
                    .send("POST", &pilot_uri(&held.id), json!({})),
                403,
                "authorization_denied",
            );

            assert_eq!(
                orbit_core::app::run::list_job_runs(&fixture.runtime, JobRunListParams::default())
                    .unwrap(),
                before,
                "a refused Run pilot must not persist a run"
            );
            for (task, status) in [
                (&held, TaskStatus::Proposed),
                (&admitted, TaskStatus::Backlog),
                (&retired, TaskStatus::Archived),
            ] {
                assert_eq!(
                    task::get_task(fixture.runtime.stored(), &task.id)
                        .unwrap()
                        .status,
                    status
                );
            }

            // A submission renders the shared core result under the dashboard's
            // names, now with its queue position [ORB-22908]. The seeded live
            // pilot run holds the job's slot, so this one waits behind it.
            let fresh = add("fresh for a pilot", TaskStatus::Proposed);
            let response = operator.send("POST", &pilot_uri(&fresh.id), json!({}));
            assert_eq!(response.status().as_u16(), 200);
            let submitted: serde_json::Value = response.json().unwrap();
            assert_eq!(submitted["task_id"], json!(fresh.id), "{submitted}");
            assert_eq!(submitted["job_id"], "task_pilot_pipeline", "{submitted}");
            assert_eq!(submitted["state"], "queued", "{submitted}");
            assert!(submitted["run_id"].is_string(), "{submitted}");
            assert!(submitted["submitted_at"].is_string(), "{submitted}");
            assert_eq!(submitted["queue_position"], 1, "{submitted}");

            // Dashboard Run pilot accepts `no-diff-expected` and `no-diff-needed`,
            // while `no-pilot` (including mixed tags) still refuses with 409.
            for tag in ["no-diff-expected", "no-diff-needed"] {
                let no_diff = task::add_task(
                    &fixture.runtime,
                    TaskAddParams {
                        title: format!("dashboard {tag}"),
                        description: "dashboard no-diff fixture".into(),
                        tags: vec![tag.into()],
                        status: Some(TaskStatus::Proposed),
                        ..Default::default()
                    },
                )
                .unwrap();
                let resp = operator.send("POST", &pilot_uri(&no_diff.id), json!({}));
                assert_eq!(resp.status().as_u16(), 200, "{tag}");
                let view: serde_json::Value = resp.json().unwrap();
                assert_eq!(view["task_id"], json!(no_diff.id), "{view}");
                assert!(view["run_id"].is_string(), "{view}");
                assert_eq!(view["job_id"], "task_pilot_pipeline", "{view}");
                assert!(
                    view["queue_position"].as_u64().is_some_and(|p| p >= 1),
                    "{view}"
                );
            }
            for mixed in [vec!["no-pilot"], vec!["no-diff-expected", "no-pilot"]] {
                let skipped = task::add_task(
                    &fixture.runtime,
                    TaskAddParams {
                        title: "dashboard no-pilot".into(),
                        description: "dashboard no-pilot fixture".into(),
                        tags: mixed.into_iter().map(str::to_string).collect(),
                        status: Some(TaskStatus::Proposed),
                        ..Default::default()
                    },
                )
                .unwrap();
                error_code(
                    operator.send("POST", &pilot_uri(&skipped.id), json!({})),
                    409,
                    "task_pilot_no_diff_task",
                );
            }
        },
    );
}

#[test]
fn triage_requires_session_and_preserves_refusal_body() {
    isolated(
        "task_pilot::triage_requires_session_and_preserves_refusal_body",
        || {
            let fixture = Fixture::new();
            let task = task::add_task(
                &fixture.runtime,
                TaskAddParams {
                    title: "triage refusal".into(),
                    description: "fixture".into(),
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap();
            let uri = format!("/api/tasks/{}/triage?workspace=ws_http_fixture", task.id);
            let denied = error_code(
                fixture.server(false).send("POST", &uri, json!({})),
                403,
                "authorization_denied",
            );
            assert_eq!(denied["operation"], "job.run");
            let response = fixture.server(true).send("POST", &uri, json!({}));
            assert_eq!(response.status().as_u16(), 409);
            let body: serde_json::Value = response.json().unwrap();
            assert!(body["code"].is_string(), "{body}");
            assert!(body["reason"].is_string(), "{body}");
        },
    );
}

//! A blocked task's next step, pressed from the "why stuck" panel: the card
//! read, the operator-only run, and the refusals that run nothing.

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::test_support::fixture_engine::RunLifecycle;
use orbit_core::test_support::fixture_engine::blocked_workflow_failure_update;
use orbit_types::task::TaskStatus;
use orbit_types::telemetry::AuditEventStatus;
use serde_json::{Value, json};

use super::support::{Fixture, error_code, isolated, json_ok};

const WS: &str = "?workspace=ws_http_fixture";

/// A task a failed run left blocked, with no resumable run behind it.
fn run_blocked(fixture: &Fixture, title: &str) -> String {
    let id = task::add_task(
        fixture.runtime.run(),
        TaskAddParams {
            title: title.into(),
            description: "next-step fixture".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let update = blocked_workflow_failure_update(
        "task_pr_pipeline",
        "jrun-next-step-gone",
        Some("STEP_FAILED"),
        Some("step `implement` completed with success=false"),
    );
    orbit_core::test_support::EngineHost::new(fixture.runtime.run())
        .apply_task_automation_update(&id, update)
        .unwrap();
    id
}

fn status(fixture: &Fixture, id: &str) -> TaskStatus {
    task::get_task(fixture.runtime.stored(), id).unwrap().status
}

#[test]
fn next_step_press_shows_the_card_and_runs_the_call_once_as_the_operator() {
    isolated(
        "task_next_step::next_step_press_shows_the_card_and_runs_the_call_once_as_the_operator",
        || {
            let fixture = Fixture::new();
            let id = run_blocked(&fixture, "press my next step");
            // The operator's own launch: the call takes its writer from the
            // serving process, as every dashboard write does, so this server
            // names no agent.
            let blank = std::ffi::OsStr::new("");
            let operator = fixture.server_with_envs(
                true,
                &[("ORBIT_AGENT_NAME", blank), ("ORBIT_AGENT_MODEL", blank)],
            );
            let card_path = format!("/api/tasks/{id}/next-steps/requeue{WS}");
            let run_path = format!("/api/tasks/{id}/next-steps/requeue/run{WS}");
            let call = json!({"id": id, "status": "backlog"});

            // The panel lists the requeue step as a write with its tool; the
            // run that blocked it cannot be resumed, so there is no resume step.
            let detail = json_ok(operator.get(&format!("/api/tasks/{id}{WS}")));
            let steps = detail["why_stuck"]["next_steps"].as_array().unwrap();
            assert_eq!(steps.len(), 1, "{detail}");
            assert_eq!(steps[0]["step"], "requeue");
            assert_eq!(steps[0]["writes"], true);
            assert_eq!(steps[0]["tool"], "orbit.task.update");
            assert_eq!(steps[0]["input"], call);
            assert_eq!(
                steps[0]["command"],
                format!("orbit task update {id} --status backlog")
            );

            // The card is the act card of the call, read now.
            let card = json_ok(operator.get(&card_path));
            assert_eq!(card["tool"], "orbit.task.update");
            assert_eq!(card["input"], call);
            assert_eq!(card["card"]["tool"], "orbit.task.update");
            assert_eq!(card["card"]["registry"]["writes"], true);
            assert_eq!(card["card"]["admission"]["allowed"], true, "{card}");
            let targets = card["card"]["targets"].as_array().unwrap();
            assert!(
                targets[0]
                    .as_str()
                    .unwrap()
                    .starts_with(&format!("{id} (blocked)")),
                "{card}"
            );
            let no_resume = error_code(
                operator.get(&format!("/api/tasks/{id}/next-steps/resume{WS}")),
                409,
                "next_step_refused",
            );
            assert!(
                no_resume["error"].as_str().unwrap().contains("resume"),
                "{no_resume}"
            );

            // Without the operator session the run is refused and audited.
            let agent = fixture.server(false);
            let denied = error_code(
                agent.send(
                    "POST",
                    &run_path,
                    json!({"tool": "orbit.task.update", "input": call}),
                ),
                403,
                "authorization_denied",
            );
            assert_eq!(denied["operation"], "task.next_step_run");
            assert_eq!(status(&fixture, &id), TaskStatus::Blocked);
            let denials = orbit_core::app::audit::list_audit_events_with_kind(
                fixture.runtime.stored(),
                None,
                None,
                Some("task.next_step_run".into()),
                Some(AuditEventStatus::Denied),
                None,
                10,
            )
            .unwrap();
            assert_eq!(denials.len(), 1, "{denials:?}");

            // A call other than the card's, an input the step does not need,
            // or a missing call runs nothing.
            let stale = error_code(
                operator.send(
                    "POST",
                    &run_path,
                    json!({"tool": "orbit.task.update", "input": {"id": id, "status": "done"}}),
                ),
                409,
                "next_step_refused",
            );
            assert!(
                stale["error"].as_str().unwrap().contains("Nothing ran"),
                "{stale}"
            );
            error_code(
                operator.send(
                    "POST",
                    &run_path,
                    json!({"tool": "orbit.task.update", "input": call, "values": {"note": "x"}}),
                ),
                409,
                "next_step_refused",
            );
            let missing = operator.send("POST", &run_path, json!({"tool": "orbit.task.update"}));
            assert_eq!(missing.status().as_u16(), 400);
            assert_eq!(status(&fixture, &id), TaskStatus::Blocked);

            // The card's call runs once, as the operator, and answers the tool.
            let ran = json_ok(operator.send(
                "POST",
                &run_path,
                json!({"tool": "orbit.task.update", "input": call}),
            ));
            assert_eq!(ran["tool"], "orbit.task.update");
            assert_eq!(ran["input"], call);
            assert!(
                ran["output"].is_object() || ran["output"].is_string(),
                "{ran}"
            );
            assert_eq!(status(&fixture, &id), TaskStatus::Backlog);

            // A second press finds no next step and runs nothing.
            let again = error_code(
                operator.send(
                    "POST",
                    &run_path,
                    json!({"tool": "orbit.task.update", "input": call}),
                ),
                409,
                "next_step_refused",
            );
            assert!(again["error"].as_str().is_some_and(|m| !m.is_empty()));
            assert_eq!(status(&fixture, &id), TaskStatus::Backlog);
            let after: Value = json_ok(operator.get(&format!("/api/tasks/{id}{WS}")));
            assert!(after["why_stuck"].is_null(), "{after}");
        },
    );
}

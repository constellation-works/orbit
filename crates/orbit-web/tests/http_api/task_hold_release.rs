//! A person's press on an operator dashboard releases a carried completion
//! hold, even when the server has no terminal or actor name. An agent, and a
//! session without operator authority, release nothing.

use std::ffi::OsStr;

use chrono::Utc;
use orbit_core::app::task::{self, TaskAddParams};
use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, CompletionHold, CompletionHoldField, JobRunState, PipelineState,
    unresolved_source_repair_completion_hold,
};
use serde_json::{Value, json};

use super::support::{Fixture, Server, isolated};

const WORKSPACE: &str = "?workspace=ws_http_fixture";

/// A server started by a service: no terminal, no `ORBIT_ACTOR`, no agent.
const HEADLESS: [(&str, &str); 3] = [
    ("ORBIT_AGENT_NAME", ""),
    ("ORBIT_AGENT_MODEL", ""),
    ("USER", "service-user"),
];

/// A server an agent started.
const AGENT: [(&str, &str); 2] = [
    ("ORBIT_AGENT_NAME", "claude"),
    ("ORBIT_AGENT_MODEL", "claude-opus-5"),
];

fn server(fixture: &Fixture, operator: bool, env: &[(&str, &str)]) -> Server {
    let env: Vec<(&str, &OsStr)> = env
        .iter()
        .map(|(name, value)| (*name, OsStr::new(value)))
        .collect();
    fixture.server_with_envs(operator, &env)
}

fn append(fixture: &Fixture, id: &str, update: TaskAutomationUpdate) {
    orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .apply_task_automation_update(id, update)
        .unwrap();
}

/// A task that automation stopped while it carried a completion hold from
/// `review`, with a published candidate an operator can discard.
fn held_task(fixture: &Fixture, name: &str) -> String {
    let id = task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: name.into(),
            description: "held fixture".into(),
            status: Some(TaskStatus::Review),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let hold = CompletionHold {
        rule: "security-paths".into(),
        field: CompletionHoldField::Paths,
        pattern: "source.txt".into(),
        matched: "source.txt".into(),
        matched_task_id: None,
        run_id: format!("jrun-{name}"),
    };
    append(
        fixture,
        &id,
        TaskAutomationUpdate {
            append_history: vec![
                TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                    .with_note(Some(hold.summary()))
                    .with_decision(Some(TaskDecision::CompletionHeld(hold.clone()))),
            ],
            ..Default::default()
        },
    );
    append(
        fixture,
        &id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    );
    let mut run = fixture.seed_run(
        &format!("jrun-{name}"),
        "task_pr_pipeline",
        JobRunState::Failed,
    );
    run.input = Some(json!({"task_id": id, "task_ids": [id]}));
    fixture.save_run(&run);
    let mut pipeline = PipelineState::new(
        run.run_id.clone(),
        run.job_id.clone(),
        run.input.clone().unwrap(),
    );
    pipeline.pipeline["push"] = json!({"branch": "orbit/fixture", "head_sha": "abc"});
    orbit_core::app::run::write_run_state(fixture.runtime.stored(), &run.run_id, &pipeline)
        .unwrap();
    assert_eq!(
        held(fixture, &id),
        Some("security-paths".to_string()),
        "{name}"
    );
    id
}

fn held(fixture: &Fixture, id: &str) -> Option<String> {
    let status = task::get_task(fixture.runtime.stored(), id).unwrap().status;
    let history = task::get_task_history(fixture.runtime.stored(), id).unwrap();
    unresolved_source_repair_completion_hold(status, &history).map(|hold| hold.rule.clone())
}

/// The three dashboard writes that release a hold.
fn releases(id: &str) -> [(&'static str, String, Value); 3] {
    [
        (
            "PATCH",
            format!("/api/tasks/{id}{WORKSPACE}"),
            json!({"status": "backlog"}),
        ),
        (
            "POST",
            format!("/api/tasks/{id}/requeue{WORKSPACE}"),
            json!({"reason": "operator looked", "discard_candidate": false}),
        ),
        (
            "POST",
            format!("/api/tasks/{id}/requeue{WORKSPACE}"),
            json!({"reason": "operator looked", "discard_candidate": true}),
        ),
    ]
}

#[test]
fn a_headless_operator_dashboard_release_ends_the_completion_hold() {
    isolated(
        "task_hold_release::a_headless_operator_dashboard_release_ends_the_completion_hold",
        || {
            let fixture = Fixture::new();
            let operator = server(&fixture, true, &HEADLESS);
            for route in 0..3 {
                let id = held_task(&fixture, &format!("headless-{route}"));
                let (method, path, body) = releases(&id)[route].clone();
                let response = operator.send(method, &path, body.clone());
                let status = response.status().as_u16();
                assert_eq!(status, 200, "{path} {body}: {}", response.text().unwrap());
                assert_eq!(held(&fixture, &id), None, "{path} {body}");
            }
        },
    );
}

#[test]
fn only_a_person_with_operator_authority_ends_the_completion_hold() {
    isolated(
        "task_hold_release::only_a_person_with_operator_authority_ends_the_completion_hold",
        || {
            let fixture = Fixture::new();
            let servers = [
                ("no operator authority", server(&fixture, false, &HEADLESS)),
                ("agent's operator dashboard", server(&fixture, true, &AGENT)),
            ];
            for (who, dashboard) in &servers {
                for route in 0..3 {
                    let id = held_task(&fixture, &format!("{}-{route}", &who[..2]));
                    let (method, path, body) = releases(&id)[route].clone();
                    dashboard.send(method, &path, body.clone());
                    assert_eq!(
                        held(&fixture, &id),
                        Some("security-paths".to_string()),
                        "{who}: {path} {body}"
                    );
                }
            }
            // A write that names a model is not a person's, whoever serves
            // it, even when the name reads like a person's.
            let operator = server(&fixture, true, &HEADLESS);
            for (slot, model) in ["human:daniel", "human"].into_iter().enumerate() {
                let id = held_task(&fixture, &format!("person-like-model-{slot}"));
                let response = operator.send(
                    "PATCH",
                    &format!("/api/tasks/{id}{WORKSPACE}"),
                    json!({"status": "backlog", "model": model}),
                );
                assert_eq!(response.status().as_u16(), 400, "{model}");
                assert_eq!(
                    held(&fixture, &id),
                    Some("security-paths".to_string()),
                    "{model}"
                );
            }
            let id = held_task(&fixture, "model-named");
            operator.send(
                "PATCH",
                &format!("/api/tasks/{id}{WORKSPACE}"),
                json!({"status": "backlog", "model": "claude-opus-5"}),
            );
            assert_eq!(held(&fixture, &id), Some("security-paths".to_string()));
        },
    );
}

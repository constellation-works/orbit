//! One answer for several proposals over HTTP. Each has an entry on the page:
//! an open request that asks the operator about it.

use orbit_core::app::task::{self, TaskAddParams};
use orbit_core::test_support::EngineHost;
use orbit_core::test_support::fixture_engine::{Dispatch, RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{
    DecisionBinding, DecisionGate, DecisionRequest, DecisionRequestState, TaskStatus,
};
use orbit_types::workflow::JobRunState;
use serde_json::{Value, json};

use super::support::{Fixture, isolated, json_ok, open_fixture_runtime};

pub(super) fn git(fixture: &Fixture, args: &[&str]) -> String {
    let identity = [
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=f@example.invalid",
    ];
    let output = crate::git_test_support::command()
        .args(identity)
        .args(args)
        .current_dir(fixture.work.parent().unwrap())
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// A workspace that needs no forge, so the task pilot assesses its tasks.
pub(super) fn delivering_locally() -> Fixture {
    let mut fixture = Fixture::new();
    let path = orbit_registry::workspace_registry::registry_path_for(&fixture.global);
    let mut registry = orbit_registry::workspace_registry::load_registry_from(&path).unwrap();
    registry.workspaces[0].ship_mode = Some("local".into());
    orbit_registry::workspace_registry::save_registry_to(&registry, &path).unwrap();
    fixture.runtime = open_fixture_runtime(&fixture.global);
    fixture
}

/// A proposal the task pilot assessed without a warning.
pub(super) fn assessed(fixture: &Fixture, title: &str) -> String {
    let id = task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: title.into(),
            description: "Adjust the ignore rule for scratch output.".into(),
            acceptance_criteria: vec!["Scratch output is ignored.".into()],
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let run = fixture.seed_run(
        &format!("pilot-{id}"),
        "task_pilot_pipeline",
        JobRunState::Running,
    );
    let repo = fixture.work.parent().unwrap();
    let action = |name, input| {
        EngineHost::new(&fixture.runtime)
            .run_deterministic(name, &json!({}), &input, Default::default())
            .unwrap()
    };
    let prepared = action(
        "prepare_task_pilot",
        json!({
            "task_ids": [id], "workspace_path": repo, "base_branch": "main",
            "force_no_diff": true,
        }),
    );
    let revision = prepared["source"]["source_revision"].as_str().unwrap();
    let applied = action(
        "apply_task_pilot_results",
        json!({
            "run_id": run.run_id,
            "workspace_path": repo,
            "prepared": prepared,
            "results": [{
                "partition_index": prepared["partitions"][0]["partition_index"],
                "task_ids": [id],
                "observed_revision": revision,
                "observed_tree": git(fixture, &["rev-parse", &format!("{revision}^{{tree}}")]),
                "tasks": [{
                    "task_id": id,
                    "context_files_before": prepared["tasks"][0]["context_files_before"],
                    "context_files_after": ["file:.gitignore"],
                    "disposition": "selectors",
                    "recommended_crew": "sol",
                    "recommended_complexity": "low",
                    "confidence": "high",
                    "assessment_rationale": "The ignore rule decides what can be committed.",
                    "validation_approach": "Check the matched ignore paths.",
                    "evidence_gaps": [], "reassessment_triggers": [], "blocked_by": [],
                    "adr_conflicts": [], "utility_warnings": [], "surface_warnings": [],
                    "duplicate_of": null, "already_landed": null,
                }],
            }],
        }),
    );
    assert_eq!(applied["applied_count"], 1, "{applied}");
    id
}

/// Ask the operator about proposal `id`, as the decision digest does.
pub(super) fn ask(fixture: &Fixture, id: &str) -> String {
    let request = DecisionRequest::new(
        id.into(),
        DecisionGate::ProposedApproval,
        DecisionGate::ProposedApproval.approval_answers(),
        DecisionBinding::for_task(&stored(fixture, id), None),
        "digest".into(),
        chrono::Utc::now(),
    );
    EngineHost::new(&fixture.runtime)
        .apply_task_automation_update(
            id,
            TaskAutomationUpdate {
                append_history: vec![request.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();
    request.id
}

pub(super) fn stored(fixture: &Fixture, id: &str) -> orbit_types::task::Task {
    task::get_task(fixture.runtime.stored(), id).unwrap()
}

#[test]
fn one_answer_for_eight_proposals_leaves_out_the_two_that_changed() {
    isolated(
        "listed_answer::one_answer_for_eight_proposals_leaves_out_the_two_that_changed",
        || {
            let fixture = delivering_locally();
            std::fs::write(
                fixture.work.parent().unwrap().join(".gitignore"),
                ".orbit/\n",
            )
            .unwrap();
            git(&fixture, &["init", "-q", "-b", "main"]);
            git(&fixture, &["add", ".gitignore"]);
            git(&fixture, &["commit", "-q", "-m", "seed"]);
            let ids: Vec<String> = (0..8)
                .map(|n| assessed(&fixture, &format!("Proposal {n}")))
                .collect();
            let shown: Vec<Value> = ids
                .iter()
                .map(|id| {
                    let request = ask(&fixture, id);
                    let version = stored(&fixture, id).updated_at;
                    json!({ "id": id, "version": version, "request": request })
                })
                .collect();
            let changer = fixture.server(true);
            for id in &ids[..2] {
                json_ok(changer.send(
                    "PATCH",
                    &format!("/api/tasks/{id}?workspace=ws_http_fixture"),
                    json!({ "title": "Changed meanwhile" }),
                ));
            }
            let all = || {
                ids.iter()
                    .map(|id| stored(&fixture, id))
                    .collect::<Vec<_>>()
            };
            let before = all();
            let uri = "/api/tasks/answer?workspace=ws_http_fixture";
            let list = json!({ "answer": "start_proposal", "tasks": shown });

            // Without the operator, with any other answer, or with an entry
            // that does not say what was seen, nothing is read as a list.
            let denied = fixture.server(false).send("POST", uri, list.clone());
            assert_eq!(denied.status().as_u16(), 403);
            let server = fixture.server(true);
            for answer in ["reject", "archive", "merge", "close", "close_merged"] {
                let body = json!({ "answer": answer, "tasks": shown });
                let refused = server.send("POST", uri, body);
                assert_eq!(refused.status().as_u16(), 400, "{answer}");
            }
            let without = |field: &str| {
                let mut entry = shown[2].clone();
                entry.as_object_mut().unwrap().remove(field);
                entry
            };
            for tasks in [
                json!([]),
                json!([shown[3], without("version")]),
                json!([shown[3], without("request")]),
            ] {
                let body = json!({ "answer": "start_proposal", "tasks": tasks });
                assert_eq!(server.send("POST", uri, body).status().as_u16(), 400);
            }
            assert_eq!(all(), before);

            let answered = json_ok(server.send("POST", uri, list.clone()));
            let results = answered["results"].as_array().unwrap();
            assert_eq!(results.len(), 8);
            for (n, result) in results.iter().enumerate() {
                assert_eq!(result["id"], ids[n]);
                assert_eq!(result["done"], n >= 2, "{result}");
                if n < 2 {
                    let reason = result["reason"].as_str().unwrap();
                    assert!(reason.contains("changed since it was shown"), "{reason}");
                    assert_eq!(stored(&fixture, &ids[n]), before[n]);
                    continue;
                }
                assert_eq!(result["status"], "backlog");
                assert_eq!(stored(&fixture, &ids[n]).status, TaskStatus::Backlog);
                let requests = task::get_task_decision_requests(&fixture.runtime, &ids[n]).unwrap();
                assert_eq!(requests[0].state, DecisionRequestState::Answered);
            }

            let after = all();
            let again = json_ok(server.send("POST", uri, list));
            let results = again["results"].as_array().unwrap();
            assert!(
                results.iter().all(|result| result["done"] == false),
                "{again}"
            );
            assert_eq!(all(), after);
        },
    );
}

//! The owner's HTTP contract for an explicit dashboard task closure.

use chrono::Utc;
use orbit_core::app::{run, task};
use orbit_core::test_support::fixture_engine::TaskActivityUpdate;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{JobRun, JobRunState, PipelineState};
use serde_json::{Value, json};

use super::support::{Fixture, isolated, json_ok};

fn seed_task(fixture: &Fixture, title: &str, status: TaskStatus) -> String {
    task::add_task(
        &fixture.runtime,
        task::TaskAddParams {
            title: title.into(),
            description: "Task closure fixture".into(),
            status: Some(status),
            ..Default::default()
        },
    )
    .unwrap()
    .id
}

fn seed_run(fixture: &Fixture, name: &str, job: &str, state: JobRunState, input: Value) -> JobRun {
    let mut run = fixture.seed_run(name, job, state);
    run.input = Some(input);
    fixture.save_run(&run);
    run
}

fn stored_state(fixture: &Fixture, run: &JobRun) -> JobRunState {
    fixture
        .runtime
        .stored()
        .stores()
        .jobs()
        .get_job_run(&run.run_id)
        .unwrap()
        .unwrap()
        .state
}

#[test]
fn dashboard_task_close_cancels_waiting_and_queued_runs_and_fences_late_writes() {
    isolated(
        "task_close::dashboard_task_close_cancels_waiting_and_queued_runs_and_fences_late_writes",
        || {
            let fixture = Fixture::new();
            let id = seed_task(&fixture, "Close this task", TaskStatus::InProgress);
            let sibling = seed_task(&fixture, "Keep working", TaskStatus::Backlog);
            let queued = seed_run(
                &fixture,
                "jrun-queued",
                "task_pr_pipeline",
                JobRunState::Pending,
                json!({ "task_ids": [id] }),
            );
            let waiting = seed_run(
                &fixture,
                "jrun-waiting",
                "task_pr_pipeline",
                JobRunState::Running,
                json!({ "task_id": id }),
            );
            let other = seed_run(
                &fixture,
                "jrun-other",
                "task_pr_pipeline",
                JobRunState::Pending,
                json!({ "task_ids": [sibling] }),
            );
            let drain = seed_run(
                &fixture,
                "jrun-shared",
                "workspace_auto_pipeline",
                JobRunState::Pending,
                json!({ "task_ids": [id, sibling] }),
            );
            let mut pipeline = PipelineState::new(
                waiting.run_id.clone(),
                waiting.job_id.clone(),
                waiting.input.clone().unwrap(),
            );
            pipeline.pipeline["status"] = json!("waiting");
            pipeline.pipeline["complete_pr"] = json!({ "status": "waiting" });
            pipeline.set_waiting_reasons(None, Some(vec!["delivery".into()]));
            run::write_run_state(fixture.runtime.stored(), &waiting.run_id, &pipeline).unwrap();

            let server = fixture.server(true);
            let uri = format!("/api/tasks/{id}/close?workspace=ws_http_fixture");
            let mut request = json!({ "expected_status": "in-progress", "status": "archived" });
            let read_only = fixture.server(false);
            let denied = read_only.send(
                "POST",
                &uri,
                json!({
                    "expected_status": "in-progress", "status": "archived",
                    "confirmed_runs": [queued.run_id, waiting.run_id],
                }),
            );
            assert_eq!(denied.status().as_u16(), 403);
            let preview = json_ok(server.send("POST", &uri, request.clone()));
            assert_eq!(
                preview["active_runs"],
                json!([queued.run_id, waiting.run_id])
            );
            assert_eq!(stored_state(&fixture, &queued), JobRunState::Pending);
            assert_eq!(stored_state(&fixture, &waiting), JobRunState::Running);
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &id)
                    .unwrap()
                    .status,
                TaskStatus::InProgress
            );

            request["confirmed_runs"] = preview["active_runs"].clone();
            let closed = json_ok(server.send("POST", &uri, request));
            assert_eq!(closed, json!({ "status": "archived", "cancelled_runs": 2 }));
            assert_eq!(stored_state(&fixture, &queued), JobRunState::Cancelled);
            assert_eq!(stored_state(&fixture, &waiting), JobRunState::Cancelled);
            assert_eq!(stored_state(&fixture, &other), JobRunState::Pending);
            assert_eq!(stored_state(&fixture, &drain), JobRunState::Pending);
            let pipeline = run::read_run_state(fixture.runtime.stored(), &waiting.run_id)
                .unwrap()
                .unwrap();
            assert_eq!(pipeline.pipeline["status"], "cancelled");
            assert!(pipeline.waiting_on_locks.is_none());

            let late = task::update_task_from_activity(
                &fixture.runtime,
                &id,
                TaskActivityUpdate {
                    status: TaskStatus::Review,
                    expected_status: TaskStatus::InProgress,
                    execution_summary: None,
                    comment: None,
                    note: None,
                    status_decision: None,
                    agent: None,
                    model: None,
                    calling_run_id: Some(waiting.run_id.clone()),
                },
            );
            assert!(late.is_err());
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &id)
                    .unwrap()
                    .status,
                TaskStatus::Archived
            );
        },
    );
}

#[test]
fn dashboard_task_close_rechecks_consent_and_accepts_an_already_finished_run() {
    isolated(
        "task_close::dashboard_task_close_rechecks_consent_and_accepts_an_already_finished_run",
        || {
            let fixture = Fixture::new();
            let id = seed_task(&fixture, "Reject this task", TaskStatus::Backlog);
            let uri = format!("/api/tasks/{id}/close?workspace=ws_http_fixture");
            let server = fixture.server(true);
            let request =
                json!({ "expected_status": "backlog", "status": "rejected", "note": "Withdrawn" });
            let preview = json_ok(server.send("POST", &uri, request.clone()));
            assert_eq!(preview["active_runs"], json!([]));

            let running = seed_run(
                &fixture,
                "jrun-new",
                "task_pr_pipeline",
                JobRunState::Running,
                json!({ "task_ids": [id] }),
            );
            let mut commit = request.clone();
            commit["confirmed_runs"] = preview["active_runs"].clone();
            assert_eq!(server.send("POST", &uri, commit).status().as_u16(), 400);
            assert_eq!(stored_state(&fixture, &running), JobRunState::Running);

            let preview = json_ok(server.send("POST", &uri, request.clone()));
            fixture
                .runtime
                .stored()
                .stores()
                .jobs()
                .finalize_job_run(&running.run_id, JobRunState::Success, Utc::now(), None)
                .unwrap();
            let mut commit = request;
            commit["confirmed_runs"] = preview["active_runs"].clone();
            assert_eq!(
                json_ok(server.send("POST", &uri, commit)),
                json!({ "status": "rejected", "cancelled_runs": 0 })
            );
            assert_eq!(stored_state(&fixture, &running), JobRunState::Success);
        },
    );
}

#[test]
fn dashboard_task_close_reports_partial_failure_and_preserves_completion_gates() {
    isolated(
        "task_close::dashboard_task_close_reports_partial_failure_and_preserves_completion_gates",
        || {
            let fixture = Fixture::new();
            let id = seed_task(&fixture, "Review this task", TaskStatus::Review);
            let queued = seed_run(
                &fixture,
                "jrun-queued",
                "task_pr_pipeline",
                JobRunState::Pending,
                json!({ "task_ids": [id] }),
            );
            let mut running = seed_run(
                &fixture,
                "jrun-unverifiable",
                "task_pr_pipeline",
                JobRunState::Running,
                json!({ "task_ids": [id] }),
            );
            let server = fixture.server(true);
            // The owner refuses to signal its own server PID. This gives a
            // deterministic stop failure without signalling any process.
            running.pid = Some(server.pid());
            running.pid_start_time =
                orbit_common::process::identity::process_start_identity_token(server.pid());
            fixture.save_run(&running);
            let uri = format!("/api/tasks/{id}/close?workspace=ws_http_fixture");
            let mut request = json!({ "expected_status": "review", "status": "done" });
            assert_eq!(
                server.send("POST", &uri, request.clone()).status().as_u16(),
                400
            );
            assert_eq!(stored_state(&fixture, &queued), JobRunState::Pending);

            request["execution_summary"] = json!("Reviewed the delivered behavior.");
            let preview = json_ok(server.send("POST", &uri, request.clone()));
            request["confirmed_runs"] = preview["active_runs"].clone();
            let refused = server.send("POST", &uri, request.clone());
            assert_eq!(refused.status().as_u16(), 400);
            let body: Value = refused.json().unwrap();
            assert!(
                body["error"]
                    .as_str()
                    .unwrap()
                    .contains("stopped 1 of 2 active runs")
            );
            assert_eq!(stored_state(&fixture, &queued), JobRunState::Cancelled);
            assert_eq!(stored_state(&fixture, &running), JobRunState::Running);
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &id)
                    .unwrap()
                    .status,
                TaskStatus::Review
            );

            fixture
                .runtime
                .stored()
                .stores()
                .jobs()
                .finalize_job_run(&running.run_id, JobRunState::Success, Utc::now(), None)
                .unwrap();
            request["confirmed_runs"] = json!([]);
            assert_eq!(
                json_ok(server.send("POST", &uri, request)),
                json!({ "status": "done", "cancelled_runs": 0 })
            );
        },
    );
}

#[cfg(unix)]
#[test]
fn dashboard_task_close_releases_the_stopped_local_execution_claim() {
    use orbit_core::test_support::fixture_store::contract::{
        AdmissionIdentity, AdmissionLookup, AdmissionOrdering, ClaimInvocation, ClaimMutation,
        ClaimRun, DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA, ExecutionClaimPhase,
    };
    use orbit_core::test_support::fixture_store::maintenance::task_registry::{
        TaskRegistryStore, task_registry_path,
    };
    use orbit_core::test_support::fixture_store::{AdmissionCall, TaskCoordination};
    use orbit_types::task::ExecutionLocation;

    isolated(
        "task_close::dashboard_task_close_releases_the_stopped_local_execution_claim",
        || {
            let fixture = Fixture::new();
            let repo = fixture.work.parent().unwrap();
            std::fs::write(repo.join("owned.md"), "claimed work").unwrap();
            let task = task::add_task(
                &fixture.runtime,
                task::TaskAddParams {
                    title: "Close owner-local claim".into(),
                    description: "A claimed task with a bound local leaf.".into(),
                    context_files: vec!["file:owned.md".into()],
                    complexity: orbit_types::task::TaskComplexity::Low,
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap();
            let id = task.id;
            let leaf = seed_run(
                &fixture,
                "jrun-claimed-leaf",
                "task_claimed_pr_pipeline",
                JobRunState::Pending,
                json!({ "task_ids": [id] }),
            );
            let drain = seed_run(
                &fixture,
                "jrun-claim-drain",
                "workspace_pull_pipeline",
                JobRunState::Pending,
                json!({ "task_ids": [id] }),
            );
            let machine_id = fixture
                .runtime
                .stored()
                .automation_machine_identity()
                .unwrap()
                .to_string();
            let mut admission = super::support::pull_request(&drain, "task-close-local");
            admission.caller_schema = DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA;
            let coordination = TaskCoordination::open(
                fixture.runtime.stored().sqlite_store().unwrap(),
                TaskRegistryStore::open(&task_registry_path(&fixture.global)).unwrap(),
                fixture.runtime.base().workspace_id().unwrap(),
            )
            .unwrap();
            let admitted = coordination
                .admit_task(AdmissionCall {
                    identity: &AdmissionIdentity::trusted_local(ExecutionLocation {
                        machine_id: machine_id.clone(),
                        machine_name: None,
                    }),
                    request: &admission,
                    ordering: &AdmissionOrdering::default(),
                    owner_version: &admission.caller_version,
                    repo_root: repo,
                    orbit_dir: &fixture.work,
                    admission_holds: &Default::default(),
                    held: &Default::default(),
                    validation_hold: &|_, _, _| Ok(None),
                    effective_task: None,
                    guidance_capture: None,
                })
                .unwrap();
            let AdmissionLookup::Found { receipt, .. } = admitted else {
                panic!("expected local admission receipt");
            };
            let claim = receipt.claim.expect("admission owns the task");
            assert_eq!(claim.task_id, id);
            let bound = ClaimRun {
                machine_id: machine_id.clone(),
                run_id: leaf.run_id.clone(),
            };
            let binding = ClaimInvocation::trusted_worker(
                id.clone(),
                claim.claim_id.clone(),
                machine_id.clone(),
                None,
            );
            task::mutate_execution_claim(
                fixture.runtime.host(),
                Some(&binding),
                "close-test-bind",
                &ClaimMutation::Bind {
                    run: bound,
                    ship: admission.ship,
                },
            )
            .unwrap();

            let server = fixture.server(true);
            let uri = format!("/api/tasks/{id}/close?workspace=ws_http_fixture");
            let preview = json_ok(server.send(
                "POST",
                &uri,
                json!({ "expected_status": "in-progress", "status": "archived" }),
            ));
            assert_eq!(preview["active_runs"], json!([leaf.run_id]));
            let closed = json_ok(server.send(
                "POST",
                &uri,
                json!({
                    "expected_status": "in-progress",
                    "status": "archived",
                    "confirmed_runs": preview["active_runs"],
                }),
            ));
            assert_eq!(closed, json!({ "status": "archived", "cancelled_runs": 1 }));
            let claims =
                task::inspect_task_execution_claims(fixture.runtime.stored(), &id).unwrap();
            let closed_claim = claims
                .iter()
                .find(|entry| entry.claim.claim_id == claim.claim_id)
                .unwrap();
            assert_eq!(closed_claim.claim.phase, ExecutionClaimPhase::Revoked);
            assert_eq!(stored_state(&fixture, &leaf), JobRunState::Cancelled);
            assert_eq!(stored_state(&fixture, &drain), JobRunState::Pending);
        },
    );
}

#[test]
fn dashboard_close_of_an_unlanded_review_task_asks_first_and_records_the_answer() {
    isolated(
        "task_close::dashboard_close_of_an_unlanded_review_task_asks_first_and_records_the_answer",
        || {
            let fixture = Fixture::new();
            let repo = fixture.work.parent().unwrap();
            let git = |args: &[&str]| {
                let identity = [
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=f@example.invalid",
                ];
                let output = crate::git_test_support::command()
                    .args(identity)
                    .args(args)
                    .current_dir(repo)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "git {args:?}: {output:?}");
            };
            git(&["init", "-q", "-b", "scratch"]);
            let id = seed_task(&fixture, "Never landed", TaskStatus::Review);
            let server = fixture.server(true);
            let uri = format!("/api/tasks/{id}/close?workspace=ws_http_fixture");
            let mut request = json!({
                "expected_status": "review", "status": "done", "review_approval": true,
            });

            // The repository has no landing branch yet, so it cannot be read.
            let preview = json_ok(server.send("POST", &uri, request.clone()));
            assert_eq!(preview["landing"]["status"], "unknown");
            let detail = preview["landing"]["detail"].as_str().unwrap();
            assert!(detail.contains("not known"), "{detail}");

            git(&["commit", "-q", "--allow-empty", "-m", "chore: other work"]);
            git(&["branch", "agent-main"]);
            let preview = json_ok(server.send("POST", &uri, request.clone()));
            assert_eq!(preview["landing"]["status"], "nothing");
            let detail = preview["landing"]["detail"].as_str().unwrap().to_string();
            assert!(detail.contains("Nothing landed"), "{detail}");

            // A commit without the answer, or with one to another question.
            request["confirmed_runs"] = json!([]);
            for answer in [Value::Null, json!("unknown")] {
                request["confirmed_landing"] = answer;
                let refused = server.send("POST", &uri, request.clone());
                assert_eq!(refused.status().as_u16(), 400);
                let body: Value = refused.json().unwrap();
                assert!(body["error"].as_str().unwrap().contains("Nothing landed"));
            }
            request["confirmed_landing"] = json!("nothing");
            json_ok(server.send("POST", &uri, request));
            let history = task::get_task_history(fixture.runtime.stored(), &id).unwrap();
            let note = history
                .iter()
                .find(|entry| entry.event == "operator_task_closed")
                .and_then(|entry| entry.note.as_deref())
                .unwrap();
            assert!(
                note.contains("asked and confirmed") && note.contains(&detail),
                "{note}"
            );
        },
    );
}

#[test]
fn dashboard_task_close_is_taken_back_once_and_only_by_the_operator() {
    isolated(
        "task_close::dashboard_task_close_is_taken_back_once_and_only_by_the_operator",
        || {
            let fixture = Fixture::new();
            let id = seed_task(&fixture, "Closed too early", TaskStatus::Review);
            let server = fixture.server(true);
            // The fixture's repository has no landing branch to read.
            json_ok(server.send(
                "POST",
                &format!("/api/tasks/{id}/close?workspace=ws_http_fixture"),
                json!({
                    "expected_status": "review", "status": "done", "review_approval": true,
                    "confirmed_runs": [], "confirmed_landing": "unknown",
                }),
            ));

            // Only the operator takes the close back, and only once.
            let uri = format!("/api/tasks/{id}/reopen?workspace=ws_http_fixture");
            let status = || {
                task::get_task(fixture.runtime.stored(), &id)
                    .unwrap()
                    .status
            };
            let denied = fixture.server(false).send("POST", &uri, json!({}));
            assert_eq!(denied.status().as_u16(), 403);
            assert_eq!(status(), TaskStatus::Done);
            assert_eq!(
                json_ok(server.send("POST", &uri, json!({}))),
                json!({ "status": "review" })
            );
            let again = server.send("POST", &uri, json!({}));
            assert_eq!(again.status().as_u16(), 409);
            let body: Value = again.json().unwrap();
            assert!(
                body["error"]
                    .as_str()
                    .unwrap()
                    .contains("cannot be reopened")
            );
            assert_eq!(status(), TaskStatus::Review);
        },
    );
}

#[test]
fn dashboard_task_close_for_eight_tasks_leaves_out_the_two_that_changed() {
    isolated(
        "task_close::dashboard_task_close_for_eight_tasks_leaves_out_the_two_that_changed",
        || {
            let fixture = Fixture::new();
            let repo = fixture.work.parent().unwrap();
            let git = |args: &[&str]| {
                let identity = [
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=f@example.invalid",
                ];
                let output = crate::git_test_support::command()
                    .args(identity)
                    .args(args)
                    .current_dir(repo)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "git {args:?}: {output:?}");
            };
            git(&["init", "-q", "-b", "agent-main"]);
            let ids: Vec<String> = (0..8)
                .map(|n| {
                    let id = seed_task(&fixture, &format!("Merged {n}"), TaskStatus::Review);
                    let message = format!("feat: Merged {n} [{id}]");
                    git(&["commit", "-q", "--allow-empty", "-m", &message]);
                    id
                })
                .collect();
            let stored = |id: &str| task::get_task(fixture.runtime.stored(), id).unwrap();
            let shown: Vec<Value> = ids
                .iter()
                .map(|id| json!({ "id": id, "version": stored(id).updated_at }))
                .collect();
            let changer = fixture.server(true);
            for id in &ids[..2] {
                json_ok(changer.send(
                    "PATCH",
                    &format!("/api/tasks/{id}?workspace=ws_http_fixture"),
                    json!({ "title": "Changed meanwhile" }),
                ));
            }
            let all = || ids.iter().map(|id| stored(id)).collect::<Vec<_>>();
            let before = all();
            let uri = "/api/tasks/answer?workspace=ws_http_fixture";
            let list = json!({ "answer": "close_merged", "tasks": shown });

            // Without the operator, and with any other answer, nothing is read
            // as a list.
            let denied = fixture.server(false).send("POST", uri, list.clone());
            assert_eq!(denied.status().as_u16(), 403);
            let server = fixture.server(true);
            for answer in ["reject", "archive", "merge", "close", "settle_merged"] {
                let body = json!({ "answer": answer, "tasks": shown });
                let refused = server.send("POST", uri, body);
                assert_eq!(refused.status().as_u16(), 400, "{answer}");
            }
            for tasks in [json!([]), json!([shown[2], { "id": ids[3] }])] {
                let body = json!({ "answer": "close_merged", "tasks": tasks });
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
                    assert_eq!(stored(&ids[n]), before[n]);
                } else {
                    assert_eq!(result["status"], "done");
                    assert_eq!(stored(&ids[n]).status, TaskStatus::Done);
                }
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

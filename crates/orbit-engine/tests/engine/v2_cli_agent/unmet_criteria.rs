//! An implementer's `unmet_criteria` handoff keeps a completion-authorized
//! run's task in `review` on both delivery routes: the shipped local
//! `complete_tasks` step (`task_complete`) and the shipped PR route's
//! `complete_no_diff` step (`pr_complete`), which share `complete_tasks`.
//! A handoff that meets every criterion completes as before.

use orbit_common::OrbitError;
use orbit_engine::test_support::impl_test_host;
use orbit_engine::{Dispatch, HostEnvironment, Recovery};
use orbit_types::task::{Task, TaskArtifact, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_REPORTED_EVENT};
use serde_json::json;
use std::sync::Mutex;

use super::*;
use crate::git_fixture;
use crate::v2_runtime::workspace_root;

const RUN: &str = "unmet-criteria-run";

const PARTIAL: &str = concat!(
    r#"{"schemaVersion":1,"status":"success","result":{"summary":"partial delivery","#,
    r#""unmet_criteria":[{"criterion":2,"status":"partial","#,
    r#""reason":"two hosts could not be read"}]},"error":null}"#,
);

const ALL_MET: &str = concat!(
    r#"{"schemaVersion":1,"status":"success","#,
    r#""result":{"summary":"every criterion met"},"error":null}"#,
);

#[derive(Clone, Copy, Debug)]
enum Route {
    Local,
    Pr,
}

struct UnmetHost {
    cli: ScriptHost,
    route: Route,
    workspace: PathBuf,
    task: Mutex<Task>,
    history: Mutex<Vec<TaskHistoryEntry>>,
    comments: Mutex<Vec<String>>,
}

impl UnmetHost {
    fn status(&self) -> TaskStatus {
        self.task.lock().unwrap().status
    }

    fn events(&self) -> Vec<String> {
        self.history
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.event.clone())
            .collect()
    }
}

impl_test_host! {
    impl Dispatch for UnmetHost {
        fn resolve_cli_executor(
            &self,
            provider: &str,
        ) -> Result<ResolvedCliExecutor, DispatchError> {
            Dispatch::resolve_cli_executor(&self.cli, provider)
        }

        fn run_deterministic(
            &self,
            action: &str,
            config: &Value,
            input: &Value,
            _: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            let no_diff = matches!(self.route, Route::Pr);
            match action {
                "test_stub_worktree" => Ok(json!({
                    "job_run_id": RUN,
                    "workspace_path": self.workspace,
                })),
                "test_stub_commit" => Ok(json!({
                    "skipped_no_diff_expected": no_diff,
                    "decision": if no_diff { "skipped_no_diff_expected" } else { "committed" },
                })),
                "test_stub_merge" => Ok(json!({ "merged": true, "completion_held": false })),
                "task_complete" | "pr_complete" => orbit_engine::execute_deterministic_action(
                    self,
                    action,
                    config,
                    input,
                    false,
                    &std::collections::HashMap::new(),
                    None,
                )
                .map_err(|error| DispatchError::JobExecution(error.to_string())),
                other => panic!("unexpected action `{other}`"),
            }
        }
    }
}

impl_test_host! {
    impl HostEnvironment for UnmetHost {
        fn agent_subprocess_environment(
            &self,
            required_env_vars: &[&str],
        ) -> Vec<(String, String)> {
            HostEnvironment::agent_subprocess_environment(&self.cli, required_env_vars)
        }
    }
}

impl_test_host! { impl RuntimeHostRunSettings for UnmetHost {} }

impl_test_host! {
    impl RunLifecycle for UnmetHost {
        fn get_task(&self, _: &str) -> Result<Task, OrbitError> {
            Ok(self.task.lock().unwrap().clone())
        }

        fn get_task_history(&self, _: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
            Ok(self.history.lock().unwrap().clone())
        }

        fn get_task_artifacts(&self, _: &str) -> Result<Vec<TaskArtifact>, OrbitError> {
            Ok(Vec::new())
        }

        fn list_run_tasks(&self, _: &str) -> Result<Vec<Task>, OrbitError> {
            Ok(vec![self.task.lock().unwrap().clone()])
        }

        fn apply_task_automation_update(
            &self,
            _: &str,
            update: orbit_engine::TaskAutomationUpdate,
        ) -> Result<(), OrbitError> {
            self.comments
                .lock()
                .unwrap()
                .extend(update.append_comments.into_iter().map(|comment| comment.message));
            self.history.lock().unwrap().extend(update.append_history);
            Ok(())
        }

        fn update_task_from_activity(
            &self,
            _: &str,
            update: orbit_engine::TaskActivityUpdate,
        ) -> Result<Task, OrbitError> {
            let mut task = self.task.lock().unwrap();
            assert_eq!(task.status, update.expected_status);
            task.status = update.status;
            Ok(task.clone())
        }
    }
}

impl_test_host! {
    impl Recovery for UnmetHost {
        fn tool_context_for_activity(
            &self,
            run_id: Option<&str>,
            fs_profile: Option<&str>,
            fs_audit: Option<Arc<dyn orbit_tools::FsAuditLogger>>,
            proc_allowed_programs: Option<&[String]>,
        ) -> orbit_tools::ToolContext {
            Recovery::tool_context_for_activity(
                &self.cli,
                run_id,
                fs_profile,
                fs_audit,
                proc_allowed_programs,
            )
        }
    }
}

impl_test_host! { impl ReviewGate for UnmetHost {} }

impl_test_host! {
    impl RuntimeHostProcessEnvironment for UnmetHost {}
}

/// The implement step, stubbed setup steps, and the route's shipped
/// completion step resolved to its real action.
fn completion_job(route: Route) -> orbit_types::workflow::JobV2 {
    let (asset, completion) = match route {
        Route::Local => ("task_local_pipeline.yaml", "complete_tasks"),
        Route::Pr => ("task_pr_pipeline.yaml", "complete_no_diff"),
    };
    let shipped = fs::read_to_string(
        workspace_root()
            .join("crates/orbit-core/assets/jobs")
            .join(asset),
    )
    .unwrap();
    let shipped = load_job_asset(&shipped).unwrap().spec;
    let step = shipped
        .steps
        .iter()
        .find(|step| step.id == completion)
        .cloned()
        .unwrap_or_else(|| panic!("{asset} has `{completion}`"));
    let stub = |id: &str| {
        let action = format!("test_stub_{id}");
        json!({"id": id, "spec": {"type": "deterministic", "action": action, "config": {}}})
    };
    let mut spec = cli_agent_loop_spec(None);
    spec.model = None;
    let mut job = load_job_asset(
        &json!({
            "schemaVersion": 2, "kind": "Job", "metadata": {"name": "unmet_criteria_fixture"},
            "spec": {"state": "enabled", "kind": "workflow", "steps": [
                stub("worktree"),
                {"id": "implement_one", "spec": ActivityV2Spec::AgentLoop(spec)},
                stub("commit"),
                stub("merge"),
            ]},
        })
        .to_string(),
    )
    .unwrap()
    .spec;
    job.default_input = shipped.default_input.clone();
    job.steps.push(step);
    let mut catalog = V2ActivityCatalog::new();
    for action in ["task_complete", "pr_complete", "step_failure_recovery"] {
        catalog.insert(
            action,
            ActivityV2 {
                description: String::new(),
                input_schema_json: Value::Null,
                output_schema_json: Value::Null,
                fs_profile: None,
                spec: ActivityV2Spec::Deterministic(DeterministicSpec {
                    action: action.to_string(),
                    config: Value::Null,
                }),
            },
        );
    }
    resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
    job
}

fn run_case(route: Route, envelope: &str, earlier: Option<&str>) -> (UnmetHost, Value) {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git_fixture::init(&repo);
    git_fixture::run(&repo, &["config", "user.name", "Fixture"]);
    git_fixture::run(&repo, &["config", "user.email", "fixture@example.invalid"]);
    fs::write(repo.join("file.txt"), "base\n").unwrap();
    git_fixture::run(&repo, &["add", "file.txt"]);
    git_fixture::run(&repo, &["commit", "-qm", "base"]);
    let base = git_fixture::run(&repo, &["rev-parse", "HEAD"]);
    let fake = fake_cli(
        "claude",
        &format!("#!/bin/sh\ncat > /dev/null\ncat <<'PAYLOAD'\n{envelope}\nPAYLOAD\n"),
    )
    .unwrap();
    let tags = match route {
        Route::Local => json!([]),
        Route::Pr => json!(["no-diff-expected"]),
    };
    let task: Task = serde_json::from_value(json!({
        "id": "FIXTURE", "title": "Fixture", "description": "Fixture",
        "acceptance_criteria": ["one", "two"],
        "status": "review", "priority": "medium", "task_type": "bug",
        "tags": tags, "context_files": [], "job_run_id": RUN,
        "execution_summary": "Validated the fixture; criteria mapped.",
        "created_at": chrono::Utc::now(), "updated_at": chrono::Utc::now(),
    }))
    .unwrap();
    let history = earlier
        .map(|note| {
            vec![
                TaskHistoryEntry::new(chrono::Utc::now(), "system", UNMET_CRITERIA_REPORTED_EVENT)
                    .with_note(Some(note.to_string())),
            ]
        })
        .unwrap_or_default();
    let host = UnmetHost {
        cli: ScriptHost::new(fake.cli_path()),
        route,
        workspace: repo.clone(),
        task: Mutex::new(task),
        history: Mutex::new(history),
        comments: Mutex::default(),
    };
    let (writer, _) = build_writer(&fixture.path().join("audit"), RUN).unwrap();
    let outcome = execute_job_with_resume(
        &completion_job(route),
        json!({
            "task_id": "FIXTURE", "task_ids": ["FIXTURE"], "completion": "done",
            "workspace_path": repo, "base_sha": base, "base_branch": "main",
        }),
        RUN,
        writer,
        &host,
        None,
    )
    .unwrap();
    assert!(outcome.success, "{route:?}: {outcome:?}");
    let completion = match route {
        Route::Local => outcome.pipeline["complete_one"].clone(),
        Route::Pr => outcome.pipeline["complete_no_diff"].clone(),
    };
    (host, completion)
}

#[test]
fn an_unmet_criterion_handoff_holds_completion_on_both_routes() {
    git_fixture::isolated(
        module_path!(),
        "an_unmet_criterion_handoff_holds_completion_on_both_routes",
        || {
            for route in [Route::Local, Route::Pr] {
                // A partial criterion: recorded, held in review, reason kept.
                let (host, completion) = run_case(route, PARTIAL, None);
                assert_eq!(host.status(), TaskStatus::Review, "{route:?}: {completion}");
                assert_eq!(completion["completed_task_ids"], json!([]), "{route:?}");
                assert_eq!(
                    completion["unmet_criteria_task_ids"],
                    json!(["FIXTURE"]),
                    "{route:?}"
                );
                let events = host.events();
                assert!(
                    events.contains(&UNMET_CRITERIA_REPORTED_EVENT.to_string())
                        && events.contains(&UNMET_CRITERIA_HELD_EVENT.to_string()),
                    "{route:?}: {events:?}"
                );
                let held = host
                    .history
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|entry| entry.event == UNMET_CRITERIA_HELD_EVENT)
                    .and_then(|entry| entry.note.clone())
                    .unwrap();
                assert!(held.contains("criterion 2 partial"), "{route:?}: {held}");
                assert!(
                    host.comments
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|comment| comment.contains("criterion 2 partial")),
                    "{route:?}: the reason is on the task"
                );

                // Every criterion met: completes as before, nothing recorded.
                let (host, completion) = run_case(route, ALL_MET, None);
                assert_eq!(host.status(), TaskStatus::Done, "{route:?}: {completion}");
                assert_eq!(completion["completed_task_ids"], json!(["FIXTURE"]));
                assert!(host.events().is_empty(), "{route:?}: {:?}", host.events());

                // A later all-met handoff clears an earlier report.
                let earlier = concat!(
                    r#"{"run_id":"earlier","criteria":"#,
                    r#"[{"criterion":1,"status":"unmet","reason":"not started"}]}"#,
                );
                let (host, completion) = run_case(route, ALL_MET, Some(earlier));
                assert_eq!(host.status(), TaskStatus::Done, "{route:?}: {completion}");
                assert_eq!(
                    host.events(),
                    [UNMET_CRITERIA_REPORTED_EVENT, UNMET_CRITERIA_REPORTED_EVENT],
                    "{route:?}: the clearing report is recorded"
                );
            }
        },
    );
}

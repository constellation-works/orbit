//! The shipped PR pipeline's completion stage run as one job graph: a
//! conflicting reviewed PR is rebased, re-reviewed, republished and completed,
//! for up to two re-review rounds, with conflict recovery between them. This
//! catches broken step wiring or template references that action-level tests
//! cannot see.

use orbit_common::OrbitError;
use orbit_engine::activity_job::{V2ActivityCatalog, load_job_asset};
use orbit_engine::git::Integrator;
use orbit_engine::test_support::impl_test_host;
use orbit_engine::{
    DispatchError, JobOutcome, ReviewerInvocationRequest, execute_job_with_resume,
    resolve_job_catalog_refs_for_execution,
};
use orbit_types::workflow::ReviewerInvocationEvent;
use orbit_types::workflow::activity_job::{ActivityV2, ActivityV2Spec, DeterministicSpec};
use serde_json::{Value, json};
use std::sync::Mutex;

use super::v2_runtime::{RECOVERY, REVIEWER, build_writer_and_sinks, job_asset, workspace_root};
use crate::git_fixture::LocalIntegration;

const RUN: &str = "complete-review-run";

const CONFLICT_RECOVERY: &str = "test_stub_pr_conflict_recovery";

const LOCAL_RUN: &str = "complete-local-run";

const NO_DIFF_RUN: &str = "complete-no-diff-run";

/// Scripts the completion stage. Completion `n` (in call order, counting only
/// the calls that get past their conflict stops) finds the PR conflicting and
/// rebases it for re-review while `n` is below `rebases`, and merges after
/// that. Before rebasing, completion `n` stops on `stops[n]` distinct typed
/// rebase conflicts, each repaired by a conflict recovery round.
struct CompletionReviewHost {
    rebases: usize,
    /// Whether each re-review round's reviewer commits a repair.
    repaired: bool,
    /// Whether each completion rebase rewrote the head onto new base commits.
    rewritten: bool,
    /// The zero-based candidate validation that refuses, as a failing
    /// post-sync check would.
    fail_validation_at: Option<usize>,
    stops_left: Mutex<Vec<usize>>,
    completions: Mutex<usize>,
    last_completion: Mutex<Option<Value>>,
    calls: Mutex<Vec<(String, Value)>>,
    invocations: Mutex<Vec<ReviewerInvocationRequest>>,
}

impl CompletionReviewHost {
    fn new(rebases: usize, stops: &[usize]) -> Self {
        Self {
            rebases,
            repaired: true,
            rewritten: true,
            fail_validation_at: None,
            stops_left: Mutex::new(stops.to_vec()),
            completions: Mutex::default(),
            last_completion: Mutex::default(),
            calls: Mutex::default(),
            invocations: Mutex::default(),
        }
    }

    /// Reviewers certify each re-review round without a repair commit.
    fn with_no_repairs(mut self) -> Self {
        self.repaired = false;
        self
    }

    /// Completion rebases land on an unchanged base: no rewrite.
    fn with_no_rewrite(mut self) -> Self {
        self.rewritten = false;
        self
    }

    /// The `index`th candidate validation refuses, as a failing post-sync
    /// build would.
    fn with_failing_validation_at(mut self, index: usize) -> Self {
        self.fail_validation_at = Some(index);
        self
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().expect("call log").clone()
    }

    fn invocations(&self) -> Vec<ReviewerInvocationRequest> {
        self.invocations.lock().expect("invocations").clone()
    }

    fn pr_complete(&self, input: &Value) -> Result<Value, DispatchError> {
        let mut completions = self.completions.lock().expect("completions");
        let index = *completions;
        if let Some(stops) = self.stops_left.lock().expect("stops").get_mut(index)
            && *stops > 0
        {
            *stops -= 1;
            return Err(DispatchError::RecoverableVcsConflict(Box::new(
                orbit_common::RecoverableVcsConflict {
                    operation: "git_rebase".to_string(),
                    original_base_sha: "base-sha".to_string(),
                    target_base_sha: format!("rebased-base{}", round_suffix(index)),
                    conflicting_paths: vec!["src/lib.rs".to_string()],
                    conflicting_files: Vec::new(),
                    diagnostic: format!("rebase stopped; {stops} later stops remain"),
                },
            )));
        }
        *completions += 1;
        let output = if index < self.rebases {
            if input.get("re_review_on_conflict").and_then(Value::as_bool) != Some(true) {
                return Err(DispatchError::DeterministicActionRefused {
                    action: "test_stub_pr_complete".to_string(),
                    message: "review_gate_stale: pull request #41 has merge conflicts".to_string(),
                });
            }
            let suffix = round_suffix(index);
            let published = published_head(index);
            json!({
                "re_review_required": true,
                "rebased": {
                    "head": format!("rebased-branch{suffix}"),
                    "head_sha": format!("rebased-head{suffix}"),
                    "base": "main",
                    "base_ref": "origin/main",
                    "base_sha": format!("rebased-base{suffix}"),
                    "remote_sha_before": published,
                    "head_sha_before": published,
                    "rewritten": self.rewritten,
                },
                "completed_task_ids": [],
                "skipped_task_ids": [],
            })
        } else {
            json!({
                "re_review_required": false,
                "merge": { "merged": true },
                "completed_task_ids": ["T-1"],
                "skipped_task_ids": [],
            })
        };
        *self.last_completion.lock().expect("last completion") = Some(output.clone());
        Ok(output)
    }

    /// Admission reads the named completion's checkpoint; here that is the
    /// most recent completion, which is the one each round follows.
    fn review_gate_admit(&self, input: &Value) -> Value {
        // A before-PR run: the gate after `pr_open` does not apply.
        if input.get("before_landing") == Some(&json!(true)) {
            return json!({ "applies": false, "reason": "reviewed_before_pr" });
        }
        let attempt_id = match input.get("re_review_after").and_then(Value::as_str) {
            None => "rvw-first",
            Some("complete_pr") => "rvw-re-review",
            Some(_) => "rvw-re-review-2",
        };
        let applies = input.get("re_review_after").is_none()
            || self
                .last_completion
                .lock()
                .expect("last completion")
                .as_ref()
                .is_some_and(|output| output["re_review_required"] == true);
        if !applies {
            return json!({ "applies": false, "reason": "re_review_not_required" });
        }
        json!({
            "applies": true,
            "decision": "admitted",
            "first_task_id": "T-1",
            "attempt_id": attempt_id,
            "lineage_key": "lineage-1",
            "manifest_artifact": "review-manifest.json",
            "report_artifact": "review-report.json",
            "reviewer": { "crew": "reviewers" },
        })
    }
}

impl_test_host! {
    impl Dispatch for CompletionReviewHost {
        fn run_deterministic(
            &self,
            action: &str,
            _config: &Value,
            input: &Value,
            _tool_context: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            self.calls
                .lock()
                .expect("call log")
                .push((action.to_string(), input.clone()));
            let output = match action {
                "test_stub_worktree" => json!({
                    "job_run_id": RUN,
                    "workspace_path": "/worktrees/complete-review-run",
                }),
                "test_stub_commit" => json!({ "skipped_no_diff_expected": false }),
                "test_stub_prepare_branch" => json!({
                    "head": "candidate-branch",
                    "head_sha": "candidate",
                    "base": "main",
                    "base_ref": "origin/main",
                    "base_sha": "base-sha",
                    "remote_sha": "candidate",
                    "commits_behind": 0,
                    "sync_required": false,
                }),
                "test_stub_sync_base" => json!({
                    "head": "candidate-branch",
                    "head_sha": "candidate",
                    "base": "main",
                    "base_ref": "origin/main",
                    "base_sha": "base-sha",
                    "remote_sha": "candidate",
                    "commits_behind": 0,
                    "sync_required": false,
                    "rewritten": false,
                }),
                "test_stub_review_gate_admit" => self.review_gate_admit(input),
                "test_stub_agent_review_repair" => {
                    json!({ "summary": "reviewed", "verdict": "accept" })
                }
                "test_stub_review_gate_settle" => {
                    if input.pointer("/admission/applies") != Some(&json!(true)) {
                        json!({
                            "gate": "not_required",
                            "reviewed_head_sha": "",
                            "selective_selection_head_sha": "",
                            "selective_receipt": null,
                            "reviewer_fixed": false,
                            "owed_hosted_checks": [],
                        })
                    } else {
                        let attempt = input
                            .pointer("/admission/attempt_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let reviewed = |name: &str| match attempt {
                            "rvw-re-review" => format!("rebased-{name}"),
                            "rvw-re-review-2" => format!("rebased-{name}-2"),
                            _ => String::new(),
                        };
                        let re_review = attempt != "rvw-first";
                        json!({
                            "gate": "passed",
                            "reviewed_head_sha": if re_review {
                                reviewed("head")
                            } else {
                                "candidate".to_string()
                            },
                            "selective_selection_head_sha": "",
                            "selective_receipt": null,
                            "reviewed_base_sha": if re_review {
                                reviewed("base")
                            } else {
                                "base-sha".to_string()
                            },
                            "implementation_head_sha": if re_review {
                                reviewed("implementation")
                            } else {
                                "candidate".to_string()
                            },
                            "reviewer_fixed": re_review && self.repaired,
                            "owed_hosted_checks": [],
                            "review_fixes": "",
                        })
                    }
                }
                "test_stub_push" => json!({ "local_sha": "candidate", "remote_sha_before": null }),
                "test_stub_git_push" => {
                    let branch = input.get("branch").and_then(Value::as_str).unwrap_or("");
                    json!({
                        "remote_sha_before": input.get("expected_remote_sha")
                            .cloned()
                            .unwrap_or(json!("candidate")),
                        "local_sha": branch
                            .strip_prefix("rebased-branch")
                            .map_or_else(
                                || "candidate".to_string(),
                                |suffix| format!("rebased-head{suffix}"),
                            ),
                    })
                }
                "test_stub_pr_open" => {
                    json!({ "pr_number": "41", "pr_url": "https://example.invalid/41" })
                }
                "test_stub_promote_tasks" => json!({ "promoted": true }),
                "test_stub_candidate_validate"
                    if self.fail_validation_at.is_some_and(|index| {
                        index
                            == self
                                .calls
                                .lock()
                                .expect("call log")
                                .iter()
                                .filter(|(called, _)| called == action)
                                .count()
                                - 1
                    }) =>
                {
                    return Err(DispatchError::DeterministicActionRefused {
                        action: "test_stub_candidate_validate".to_string(),
                        message: "post-sync build check failed".to_string(),
                    });
                }
                "test_stub_candidate_validate" => json!({ "decision": "passed" }),
                "test_stub_pr_complete" => return self.pr_complete(input),
                CONFLICT_RECOVERY => json!({}),
                other => panic!("unexpected action `{other}`"),
            };
            Ok(output)
        }
    }
}

impl_test_host! { impl HostEnvironment for CompletionReviewHost {} }

impl_test_host! { impl RuntimeHostRunSettings for CompletionReviewHost {} }

impl_test_host! { impl RunLifecycle for CompletionReviewHost {} }

impl_test_host! {
    impl Recovery for CompletionReviewHost {
        fn final_recovery_log_tail(&self, _run_id: &str) -> Result<Option<String>, OrbitError> {
            Ok(None)
        }
    }
}

impl_test_host! {
    impl ReviewGate for CompletionReviewHost {
        fn record_reviewer_invocation(
            &self,
            request: &ReviewerInvocationRequest,
        ) -> Result<Option<u64>, OrbitError> {
            self.invocations
                .lock()
                .expect("invocations")
                .push(request.clone());
            Ok(None)
        }
    }
}

/// In-memory task store for the local completion route: one `in-progress`
/// task, a `tags = ["sensitive"]` hold rule, a real git workspace on
/// `main`, and the real `git_merge`/`update_task` actions.
struct LocalCompletionHost {
    task: Mutex<orbit_types::task::Task>,
    history: Mutex<Vec<orbit_types::task::TaskHistoryEntry>>,
    workspace: std::path::PathBuf,
}

impl LocalCompletionHost {
    fn new() -> (Self, tempfile::TempDir) {
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let repo = workspace.path();
        crate::git_fixture::init(repo);
        let git = |args: &[&str]| crate::git_fixture::run(repo, args);
        git(&["config", "user.name", "Orbit Test"]);
        git(&["config", "user.email", "orbit-test@example.invalid"]);
        std::fs::write(repo.join("README.md"), "base\n").expect("write base file");
        git(&["add", "README.md"]);
        git(&["commit", "-m", "base"]);
        git(&["branch", "-M", "main"]);
        let task: orbit_types::task::Task = serde_json::from_value(json!({
            "id": "FIXTURE",
            "title": "Fixture",
            "description": "Fixture",
            "status": "in_progress",
            "priority": "medium",
            "task_type": "bug",
            "tags": ["sensitive"],
            "context_files": [],
            "execution_summary": "Validated the fixture.",
            "job_run_id": LOCAL_RUN,
            "created_at": chrono::Utc::now(),
            "updated_at": chrono::Utc::now(),
        }))
        .expect("fixture task");
        let host = Self {
            task: Mutex::new(task),
            history: Mutex::default(),
            workspace: repo.to_path_buf(),
        };
        (host, workspace)
    }

    fn task(&self) -> orbit_types::task::Task {
        self.task.lock().expect("task").clone()
    }

    fn history(&self) -> Vec<orbit_types::task::TaskHistoryEntry> {
        self.history.lock().expect("history").clone()
    }
}

impl_test_host! {
    impl Dispatch for LocalCompletionHost {
        fn run_deterministic(
            &self,
            action: &str,
            config: &Value,
            input: &Value,
            _tool_context: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            match action {
                "test_stub_worktree" => Ok(json!({
                    "job_run_id": LOCAL_RUN,
                    "workspace_path": self.workspace,
                })),
                "test_stub_commit" => Ok(json!({
                    "skipped_no_diff_expected": false,
                    "decision": "committed",
                })),
                "test_stub_step_failure_recovery" => Ok(json!({})),
                "git_merge" | "update_task" => orbit_engine::execute_deterministic_action(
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
    impl HostEnvironment for LocalCompletionHost {
        fn git_integrator(
            &self,
            _action: orbit_types::workflow::EngineDeterministicAction,
            _run_id: Option<&str>,
        ) -> Result<Option<&dyn Integrator>, OrbitError> {
            Ok(Some(&LocalIntegration))
        }

    }
}

impl_test_host! {
    impl RuntimeHostRunSettings for LocalCompletionHost {
        fn run_settings(&self) -> std::sync::Arc<orbit_engine::RunSettings> {
            std::sync::Arc::new(orbit_engine::RunSettings {
                execution: orbit_engine::ExecutionSettings::resolve(&orbit_common::Env::capture()),
                completion_hold_rules: vec![
                    serde_json::from_value(json!({ "tags": ["sensitive"] }))
                        .expect("hold rule fixture"),
                ],
                ..orbit_engine::RunSettings::default()
            })
        }
    }
}

impl_test_host! {
    impl RunLifecycle for LocalCompletionHost {
        fn get_job_run(
            &self,
            run_id: &str,
        ) -> Result<Option<orbit_types::workflow::JobRun>, OrbitError> {
            let now = chrono::Utc::now();
            let run = serde_json::from_value(json!({
                "run_id": LOCAL_RUN,
                "job_id": "task_local_pipeline",
                "attempt": 1,
                "state": "running",
                "scheduled_at": now,
                "started_at": now,
                "created_at": now,
                "input": {"task_ids": ["FIXTURE"]},
            }))
            .expect("recorded local completion run");
            Ok((run_id == LOCAL_RUN).then_some(run))
        }

        fn get_task(&self, _: &str) -> Result<orbit_types::task::Task, OrbitError> {
            Ok(self.task())
        }

        fn get_task_history(
            &self,
            _: &str,
        ) -> Result<Vec<orbit_types::task::TaskHistoryEntry>, OrbitError> {
            Ok(self.history())
        }

        fn list_run_tasks(&self, _: &str) -> Result<Vec<orbit_types::task::Task>, OrbitError> {
            Ok(vec![self.task()])
        }

        fn apply_task_automation_update(
            &self,
            _: &str,
            update: orbit_engine::TaskAutomationUpdate,
        ) -> Result<(), OrbitError> {
            self.history
                .lock()
                .expect("history")
                .extend(update.append_history);
            Ok(())
        }

        fn update_task_from_activity(
            &self,
            _: &str,
            update: orbit_engine::TaskActivityUpdate,
        ) -> Result<orbit_types::task::Task, OrbitError> {
            let mut task = self.task.lock().expect("task");
            assert_eq!(task.status, update.expected_status);
            let from_status = task.status;
            task.status = update.status;
            self.history
                .lock()
                .expect("history")
                .push(orbit_types::task::TaskHistoryEntry {
                    actor: None,
                    at: chrono::Utc::now(),
                    by: "system".to_string(),
                    event: "status_changed".to_string(),
                    note: update.note,
                    from_status: Some(from_status),
                    to_status: Some(update.status),
                    operation_id: None,
                    decision: None,
                    surface: None,
                    caller: None,
                });
            Ok(task.clone())
        }
    }
}

impl_test_host! { impl Recovery for LocalCompletionHost {} }

impl_test_host! { impl ReviewGate for LocalCompletionHost {} }

/// In-memory task store for the no-diff completion route: one review task,
/// a `tags = ["sensitive"]` hold rule, and the real `pr_complete` action.
struct NoDiffCompletionHost {
    task: Mutex<orbit_types::task::Task>,
    history: Mutex<Vec<orbit_types::task::TaskHistoryEntry>>,
    workspace: std::path::PathBuf,
}

impl NoDiffCompletionHost {
    fn new(tags: &[&str]) -> (Self, tempfile::TempDir) {
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let task: orbit_types::task::Task = serde_json::from_value(json!({
            "id": "FIXTURE",
            "title": "Fixture",
            "description": "Fixture",
            "status": "review",
            "priority": "medium",
            "task_type": "bug",
            "tags": tags,
            "context_files": [],
            "execution_summary": "Validated the fixture; no change required.",
            "job_run_id": NO_DIFF_RUN,
            "created_at": chrono::Utc::now(),
            "updated_at": chrono::Utc::now(),
        }))
        .expect("fixture task");
        let host = Self {
            task: Mutex::new(task),
            history: Mutex::default(),
            workspace: workspace.path().to_path_buf(),
        };
        (host, workspace)
    }

    fn task(&self) -> orbit_types::task::Task {
        self.task.lock().expect("task").clone()
    }

    fn history(&self) -> Vec<orbit_types::task::TaskHistoryEntry> {
        self.history.lock().expect("history").clone()
    }
}

impl_test_host! {
    impl Dispatch for NoDiffCompletionHost {
        fn run_deterministic(
            &self,
            action: &str,
            config: &Value,
            input: &Value,
            _tool_context: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            match action {
                "test_stub_worktree" => Ok(json!({
                    "job_run_id": NO_DIFF_RUN,
                    "workspace_path": self.workspace,
                })),
                "test_stub_commit" => Ok(json!({
                    "skipped_no_diff_expected": true,
                    "decision": "skipped_no_diff_expected",
                })),
                "pr_complete" => orbit_engine::execute_deterministic_action(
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
    impl HostEnvironment for NoDiffCompletionHost {
    }
}

impl_test_host! {
    impl RuntimeHostRunSettings for NoDiffCompletionHost {
        fn run_settings(&self) -> std::sync::Arc<orbit_engine::RunSettings> {
            std::sync::Arc::new(orbit_engine::RunSettings {
                execution: orbit_engine::ExecutionSettings::resolve(&orbit_common::Env::capture()),
                completion_hold_rules: vec![
                    serde_json::from_value(json!({ "tags": ["sensitive"] }))
                        .expect("hold rule fixture"),
                ],
                ..orbit_engine::RunSettings::default()
            })
        }
    }
}

impl_test_host! {
    impl RunLifecycle for NoDiffCompletionHost {
        fn get_task(&self, _: &str) -> Result<orbit_types::task::Task, OrbitError> {
            Ok(self.task())
        }

        fn get_task_history(
            &self,
            _: &str,
        ) -> Result<Vec<orbit_types::task::TaskHistoryEntry>, OrbitError> {
            Ok(self.history())
        }

        fn apply_task_automation_update(
            &self,
            _: &str,
            update: orbit_engine::TaskAutomationUpdate,
        ) -> Result<(), OrbitError> {
            self.history
                .lock()
                .expect("history")
                .extend(update.append_history);
            Ok(())
        }

        fn update_task_from_activity(
            &self,
            _: &str,
            update: orbit_engine::TaskActivityUpdate,
        ) -> Result<orbit_types::task::Task, OrbitError> {
            let mut task = self.task.lock().expect("task");
            assert_eq!(task.status, update.expected_status);
            task.status = update.status;
            Ok(task.clone())
        }
    }
}

impl_test_host! { impl Recovery for NoDiffCompletionHost {} }

impl_test_host! { impl ReviewGate for NoDiffCompletionHost {} }

/// The deterministic completion stub reports that the published, reviewed
/// head needs rebasing; the fake reviewer then fixes and certifies the new
/// head, owner validation reruns on the reviewer commit [ORB-13989], and the
/// pipeline republishes and completes it.
fn shipped_completion_rebases_re_reviews_and_completes_the_new_head() {
    let host = CompletionReviewHost::new(1, &[]);
    let result = run(&host);

    assert!(
        matches!(&result, Ok(outcome) if outcome.success),
        "{result:?}"
    );
    let calls = host.calls();
    assert_eq!(
        actions(&calls),
        [
            "test_stub_worktree",
            "test_stub_commit",
            "test_stub_prepare_branch",
            "test_stub_sync_base",
            "test_stub_review_gate_admit",
            "test_stub_agent_review_repair",
            "test_stub_review_gate_settle",
            "test_stub_push",
            "test_stub_pr_open",
            "test_stub_promote_tasks",
            "test_stub_review_gate_admit",
            "test_stub_review_gate_settle",
            "test_stub_pr_complete",
            "test_stub_review_gate_admit",
            "test_stub_agent_review_repair",
            "test_stub_review_gate_settle",
            "test_stub_candidate_validate",
            "test_stub_git_push",
            "test_stub_pr_complete",
            "test_stub_review_gate_admit",
            "test_stub_review_gate_settle",
        ],
        "a completion conflict must enter the shipped re-review route before the second merge, \
         and a merged PR asks for no second round"
    );

    let admissions = inputs_of(&calls, "test_stub_review_gate_admit");
    assert_eq!(admissions.len(), 4);
    assert!(admissions[0].get("re_review_after").is_none());
    assert_eq!(
        admissions[1]["before_landing"], true,
        "the before-landing gate runs and does not apply to a before-PR run"
    );
    assert_eq!(admissions[2]["re_review_after"], "complete_pr");
    assert_eq!(admissions[3]["re_review_after"], "complete_reviewed_pr");

    let reviewer_inputs = inputs_of(&calls, "test_stub_agent_review_repair");
    assert_eq!(reviewer_inputs.len(), 2);
    assert_eq!(reviewer_inputs[0]["attempt_id"], "rvw-first");
    assert_eq!(reviewer_inputs[1]["attempt_id"], "rvw-re-review");

    let revalidations = inputs_of(&calls, "test_stub_candidate_validate");
    assert_eq!(
        revalidations.len(),
        1,
        "only the re-review's reviewer commit is revalidated"
    );
    assert_eq!(revalidations[0]["base_sha"], "rebased-base");
    assert_eq!(
        revalidations[0]["base_synchronized"], true,
        "a rewritten head runs the post-sync build check"
    );
    assert_eq!(
        revalidations[0]["ownership_base_sha"],
        "rebased-implementation"
    );

    let completion_inputs = inputs_of(&calls, "test_stub_pr_complete");
    assert_eq!(completion_inputs.len(), 2);
    assert_eq!(completion_inputs[0]["reviewed_head_sha"], "candidate");
    assert_eq!(completion_inputs[1]["reviewed_head_sha"], "rebased-head");
    assert_eq!(completion_inputs[1]["published_head_sha"], "rebased-head");
    assert!(completion_inputs[0]["previous_published_head_sha"].is_null());
    assert_eq!(
        completion_inputs[1]["previous_published_head_sha"],
        "candidate"
    );
    let outcome = result.expect("checked above");
    assert_eq!(
        outcome.pipeline["complete_reviewed_pr"]["merge"]["merged"],
        true
    );

    let invocations = host.invocations();
    assert_eq!(
        invocations.len(),
        4,
        "both reviewer runs record their bounds"
    );
    assert_eq!(invocations[0].attempt_id, "rvw-first");
    assert_eq!(invocations[2].attempt_id, "rvw-re-review");
    assert!(matches!(
        invocations[0].event,
        ReviewerInvocationEvent::Started
    ));
    assert!(matches!(
        invocations[1].event,
        ReviewerInvocationEvent::Finished { .. }
    ));
    assert!(matches!(
        invocations[2].event,
        ReviewerInvocationEvent::Started
    ));
    assert!(matches!(
        invocations[3].event,
        ReviewerInvocationEvent::Finished { .. }
    ));
}

/// Both completions stop on a real rebase conflict, the second on two commits
/// of the candidate, and conflict recovery repairs every stop. The base moved
/// again under the first re-review, so a second round reviews, republishes
/// and completes that head: delivery continues without an operator and the
/// task is never left blocked.
fn a_repaired_conflict_after_a_re_review_re_reviews_again_and_delivers() {
    let host = CompletionReviewHost::new(2, &[1, 2]);
    let result = run(&host);

    assert!(
        matches!(&result, Ok(outcome) if outcome.success),
        "{result:?}"
    );
    let outcome = result.expect("checked above");
    assert_eq!(
        outcome.pipeline["complete_reviewed_pr_2"]["merge"]["merged"],
        true
    );
    assert_eq!(
        outcome.pipeline["complete_reviewed_pr_2"]["completed_task_ids"],
        json!(["T-1"])
    );

    let calls = host.calls();
    let recoveries = inputs_of(&calls, CONFLICT_RECOVERY);
    let recovered_steps = recoveries
        .iter()
        .map(|input| input["failed_step_id"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    assert_eq!(
        recovered_steps,
        [
            "complete_pr",
            "complete_reviewed_pr",
            "complete_reviewed_pr"
        ],
        "each conflict stop gets its own recovery round"
    );

    let admissions = inputs_of(&calls, "test_stub_review_gate_admit");
    assert_eq!(admissions.len(), 4);
    assert_eq!(admissions[3]["re_review_after"], "complete_reviewed_pr");
    let reviewer_inputs = inputs_of(&calls, "test_stub_agent_review_repair");
    assert_eq!(
        reviewer_inputs
            .iter()
            .map(|input| input["attempt_id"].clone())
            .collect::<Vec<_>>(),
        [
            json!("rvw-first"),
            json!("rvw-re-review"),
            json!("rvw-re-review-2")
        ]
    );

    let revalidations = inputs_of(&calls, "test_stub_candidate_validate");
    assert_eq!(revalidations.len(), 2);
    assert_eq!(revalidations[1]["base_sha"], "rebased-base-2");
    assert_eq!(
        revalidations[1]["base_synchronized"], true,
        "the second round forwards the rewrite into validation"
    );
    assert_eq!(
        revalidations[1]["ownership_base_sha"],
        "rebased-implementation-2"
    );

    let pushes = inputs_of(&calls, "test_stub_git_push");
    assert_eq!(pushes.len(), 2);
    assert_eq!(pushes[1]["branch"], "rebased-branch-2");
    assert_eq!(
        pushes[1]["expected_remote_sha"], "rebased-head",
        "the second republication leases the first one"
    );

    let completion_inputs = inputs_of(&calls, "test_stub_pr_complete");
    let last = completion_inputs.last().expect("a final completion");
    assert_eq!(last["reviewed_head_sha"], "rebased-head-2");
    assert_eq!(last["published_head_sha"], "rebased-head-2");
    assert_eq!(last["previous_published_head_sha"], "rebased-head");
    assert!(
        last.get("re_review_on_conflict").is_none(),
        "the last completion round cannot ask for another"
    );
    assert_eq!(
        completion_inputs
            .iter()
            .filter(|input| input["re_review_on_conflict"] == true)
            .count(),
        completion_inputs.len() - 1
    );
}

/// A re-review that passes without a repair still revalidates a rewritten
/// head, so the post-sync build check gates the republication [ORB-34289].
fn a_repair_free_first_round_over_a_rewritten_head_runs_the_post_sync_check() {
    let host = CompletionReviewHost::new(1, &[]).with_no_repairs();
    let result = run(&host);

    assert!(
        matches!(&result, Ok(outcome) if outcome.success),
        "{result:?}"
    );
    let calls = host.calls();
    let revalidations = inputs_of(&calls, "test_stub_candidate_validate");
    assert_eq!(revalidations.len(), 1, "{:?}", actions(&calls));
    assert_eq!(revalidations[0]["base_sha"], "rebased-base");
    assert_eq!(revalidations[0]["base_synchronized"], true);
    assert_eq!(inputs_of(&calls, "test_stub_git_push").len(), 1);
}

/// A failing post-sync check on a repair-free rewritten head stops the run
/// before the re-push: the published head stays as it was.
fn a_failing_post_sync_check_keeps_the_published_head_in_the_first_round() {
    let host = CompletionReviewHost::new(1, &[])
        .with_no_repairs()
        .with_failing_validation_at(0);
    let result = run(&host);

    let error = result.expect_err("the failing check refuses the run");
    assert!(
        error.to_string().contains("post-sync build check failed"),
        "{error}"
    );
    let calls = host.calls();
    assert!(inputs_of(&calls, "test_stub_git_push").is_empty());
    assert_eq!(inputs_of(&calls, "test_stub_pr_complete").len(), 1);
}

/// The second round has the same guard, with or without a reviewer repair.
fn a_second_round_rewritten_head_runs_the_post_sync_check_before_its_push() {
    for repaired in [false, true] {
        let host = if repaired {
            CompletionReviewHost::new(2, &[])
        } else {
            CompletionReviewHost::new(2, &[]).with_no_repairs()
        };
        let result = run(&host);
        assert!(
            matches!(&result, Ok(outcome) if outcome.success),
            "repaired={repaired}: {result:?}"
        );
        let calls = host.calls();
        let revalidations = inputs_of(&calls, "test_stub_candidate_validate");
        assert_eq!(revalidations.len(), 2, "repaired={repaired}");
        assert_eq!(revalidations[1]["base_sha"], "rebased-base-2");
        assert_eq!(revalidations[1]["base_synchronized"], true);
        let names = actions(&calls);
        let last_validate = names
            .iter()
            .rposition(|name| *name == "test_stub_candidate_validate")
            .expect("validation ran");
        let last_push = names
            .iter()
            .rposition(|name| *name == "test_stub_git_push")
            .expect("second push ran");
        assert!(last_validate < last_push, "validation precedes the push");
    }

    // The second round's check fails: only the first round's head was
    // republished.
    let host = CompletionReviewHost::new(2, &[])
        .with_no_repairs()
        .with_failing_validation_at(1);
    assert!(run(&host).is_err());
    assert_eq!(inputs_of(&host.calls(), "test_stub_git_push").len(), 1);
}

/// An unrewritten head forwards `base_synchronized: false`, so
/// `candidate_validate` adds no post-sync build; a round that does not apply
/// runs no validation at all.
fn an_unrewritten_repair_free_re_review_forwards_no_rewrite() {
    let host = CompletionReviewHost::new(2, &[])
        .with_no_repairs()
        .with_no_rewrite();
    let result = run(&host);
    assert!(
        matches!(&result, Ok(outcome) if outcome.success),
        "{result:?}"
    );
    let calls = host.calls();
    let revalidations = inputs_of(&calls, "test_stub_candidate_validate");
    assert_eq!(revalidations.len(), 2);
    assert!(
        revalidations
            .iter()
            .all(|input| input["base_synchronized"] == false)
    );

    let host = CompletionReviewHost::new(0, &[]);
    assert!(matches!(&run(&host), Ok(outcome) if outcome.success));
    assert!(inputs_of(&host.calls(), "test_stub_candidate_validate").is_empty());
}

/// The base moving under the second re-review as well ends at the bound: the
/// last completion round refuses as `review_gate_stale` and nothing merges.
fn a_conflict_after_the_second_re_review_stops_delivery() {
    let host = CompletionReviewHost::new(3, &[]);
    let result = run(&host);

    let error = result.expect_err("the third conflict refuses as stale");
    assert!(error.to_string().contains("review_gate_stale"), "{error}");
    let calls = host.calls();
    assert_eq!(
        actions(&calls).last().copied(),
        Some("test_stub_pr_complete")
    );
    let completions = inputs_of(&calls, "test_stub_pr_complete");
    assert_eq!(completions.len(), 3);
    assert!(
        completions
            .last()
            .unwrap()
            .get("re_review_on_conflict")
            .is_none(),
        "the last completion round cannot ask for another"
    );
    assert_eq!(inputs_of(&calls, "test_stub_agent_review_repair").len(), 3);
    assert!(inputs_of(&calls, CONFLICT_RECOVERY).is_empty());
}

/// A rebase that keeps stopping on a new conflict gets a bounded number of
/// recovery rounds, then the step fails instead of looping.
fn conflict_recovery_rounds_are_bounded_per_failure() {
    let host = CompletionReviewHost::new(2, &[0, 50]);
    let result = run(&host);

    assert!(
        !matches!(&result, Ok(outcome) if outcome.success),
        "{result:?}"
    );
    let calls = host.calls();
    let recoveries = inputs_of(&calls, CONFLICT_RECOVERY);
    assert_eq!(recoveries.len(), 4, "four rounds, then the step fails");
    assert!(
        recoveries
            .iter()
            .all(|input| input["failed_step_id"] == "complete_reviewed_pr")
    );
    assert_eq!(
        inputs_of(&calls, "test_stub_pr_complete").len(),
        1 + 1 + 4,
        "the first completion, the failure, and one retry per round"
    );
}

fn run(host: &CompletionReviewHost) -> Result<JobOutcome, DispatchError> {
    let audit_root = tempfile::tempdir().expect("audit tempdir");
    let (writer, _envelope, _inner) = build_writer_and_sinks(audit_root.path(), RUN);
    execute_job_with_resume(
        &shipped_completion_review_job(),
        json!({
            "task_ids": ["T-1"],
            "base_branch": "main",
            "base_sync": "remote",
            "completion": "done",
        }),
        RUN,
        writer,
        host,
        None,
    )
}

fn actions(calls: &[(String, Value)]) -> Vec<&str> {
    calls.iter().map(|(action, _)| action.as_str()).collect()
}

fn inputs_of(calls: &[(String, Value)], action: &str) -> Vec<Value> {
    calls
        .iter()
        .filter(|(called, _)| called == action)
        .map(|(_, input)| input.clone())
        .collect()
}

/// The shipped pipeline slice that reaches completion and can enter both of
/// its re-review rounds, with all external activities resolved to the test
/// host.
fn shipped_completion_review_job() -> orbit_types::workflow::JobV2 {
    let shipped = std::fs::read_to_string(
        workspace_root().join("crates/orbit-core/assets/jobs/task_pr_pipeline.yaml"),
    )
    .expect("read the shipped PR pipeline");
    let shipped = load_job_asset(&shipped)
        .expect("the shipped PR pipeline loads")
        .spec;
    let find_step = |id: &str| {
        shipped
            .steps
            .iter()
            .find(|step| step.id == id)
            .cloned()
            .unwrap_or_else(|| panic!("the shipped PR pipeline has `{id}`"))
    };
    let stub = |id: &str| {
        json!({
            "id": id,
            "spec": { "type": "deterministic", "action": format!("test_stub_{id}"), "config": {} },
        })
    };
    let stubs = |ids: &[&str]| ids.iter().map(|id| stub(id)).collect::<Vec<_>>();
    // Keep the graph boundary under test while replacing unrelated VCS and
    // task-store effects with deterministic stub activities.
    let prefix = stubs(&["worktree", "commit", "prepare_branch", "sync_base"]);
    let mut job = job_asset(json!(prefix));
    // The shipped input defaults, which execution merges under every run's input.
    job.default_input = shipped.default_input.clone();
    for id in [
        "review_gate_admit",
        "review",
        "review_gate_settle",
        "review_validate",
    ] {
        job.steps.push(find_step(id));
    }
    let middle = stubs(&["push", "pr_open", "promote_tasks"]);
    job.steps.extend(job_asset(json!(middle)).steps);
    for id in [
        "landing_review_gate_admit",
        "landing_review",
        "landing_review_gate_settle",
        "landing_review_validate",
        "landing_push",
        "complete_pr",
    ] {
        job.steps.push(find_step(id));
    }
    for id in [
        "re_review_gate_admit",
        "re_review",
        "re_review_gate_settle",
        "re_review_validate",
        "re_push",
        "complete_reviewed_pr",
        "re_review_gate_admit_2",
        "re_review_2",
        "re_review_gate_settle_2",
        "re_review_validate_2",
        "re_push_2",
        "complete_reviewed_pr_2",
    ] {
        job.steps.push(find_step(id));
    }

    let mut catalog = V2ActivityCatalog::new();
    for name in [
        "worktree",
        "commit",
        "prepare_branch",
        "sync_base",
        "review_gate_admit",
        REVIEWER,
        "review_gate_settle",
        "candidate_validate",
        "push",
        "git_push",
        "pr_open",
        "promote_tasks",
        "pr_complete",
        "pr_conflict_recovery",
        RECOVERY,
    ] {
        catalog.insert(
            name,
            ActivityV2 {
                description: format!("scripted `{name}`"),
                input_schema_json: Value::Null,
                output_schema_json: Value::Null,
                fs_profile: None,
                spec: ActivityV2Spec::Deterministic(DeterministicSpec {
                    action: format!("test_stub_{name}"),
                    config: Value::Null,
                }),
            },
        );
    }
    resolve_job_catalog_refs_for_execution(&mut job, &catalog)
        .expect("resolve the shipped completion and review steps");
    job
}

/// Suffix of the names completion round `index` rebases to.
fn round_suffix(index: usize) -> String {
    if index == 0 {
        String::new()
    } else {
        format!("-{}", index + 1)
    }
}

/// The head published before completion round `index`.
fn published_head(index: usize) -> String {
    match index {
        0 => "candidate".to_string(),
        _ => format!("rebased-head{}", round_suffix(index - 1)),
    }
}

/// The shipped `complete_no_diff` step with the real `pr_complete` action:
/// a `completion.hold` rule matching the task's tags holds a no-diff-expected
/// delivery in review instead of completing it [ORB-23450].
fn shipped_no_diff_completion_holds_a_matching_task() {
    let (host, _workspace) = NoDiffCompletionHost::new(&["no-diff-expected", "sensitive"]);
    let outcome = run_no_diff_completion(&host);
    assert!(outcome.success, "{outcome:?}");
    let step = &outcome.pipeline["complete_no_diff"];
    assert_eq!(step["held_task_ids"], json!(["FIXTURE"]));
    assert_eq!(step["completed_task_ids"], json!([]));
    assert_eq!(step["completion_hold"]["field"], "tags");
    assert_eq!(step["completion_hold"]["matched"], "sensitive");
    let task = host.task();
    assert_eq!(task.status, orbit_types::task::TaskStatus::Review);
    assert!(
        host.history()
            .iter()
            .any(|entry| entry.event == orbit_types::workflow::COMPLETION_HELD_EVENT),
        "the hold is recorded on the task"
    );
}

/// The same shipped wiring completes a clean-tree task no rule matches.
fn shipped_no_diff_completion_completes_without_a_match() {
    let (host, _workspace) = NoDiffCompletionHost::new(&["no-diff-expected"]);
    let outcome = run_no_diff_completion(&host);
    assert!(outcome.success, "{outcome:?}");
    let step = &outcome.pipeline["complete_no_diff"];
    assert_eq!(step["completed_task_ids"], json!(["FIXTURE"]));
    assert!(step.get("held_task_ids").is_none());
    assert_eq!(host.task().status, orbit_types::task::TaskStatus::Done);
}

/// The shipped local pipeline's `merge` (`git_merge`, `completion: done`)
/// decides a `completion.hold` while the task is still `in-progress`, and
/// the following shipped `mark_review` step moves it to `review`: the hold
/// must still be the task's current hold after that transition, so
/// `orbit task show` surfaces it [ORB-23461].
fn shipped_local_completion_hold_survives_mark_review() {
    let (host, _workspace) = LocalCompletionHost::new();
    let outcome = run_local_completion(&host);
    assert!(outcome.success, "{outcome:?}");
    let step = &outcome.pipeline["merge"];
    assert_eq!(step["merged"], json!(false));
    assert_eq!(step["reason"], "completion_held");
    assert_eq!(step["held_task_ids"], json!(["FIXTURE"]));
    assert_eq!(step["completion_hold"]["field"], "tags");
    assert_eq!(step["completion_hold"]["matched"], "sensitive");

    let task = host.task();
    assert_eq!(task.status, orbit_types::task::TaskStatus::Review);
    let history = host.history();
    let hold = orbit_types::workflow::current_completion_hold(task.status, &history)
        .expect("the pre-review local hold is current once the task is in review");
    assert_eq!(hold.field, orbit_types::workflow::CompletionHoldField::Tags);
    assert_eq!(hold.matched, "sensitive");
    assert_eq!(hold.run_id, LOCAL_RUN);

    // Leaving review and re-entering it without a new hold makes the hold
    // stale again: it must not resurface in the new review stint.
    let mut stale = history.clone();
    let transition = |from, to| orbit_types::task::TaskHistoryEntry {
        actor: None,
        at: chrono::Utc::now(),
        by: "system".to_string(),
        event: "status_changed".to_string(),
        note: None,
        from_status: Some(from),
        to_status: Some(to),
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    };
    stale.push(transition(
        orbit_types::task::TaskStatus::Review,
        orbit_types::task::TaskStatus::InProgress,
    ));
    stale.push(transition(
        orbit_types::task::TaskStatus::InProgress,
        orbit_types::task::TaskStatus::Review,
    ));
    assert_eq!(
        orbit_types::workflow::current_completion_hold(task.status, &stale),
        None,
        "a hold from an earlier review stint is not current"
    );
}

fn run_local_completion(host: &LocalCompletionHost) -> JobOutcome {
    let audit_root = tempfile::tempdir().expect("audit tempdir");
    let (writer, _envelope, _inner) = build_writer_and_sinks(audit_root.path(), LOCAL_RUN);
    execute_job_with_resume(
        &shipped_local_completion_job(),
        json!({
            "task_ids": ["FIXTURE"],
            "base_branch": "main",
            "base_sync": "local",
            "completion": "done",
            "terminal_status": "review",
        }),
        LOCAL_RUN,
        writer,
        host,
        None,
    )
    .expect("the local completion job runs")
}

/// The shipped local pipeline's `merge` and `mark_review` steps, resolved
/// to the real `git_merge` and `update_task` actions; only `worktree` and
/// `commit` are stubbed.
fn shipped_local_completion_job() -> orbit_types::workflow::JobV2 {
    let shipped = std::fs::read_to_string(
        workspace_root().join("crates/orbit-core/assets/jobs/task_local_pipeline.yaml"),
    )
    .expect("read the shipped local pipeline");
    let shipped = load_job_asset(&shipped)
        .expect("the shipped local pipeline loads")
        .spec;
    let find_step = |id: &str| {
        shipped
            .steps
            .iter()
            .find(|step| step.id == id)
            .cloned()
            .unwrap_or_else(|| panic!("the shipped local pipeline has `{id}`"))
    };
    let stub = |id: &str| {
        json!({
            "id": id,
            "spec": { "type": "deterministic", "action": format!("test_stub_{id}"), "config": {} },
        })
    };
    let mut job = job_asset(json!([stub("worktree"), stub("commit")]));
    job.default_input = shipped.default_input.clone();
    job.steps.push(find_step("merge"));
    job.steps.push(find_step("mark_review"));
    let mut catalog = V2ActivityCatalog::new();
    for (name, action) in [
        ("git_merge", "git_merge"),
        ("update_task", "update_task"),
        (RECOVERY, "test_stub_step_failure_recovery"),
    ] {
        catalog.insert(
            name.to_string(),
            ActivityV2 {
                description: format!("scripted `{name}`"),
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
    resolve_job_catalog_refs_for_execution(&mut job, &catalog)
        .expect("resolve the shipped merge and mark_review steps");
    job
}

fn run_no_diff_completion(host: &NoDiffCompletionHost) -> JobOutcome {
    let audit_root = tempfile::tempdir().expect("audit tempdir");
    let (writer, _envelope, _inner) = build_writer_and_sinks(audit_root.path(), NO_DIFF_RUN);
    execute_job_with_resume(
        &shipped_no_diff_completion_job(),
        json!({
            "task_ids": ["FIXTURE"],
            "base_branch": "main",
            "base_sync": "remote",
            "completion": "done",
        }),
        NO_DIFF_RUN,
        writer,
        host,
        None,
    )
    .expect("the no-diff completion job runs")
}

/// The shipped `complete_no_diff` step, resolved to the real `pr_complete`
/// action; only `worktree` and `commit` are stubbed.
fn shipped_no_diff_completion_job() -> orbit_types::workflow::JobV2 {
    let shipped = std::fs::read_to_string(
        workspace_root().join("crates/orbit-core/assets/jobs/task_pr_pipeline.yaml"),
    )
    .expect("read the shipped PR pipeline");
    let shipped = load_job_asset(&shipped)
        .expect("the shipped PR pipeline loads")
        .spec;
    let step = shipped
        .steps
        .iter()
        .find(|step| step.id == "complete_no_diff")
        .cloned()
        .expect("the shipped PR pipeline has `complete_no_diff`");
    let stub = |id: &str| {
        json!({
            "id": id,
            "spec": { "type": "deterministic", "action": format!("test_stub_{id}"), "config": {} },
        })
    };
    let mut job = job_asset(json!([stub("worktree"), stub("commit")]));
    job.default_input = shipped.default_input.clone();
    job.steps.push(step);
    let mut catalog = V2ActivityCatalog::new();
    catalog.insert(
        "pr_complete",
        ActivityV2 {
            description: "the real pr_complete action".to_string(),
            input_schema_json: Value::Null,
            output_schema_json: Value::Null,
            fs_profile: None,
            spec: ActivityV2Spec::Deterministic(DeterministicSpec {
                action: "pr_complete".to_string(),
                config: Value::Null,
            }),
        },
    );
    catalog.insert(
        RECOVERY,
        ActivityV2 {
            description: "scripted step failure recovery".to_string(),
            input_schema_json: Value::Null,
            output_schema_json: Value::Null,
            fs_profile: None,
            spec: ActivityV2Spec::Deterministic(DeterministicSpec {
                action: format!("test_stub_{RECOVERY}"),
                config: Value::Null,
            }),
        },
    );
    resolve_job_catalog_refs_for_execution(&mut job, &catalog)
        .expect("resolve the shipped complete_no_diff step");
    job
}

/// Behavior-distinct rows share one bounded family process.
#[test]
fn completion_review_contracts_1() {
    crate::git_fixture::isolated(module_path!(), "completion_review_contracts_1", || {
        crate::git_fixture::run_scenarios(&[
            (
                "shipped_completion_rebases_re_reviews_and_completes_the_new_head",
                shipped_completion_rebases_re_reviews_and_completes_the_new_head,
            ),
            (
                "a_repaired_conflict_after_a_re_review_re_reviews_again_and_delivers",
                a_repaired_conflict_after_a_re_review_re_reviews_again_and_delivers,
            ),
            (
                "a_conflict_after_the_second_re_review_stops_delivery",
                a_conflict_after_the_second_re_review_stops_delivery,
            ),
            (
                "conflict_recovery_rounds_are_bounded_per_failure",
                conflict_recovery_rounds_are_bounded_per_failure,
            ),
            (
                "a_repair_free_first_round_over_a_rewritten_head_runs_the_post_sync_check",
                a_repair_free_first_round_over_a_rewritten_head_runs_the_post_sync_check,
            ),
            (
                "a_failing_post_sync_check_keeps_the_published_head_in_the_first_round",
                a_failing_post_sync_check_keeps_the_published_head_in_the_first_round,
            ),
            (
                "a_second_round_rewritten_head_runs_the_post_sync_check_before_its_push",
                a_second_round_rewritten_head_runs_the_post_sync_check_before_its_push,
            ),
            (
                "an_unrewritten_repair_free_re_review_forwards_no_rewrite",
                an_unrewritten_repair_free_re_review_forwards_no_rewrite,
            ),
            (
                "shipped_no_diff_completion_holds_a_matching_task",
                shipped_no_diff_completion_holds_a_matching_task,
            ),
            (
                "shipped_no_diff_completion_completes_without_a_match",
                shipped_no_diff_completion_completes_without_a_match,
            ),
            (
                "shipped_local_completion_hold_survives_mark_review",
                shipped_local_completion_hold_survives_mark_review,
            ),
        ]);
    });
}

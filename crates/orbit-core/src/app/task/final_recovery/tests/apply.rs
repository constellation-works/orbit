//! Private final-recovery fault and replay seams; ordinary decisions live in runtime integration tests.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::contract::FrictionAddParams;
use orbit_types::record::FrictionStatus;
use orbit_types::task::{ExternalRef, Task, TaskRelation, TaskRelationType, TaskStatus};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::OrbitRuntime;
use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::app::task::final_recovery::apply::{apply_final_recovery, final_recovery_revision};
use crate::app::task::tests::task::{enter_isolated_child, test_runtime};
use crate::app::task::{
    FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest, FinalRecoveryRequeueBound,
};
use crate::app::task::{TaskAddParams, TaskUpdateParams};
use crate::git_test_support::run as run_git;
use crate::runtime::stored::friction::WorkspaceFrictions as FrictionStore;
use crate::runtime::task_pr_forge::{ForgePullRequest, TaskPrForge};

const RUN_ID: &str = "jrun-20261004-1200-t1";

#[derive(Default)]
struct RecoveryForge {
    open: Mutex<Option<ForgePullRequest>>,
    closed: Mutex<Vec<u64>>,
}

impl TaskPrForge for RecoveryForge {
    fn open_pull_requests(&self, _: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(self.open.lock().unwrap().iter().cloned().collect())
    }

    fn authenticated_login(&self, _: &Path) -> Result<String, OrbitError> {
        Ok("orbit-bot".to_string())
    }

    fn close_pull_request(&self, _: &Path, number: u64, _: &str) -> Result<(), OrbitError> {
        assert_eq!(self.open.lock().unwrap().take().unwrap().number, number);
        self.closed.lock().unwrap().push(number);
        Ok(())
    }
}

/// Fault injection is necessary to stop exactly after the durable decision,
/// before its first post-lock read, without relying on process timing.
#[test]
fn terminal_replay_finishes_side_effects_after_a_post_lock_read_failure() {
    if !enter_isolated_child(
        module_path!(),
        "terminal_replay_finishes_side_effects_after_a_post_lock_read_failure",
    ) {
        return;
    }
    let (root, runtime) = test_runtime();
    let repo = root.path().join("repo");
    let (commit, _) = repository(&repo);
    let forge = Arc::new(RecoveryForge::default());
    let runtime = crate::runtime::with_task_pr_forge(runtime, forge.clone());
    let frictions = FrictionStore::open(
        runtime.sqlite_store().expect("store"),
        runtime.workspace_id().expect("workspace id"),
        crate::runtime::data_root(runtime.base()).join("frictions"),
    )
    .expect("friction store");

    for (output, expected_status) in [
        (
            json!({"decision": "complete_no_diff", "evidence_commit": commit, "rationale": "landed"}),
            TaskStatus::Done,
        ),
        (
            json!({"decision": "reject", "reason": "invalid", "evidence": "workspace rule"}),
            TaskStatus::Rejected,
        ),
        (
            json!({"decision": "archive", "reason": "superseded"}),
            TaskStatus::Archived,
        ),
    ] {
        let friction = frictions
            .add(FrictionAddParams {
                actor: None,
                model: "codex".to_string(),
                title: None,
                body: "Final recovery resolves this target".to_string(),
                tags: vec!["tooling".to_string()],
                status: FrictionStatus::Open,
                during_task: None,
                applicable_workspace_ids: Vec::new(),
                created_at: Utc::now(),
            })
            .expect("add friction")
            .record
            .id;
        let task = failed_task(&runtime, "Recover terminal side effects");
        let task = task::update_task(
            runtime.run(),
            &task.id,
            TaskUpdateParams {
                relations: Some(vec![TaskRelation {
                    relation_type: TaskRelationType::Resolves,
                    target: friction.clone(),
                    regression: None,
                }]),
                ..Default::default()
            },
        )
        .expect("record relation");
        runtime
            .run()
            .engine_host()
            .apply_task_automation_update(
                &task.id,
                TaskAutomationUpdate {
                    external_refs: vec![ExternalRef::github_pr("17").expect("PR reference")],
                    ..Default::default()
                },
            )
            .expect("record PR");
        let task = task::get_task(runtime.stored(), &task.id).expect("task with PR");
        *forge.open.lock().unwrap() = Some(ForgePullRequest {
            number: 17,
            head_branch: format!("orbit/{}-0123abcd", task.id),
            body: format!("Task {}", task.id),
            author: "orbit-bot".to_string(),
        });
        forge.closed.lock().unwrap().clear();
        let request = request(&runtime, &task, &repo, FinalRecoveryCompletion::Done);
        crate::app::task::final_recovery::apply::FAIL_SIDE_EFFECT_READ.with(|fail| fail.set(true));
        let error = apply_final_recovery(runtime.run(), &request, Some(&output))
            .expect_err("post-lock read fails once");
        assert!(
            error
                .to_string()
                .contains("injected post-lock task read failure"),
            "{error}"
        );
        assert_eq!(status(&runtime, &task.id), expected_status);
        let comment = decision_comment(&runtime, &task.id);
        assert!(forge.closed.lock().unwrap().is_empty());
        assert_eq!(
            frictions.show(&friction).unwrap().unwrap().record.status,
            FrictionStatus::Open
        );

        // The durable outcome wins even if the caller changes the proposal.
        let outcome = apply(
            &runtime,
            &request,
            json!({"decision": "requeue", "reason": "ignored on replay"}),
        );
        assert_eq!(*forge.closed.lock().unwrap(), vec![17]);
        assert_eq!(
            frictions.show(&friction).unwrap().unwrap().record.status,
            if expected_status == TaskStatus::Done {
                FrictionStatus::Resolved
            } else {
                FrictionStatus::Open
            }
        );
        let history =
            task::get_task_history(runtime.stored(), &task.id).expect("history after recovery");
        if expected_status == TaskStatus::Done {
            crate::adapter::tool_execution::run_tool(
                runtime.run(),
                "orbit.friction.update",
                json!({"id": friction, "status": "open"}),
            )
            .expect("human reopens target");
        }
        assert_eq!(apply(&runtime, &request, output), outcome);
        assert_eq!(decision_comment(&runtime, &task.id), comment);
        assert_eq!(
            task::get_task_history(runtime.stored(), &task.id).unwrap(),
            history,
            "successful effects are not repeated"
        );
        assert_eq!(*forge.closed.lock().unwrap(), vec![17]);
        assert_eq!(
            frictions.show(&friction).unwrap().unwrap().record.status,
            FrictionStatus::Open,
            "a successful resolve must not override a later human reopening"
        );
    }
}

/// A failed history read on the post-commit effects of a final recovery keeps
/// text and relation targets owed; a replay resolves them with the verified
/// covering commit, once.
#[test]
fn replay_resolves_text_targets_with_the_covering_commit_after_a_failed_history_read() {
    if !enter_isolated_child(
        module_path!(),
        "replay_resolves_text_targets_with_the_covering_commit_after_a_failed_history_read",
    ) {
        return;
    }
    let (root, runtime) = test_runtime();
    let repo = root.path().join("repo");
    let (commit, _) = repository(&repo);
    let frictions = FrictionStore::open(
        runtime.sqlite_store().expect("store"),
        runtime.workspace_id().expect("workspace id"),
        crate::runtime::data_root(runtime.base()).join("frictions"),
    )
    .expect("friction store");
    let add = || {
        frictions
            .add(FrictionAddParams {
                actor: None,
                model: "codex".to_string(),
                title: None,
                body: "Original report".to_string(),
                tags: vec!["tooling".to_string()],
                status: FrictionStatus::Open,
                during_task: None,
                applicable_workspace_ids: Vec::new(),
                created_at: Utc::now(),
            })
            .expect("add friction")
            .record
    };
    let targets = [add(), add(), add()];
    let task = failed_task(&runtime, "Recover named frictions");
    let task = task::update_task(
        runtime.run(),
        &task.id,
        TaskUpdateParams {
            description: Some(format!("Fix {}.", targets[0].id)),
            acceptance_criteria: Some(vec![format!("{} is resolved.", targets[1].id)]),
            relations: Some(vec![TaskRelation {
                relation_type: TaskRelationType::Resolves,
                target: targets[2].id.clone(),
                regression: None,
            }]),
            ..Default::default()
        },
    )
    .expect("name frictions");
    let request = request(&runtime, &task, &repo, FinalRecoveryCompletion::Done);
    let output =
        json!({"decision": "complete_no_diff", "evidence_commit": commit, "rationale": "landed"});
    crate::app::task::FAIL_HISTORY_READ.with(|fail| fail.set(true));
    let outcome = apply(&runtime, &request, output.clone());
    assert_eq!(status(&runtime, &task.id), TaskStatus::Done);
    for target in &targets {
        assert_eq!(
            frictions.show(&target.id).unwrap().unwrap().record.status,
            FrictionStatus::Open
        );
    }

    assert_eq!(apply(&runtime, &request, output.clone()), outcome);
    let mut bodies = Vec::new();
    for target in &targets {
        let resolved = frictions.show(&target.id).unwrap().unwrap().record;
        assert_eq!(resolved.status, FrictionStatus::Resolved);
        assert!(
            resolved.body.contains(&format!("commit {commit}; PR none")),
            "{}",
            resolved.body
        );
        bodies.push(resolved.body);
    }
    let history = task::get_task_history(runtime.stored(), &task.id).unwrap();
    assert_eq!(apply(&runtime, &request, output), outcome);
    assert_eq!(
        task::get_task_history(runtime.stored(), &task.id).unwrap(),
        history
    );
    for (target, body) in targets.iter().zip(bodies) {
        assert_eq!(
            frictions.show(&target.id).unwrap().unwrap().record.body,
            body
        );
    }
}

/// A repository whose `main` holds one commit and whose `side` branch holds
/// one more that never reached `main`. Returns `(on_main, off_main)`.
fn repository(path: &Path) -> (String, String) {
    let git = |args: &[&str]| {
        let output = run_git(path, args).expect("run git");
        assert!(output.success, "git {args:?}: {}", output.stderr);
        output.stdout.trim().to_string()
    };
    let commit = |message: &str| {
        git(&[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@orbit.invalid",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            message,
        ]);
        git(&["rev-parse", "HEAD"])
    };
    git(&["init", "-q", "-b", "main"]);
    let on_main = commit("delivered on main");
    git(&["checkout", "-q", "-b", "side"]);
    let off_main = commit("never merged");
    git(&["checkout", "-q", "main"]);
    (on_main, off_main)
}

/// An in-progress task, as a failed run leaves it.
fn failed_task(runtime: &OrbitRuntime, title: &str) -> Task {
    let task = task::add_task(
        runtime.run(),
        TaskAddParams {
            title: title.to_string(),
            description: "Exercise the final-recovery applier.".to_string(),
            acceptance_criteria: vec!["The decision is applied exactly once.".to_string()],
            plan: "1) implement 2) validate".to_string(),
            ..Default::default()
        },
    )
    .expect("add task");
    task::update_task(
        runtime.run(),
        &task.id,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .expect("start task")
}

fn request(
    runtime: &OrbitRuntime,
    task: &Task,
    repo: &Path,
    completion: FinalRecoveryCompletion,
) -> FinalRecoveryRequest {
    FinalRecoveryRequest {
        task_id: task.id.clone(),
        run_id: RUN_ID.to_string(),
        observed: final_recovery_revision(runtime.stored(), task).expect("observe task"),
        repo_root: repo.to_path_buf(),
        base_ref: "main".to_string(),
        completion,
        requeue_bound: FinalRecoveryRequeueBound::default(),
    }
}

fn apply(
    runtime: &OrbitRuntime,
    request: &FinalRecoveryRequest,
    output: Value,
) -> FinalRecoveryOutcome {
    apply_final_recovery(runtime.run(), request, Some(&output)).expect("apply decision")
}

/// The one comment the applier wrote for this run's decision.
fn decision_comment(runtime: &OrbitRuntime, task_id: &str) -> String {
    let comments = task::get_task_comments(runtime.stored(), task_id)
        .expect("read comments")
        .into_iter()
        .filter(|comment| comment.message.contains(&format!("run_id={RUN_ID}")))
        .collect::<Vec<_>>();
    assert_eq!(comments.len(), 1, "exactly one decision comment per apply");
    comments[0].message.clone()
}

fn status(runtime: &OrbitRuntime, task_id: &str) -> TaskStatus {
    task::get_task(runtime.stored(), task_id)
        .expect("read task")
        .status
}

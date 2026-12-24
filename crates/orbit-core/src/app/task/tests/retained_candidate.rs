//! A status listing cut by the capture limit must not report an exact omitted count.

use chrono::Utc;
use orbit_engine::run_worktree_paths;
use orbit_types::task::TaskStatus;
use std::process::Command;

use super::task::{enter_isolated_child, test_runtime};
use crate::app::run::finalize_job_run_with_reservation_cleanup;
use crate::app::task;
use crate::app::task::TaskAddParams;
use crate::app::task::retained_candidate::CANDIDATE_STATUS_LIMIT_OVERRIDE;

fn git(repo: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Orbit Test")
        .env("GIT_AUTHOR_EMAIL", "orbit@example.com")
        .env("GIT_COMMITTER_NAME", "Orbit Test")
        .env("GIT_COMMITTER_EMAIL", "orbit@example.com")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}");
}

#[test]
fn truncated_candidate_status_marks_the_omitted_count_as_a_lower_bound() {
    if !enter_isolated_child(
        module_path!(),
        "truncated_candidate_status_marks_the_omitted_count_as_a_lower_bound",
    ) {
        return;
    }
    let (root, runtime) = test_runtime();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Retained candidate".into(),
            description: "The failed run left a worktree.".into(),
            acceptance_criteria: vec!["The omitted count says the listing was cut.".into()],
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    )
    .expect("add task");
    let run = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), None, None)
        .expect("insert run");
    let worktrees = root.path().join("worktrees");
    // The isolated child starts with inherited authority cleared; inject the
    // temporary worktrees root through the runtime env, not the process.
    let env = orbit_common::EnvSnapshot::from_vars(
        runtime
            .base()
            .env()
            .vars()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .chain([(
                std::ffi::OsString::from("ORBIT_WORKTREE_ROOT"),
                worktrees.as_os_str().to_owned(),
            )]),
    );
    let runtime = crate::test_support::with_runtime_env(runtime, env);
    let path = run_worktree_paths(
        runtime.base().env(),
        &runtime.base().paths().repo_root,
        &run,
    )
    .expect("worktree path")
    .into_iter()
    .next()
    .expect("one path");
    std::fs::create_dir_all(&path).expect("worktree dir");
    git(&path, &["init", "-b", "main"]);
    std::fs::write(path.join("README"), "kept\n").expect("readme");
    git(&path, &["add", "README"]);
    git(&path, &["commit", "-m", "base"]);
    for index in 0..8 {
        std::fs::write(path.join(format!("untracked-{index:02}")), "changed\n").expect("file");
    }

    CANDIDATE_STATUS_LIMIT_OVERRIDE.with(|limit| limit.set(Some(48)));
    let truncated = task::retained_candidate(&runtime, &task, Some(&run.run_id), Some(&run));
    let value = truncated.to_json();
    assert_eq!(value["changed_paths_truncated"], true, "{value}");
    let listed = value["changed_paths"]
        .as_array()
        .expect("listed paths")
        .len();
    assert!(listed > 0, "the retained prefix is still named: {value}");
    assert!(listed < 8, "the cap must drop part of the listing: {value}");
    assert!(
        truncated.summary().contains("listing truncated"),
        "{}",
        truncated.summary()
    );

    CANDIDATE_STATUS_LIMIT_OVERRIDE.with(|limit| limit.set(None));
    let complete = task::retained_candidate(&runtime, &task, Some(&run.run_id), Some(&run));
    let value = complete.to_json();
    assert!(value.get("changed_paths_truncated").is_none(), "{value}");
    assert_eq!(value["changed_paths"].as_array().expect("paths").len(), 8);
    assert!(!complete.summary().contains("listing truncated"));
}

#[test]
fn stopped_uncommitted_candidates_refuse_plain_requeue() {
    use crate::app::task::EngineHostPort;
    use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
    use orbit_store::TaskReservationReleaseReason;
    use orbit_types::workflow::{FailureActivityCheckpoint, JobRunState, PipelineState};
    use serde_json::json;

    if !enter_isolated_child(
        module_path!(),
        "stopped_uncommitted_candidates_refuse_plain_requeue",
    ) {
        return;
    }
    let (root, runtime) = test_runtime();
    // The isolated child starts with inherited authority cleared; inject the
    // temporary worktrees root through the runtime env, not the process.
    let worktrees = root.path().join("worktrees");
    let env = orbit_common::EnvSnapshot::from_vars(
        runtime
            .base()
            .env()
            .vars()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .chain([(
                std::ffi::OsString::from("ORBIT_WORKTREE_ROOT"),
                worktrees.as_os_str().to_owned(),
            )]),
    );
    let runtime = crate::test_support::with_runtime_env(runtime, env);
    for (blocked_by_agent, clean) in [(true, false), (false, false), (false, true)] {
        let task = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Retained work".into(),
                description: "A stopped delivery has uncommitted work.".into(),
                acceptance_criteria: vec!["Do not lose it.".into()],
                ..Default::default()
            },
        )
        .expect("task");
        let run = runtime
            .stored()
            .stores()
            .jobs()
            .insert_job_run("task_pr_pipeline", 1, Utc::now(), None, None)
            .expect("run");
        let path = run_worktree_paths(
            runtime.base().env(),
            &runtime.base().paths().repo_root,
            &run,
        )
        .expect("path")
        .remove(0);
        std::fs::create_dir_all(&path).expect("directory");
        git(&path, &["init", "-b", "main"]);
        git(&path, &["commit", "--allow-empty", "-m", "base"]);
        let mut state = PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({}));
        state.pipeline["worktree"] = json!({"workspace_path": path});
        if blocked_by_agent {
            state.failure_activity_checkpoint = Some(FailureActivityCheckpoint {
                activity_name: "pr_failure_handoff".into(),
                failed_step_id: "implement_one".into(),
                output: json!({"decision": "blocked_by_agent", "worktree": path}),
            });
        }
        runtime
            .stored()
            .stores()
            .jobs()
            .write_run_state(&run.run_id, &state)
            .expect("state");
        finalize_job_run_with_reservation_cleanup(
            &runtime,
            &run.run_id,
            JobRunState::Interrupted,
            Utc::now(),
            None,
            TaskReservationReleaseReason::RunTerminal,
        )
        .expect("stop");
        RunLifecycle::apply_task_automation_update(
            &runtime.engine_host(),
            &task.id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                job_run_id: Some(run.run_id.clone()),
                ..Default::default()
            },
        )
        .expect("block");
        if clean {
            let result = task::requeue_task_as_operator(
                &runtime,
                &task.id,
                "clean checkout",
                task::OperatorRequeueDisposition::Resume,
                None,
            )
            .expect("clean requeue");
            assert!(result["resumes"].is_null(), "{result}");
            continue;
        }
        std::fs::write(path.join("candidate"), "work").expect("candidate");
        if !blocked_by_agent {
            use crate::app::task::{FinalRecoveryCompletion, FinalRecoveryRequest};
            let observed = task::final_recovery_revision(
                runtime.stored(),
                &task::get_task(runtime.stored(), &task.id).expect("task"),
            )
            .expect("revision");
            let decision = json!({
                "decision": "decide",
                "summary": "Validation needs a decision",
                "options": [
                    {"summary": "Waive criterion",
                     "consequence": "The task resumes on its preserved candidate.",
                     "action": {"kind": "requeue"}},
                    {"summary": "Reject task", "consequence": "The task is rejected.",
                     "action": {"kind": "reject"}}
                ],
                "recommended": 1
            });
            task::apply_final_recovery(
                &runtime,
                &FinalRecoveryRequest {
                    task_id: task.id.clone(),
                    run_id: run.run_id.clone(),
                    observed,
                    repo_root: path.clone(),
                    base_ref: "main".into(),
                    completion: FinalRecoveryCompletion::Review,
                    requeue_bound: Default::default(),
                },
                Some(&decision),
            )
            .expect("decision");
            let requests = task::list_decision_requests(&runtime, None, Some(&task.id), false)
                .expect("requests");
            let request = requests.last().expect("decision request");
            assert!(
                request.answers[0].consequence.contains("requeue")
                    || request.answers[0].consequence.contains("backlog return"),
                "{:?}",
                request.answers
            );
            assert!(
                !request.answers[0]
                    .consequence
                    .contains("resumes on its preserved candidate")
            );
        }
        let before = task::get_task(runtime.stored(), &task.id).expect("task");
        let error = task::requeue_task_as_operator(
            &runtime,
            &task.id,
            "continue",
            task::OperatorRequeueDisposition::Resume,
            None,
        )
        .expect_err("dirty work must be protected")
        .to_string();
        for expected in [
            &run.run_id,
            path.to_str().expect("utf8"),
            "artifact put",
            "--discard-candidate",
        ] {
            assert!(error.contains(expected), "{expected}: {error}");
        }
        assert_eq!(
            task::get_task(runtime.stored(), &task.id).expect("task"),
            before
        );
        let moved = path.with_extension("unavailable");
        std::fs::rename(&path, &moved).expect("hide checkout");
        let unavailable = task::requeue_task_as_operator(
            &runtime,
            &task.id,
            "continue",
            task::OperatorRequeueDisposition::Resume,
            None,
        )
        .expect_err("missing checkout must be protected")
        .to_string();
        assert!(unavailable.contains("no longer exists"), "{unavailable}");
        assert_eq!(
            task::get_task(runtime.stored(), &task.id).expect("task"),
            before
        );
        std::fs::rename(&moved, &path).expect("restore checkout");
        task::requeue_task_as_operator(
            &runtime,
            &task.id,
            "explicitly start fresh",
            task::OperatorRequeueDisposition::DiscardCandidate,
            None,
        )
        .expect("discard");
        assert_eq!(
            task::get_task(runtime.stored(), &task.id)
                .expect("task")
                .status,
            TaskStatus::Backlog
        );
    }
}

//! `resume_run` starts another run, so only a caller outside a live run may
//! apply it.

use chrono::Utc;
use orbit_core::app::task;
use orbit_engine::{FinalRecoveryApplied, RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{FinalRecoveryDecision, JobRunState, MAX_DECISION_TEXT_CHARS};
use serde_json::json;

use super::{Fixture, backstop_result, fixture};
use crate::worker_fixture::OwnedWorkers;

/// A fixture whose submitted runs execute in a substitute worker, with `job`
/// as a job that has no steps.
fn fixture_with_worker(job: &str) -> (Fixture, OwnedWorkers) {
    let fixture = fixture("[\"sol\"]");
    let release = fixture._root.path().join("worker-release");
    let mut worker = crate::worker_fixture::install_owned_workers(&release, fixture.repo.clone());
    worker.retain_workspace(fixture._root.clone());
    let jobs_dir = fixture.global.join("resources/jobs");
    std::fs::create_dir_all(&jobs_dir).unwrap();
    std::fs::write(
        jobs_dir.join(format!("{job}.yaml")),
        format!(
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {job}\nspec:\n  state: enabled\n  \
             steps: []\n"
        ),
    )
    .unwrap();
    (fixture, worker)
}

/// The task was blocked by an earlier failed run and has started again. The
/// live run's own recovery names that earlier run, which could be resumed.
fn a_live_run_cannot_resume_the_run_that_blocked_its_task_before() {
    let (fixture, _worker) = fixture_with_worker("test_pipeline");
    let task = fixture.task();
    let earlier = fixture.pipeline_run(&task, "test_pipeline");
    fixture.admit(&earlier, &task);
    fixture.apply(
        &earlier,
        &task,
        FinalRecoveryDecision::Escalate {
            diagnosis: "the provider was unavailable".to_string(),
            human_action: "requeue once it is back".to_string(),
            summary: None,
            act: None,
        },
        None,
    );
    fixture
        .jobs
        .finalize_job_run(&earlier, JobRunState::Failed, Utc::now(), Some(1))
        .unwrap();
    assert_eq!(fixture.status(&task), "blocked");
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        &task,
        TaskAutomationUpdate {
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    let live = fixture.pipeline_run(&task, "test_pipeline");
    fixture.admit(&live, &task);

    let applied = fixture.apply(
        &live,
        &task,
        FinalRecoveryDecision::ResumeRun {
            run_id: earlier.clone(),
            reason: "the provider is back".to_string(),
        },
        None,
    );

    assert!(
        fixture
            .jobs
            .job_run_retries(&earlier, 1)
            .unwrap()
            .is_empty(),
        "no second run starts while the first is live"
    );
    assert!(
        matches!(applied, FinalRecoveryApplied::Escalated { .. }),
        "{applied:?}"
    );
    assert_eq!(fixture.status(&task), "blocked");
    let comments = task::get_task_comments(fixture.runtime.stored(), &task).unwrap();
    let reason = &comments.last().unwrap().message;
    assert!(
        reason.contains(&earlier) && reason.contains("the failed run is still live"),
        "{reason}"
    );
}

/// The answer may name any run and give any reason up to the decision's text
/// limit. The task's comment still says why the answer was refused.
fn the_longest_accepted_answer_keeps_the_refusal_explanation() {
    let fixture = fixture("[\"sol\"]");
    let task = fixture.task();
    let live = fixture.running_run(&task);
    fixture.admit(&live, &task);
    let longest = |start: &str| format!("{start:x<MAX_DECISION_TEXT_CHARS$}");

    let applied = fixture.apply(
        &live,
        &task,
        FinalRecoveryDecision::ResumeRun {
            run_id: longest("jrun-proposed-"),
            reason: longest("the provider is back "),
        },
        None,
    );

    assert!(
        matches!(applied, FinalRecoveryApplied::Escalated { .. }),
        "{applied:?}"
    );
    let comments = task::get_task_comments(fixture.runtime.stored(), &task).unwrap();
    let message = &comments.last().unwrap().message;
    for part in [
        "the failed run is still live",
        "jrun-proposed-",
        "the provider is back",
    ] {
        assert!(message.contains(part), "missing `{part}`: {message}");
    }
}

/// The blocked-task backstop decides after the failed run has ended, so its
/// `resume_run` still resumes that run.
fn the_blocked_task_backstop_still_resumes_the_failed_run() {
    let (fixture, mut worker) = fixture_with_worker("task_pr_pipeline");
    let (task, failed, recovery, episode) = fixture.blocked_backstop_episode(false);

    let applied = fixture.apply_backstop(
        &recovery,
        &episode,
        backstop_result(&[
            ("decision", json!("resume_run")),
            ("run_id", json!(failed)),
            ("reason", json!("the provider is back")),
            ("fault", json!("infrastructure")),
            ("fault_evidence", json!("fixture: the provider was down")),
        ]),
    );

    assert_eq!(applied["outcome"], "requeued", "{applied}");
    let resumed = fixture.jobs.job_run_retries(&failed, 1).unwrap();
    assert_eq!(resumed.len(), 1, "{}", fixture.comments_text(&task));
    worker.release_and_wait(&[resumed[0].run_id.clone()]);
}

crate::scenario_table!(
    resume_run_is_applied_only_outside_a_live_run,
    a_live_run_cannot_resume_the_run_that_blocked_its_task_before,
    the_longest_accepted_answer_keeps_the_refusal_explanation,
    the_blocked_task_backstop_still_resumes_the_failed_run,
);

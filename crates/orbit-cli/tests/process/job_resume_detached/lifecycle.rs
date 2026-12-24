//! Completion recovery through the production CLI resume, engine actions and
//! real task/run stores. Only the remote forge and prior worktree are fixtures.

use chrono::Utc;
use orbit_common::process::identity::{ProcessLiveness, probe_process_liveness};
use orbit_common::test_env;
use orbit_core::app::task;
use orbit_core::app::task::{FinalRecoveryCompletion, FinalRecoveryRequest};
use orbit_core::runtime::Run;
use orbit_core::test_support::fixture_engine::RunLifecycle;
use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
use orbit_core::test_support::fixture_engine::execute_deterministic_action;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{DeliveryRefusal, JobRunState, PipelineState};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::{Duration, Instant};

use super::unix::Fixture;

const JOB: &str = "resume_completion_fixture";

struct Delivery {
    cli: Fixture,
    runtime: Run,
    db: Connection,
    task: String,
    run: String,
    input: Value,
}

impl Delivery {
    fn new() -> Self {
        let cli = Fixture::new();
        let runtime =
            orbit_core::composition::from_roots(&cli.home.join(".orbit"), &cli.repo.join(".orbit"))
                .unwrap();
        let db = Connection::open(cli.home.join(".orbit/orbit.db")).unwrap();
        let task = cli.json(&[
            "task",
            "add",
            "--title",
            "Recover delivery",
            "--description",
            "Exercise completion recovery.",
            "--acceptance-criteria",
            "Delivery completes.",
            "--plan",
            "Implement and deliver the change.",
            "--complexity",
            "low",
            "--status",
            "backlog",
            "--json",
        ])["id"]
            .as_str()
            .unwrap()
            .to_string();
        let input = json!({"task_ids": [task], "completion": "done", "crew": "sol"});
        let run = "jrun-completion-source".to_string();
        insert_run(
            &db,
            &runtime.base().workspace_id().unwrap(),
            &run,
            None,
            &input,
        );
        let input = json!({
            "task_ids": [task], "completed_task_ids": [task], "completion": "done", "crew": "sol",
            "job_run_id": run, "workspace_path": cli.repo, "pr_number": "42",
            "head": "orbit/candidate", "published_head_sha": "candidate-sha", "base": "agent-main"
        });
        let run_record = orbit_core::app::run::show_job_run(&runtime, &run).unwrap();
        let worktree_path = orbit_core::test_support::fixture_engine::run_worktree_paths(
            &orbit_common::EnvSnapshot::capture(),
            &cli.repo,
            &run_record,
        )
        .unwrap()
        .into_iter()
        .next()
        .expect("completion fixture worktree path");
        crate::git_repo::init(&worktree_path);
        // The submitted run's identity is unavailable until admission allocated it.
        // Install the same worktree output that production checkpoint reuse carries.
        let mut state = PipelineState::new(run.clone(), JOB.into(), input.clone());
        let worktree = json!({"job_run_id": run, "workspace_path": worktree_path});
        state.record_step(0, JobRunState::Success, Some(worktree.clone()), None);
        state.record_pipeline_output("worktree", worktree);
        let implementation = json!({"implemented": true});
        state.record_step(1, JobRunState::Success, Some(implementation.clone()), None);
        state.record_pipeline_output("implement", implementation);
        state.record_step(3, JobRunState::Success, Some(Value::Null), None);
        state.record_pipeline_output("promote_no_diff", Value::Null);
        orbit_core::app::run::write_run_state(runtime.stored(), &run, &state).unwrap();
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(&task, TaskAutomationUpdate {
            status: Some(TaskStatus::InProgress), job_run_id: Some(run.clone()),
            execution_summary: Some("Outcome: success\nImplemented the delivery fixture and validated its output.".into()),
            ..Default::default()
        }).unwrap();
        // Inline host actions make this a deterministic job; resumed steps before
        // completion must reuse their checkpoints rather than executing the sentinels.
        let job = json!({"schemaVersion":2,"kind":"Job","metadata":{"name":JOB},"spec":{
            "state":"enabled","kind":"workflow","steps":[
                {"id":"worktree","default_input":{"result":{"status":"failed","run_id":"replayed-worktree"}},"spec":{"type":"deterministic","action":"pipeline_success_guard","config":{}}},
                {"id":"implement","default_input":{"result":{"status":"failed","run_id":"replayed-implementation"}},"spec":{"type":"deterministic","action":"pipeline_success_guard","config":{}}},
                {"id":"promote_tasks","default_input":input,"spec":{"type":"deterministic","action":"pr_promote","config":{}}},
                {"id":"promote_no_diff","when":"false","spec":{"type":"deterministic","action":"pr_promote","config":{}}},
                {"id":"complete_pr","default_input":input,"spec":{"type":"deterministic","action":"pr_complete","config":{}}}
            ]
        }});
        fs::write(
            cli.home
                .join(".orbit/resources/jobs")
                .join(format!("{JOB}.yaml")),
            serde_json::to_string_pretty(&job).unwrap(),
        )
        .unwrap();
        Self {
            cli,
            runtime,
            db,
            task,
            run,
            input,
        }
    }

    fn action(&self, action: &str) -> Result<Value, orbit_common::OrbitError> {
        execute_deterministic_action(
            &orbit_core::test_support::EngineHost::new(&self.runtime),
            action,
            &json!({}),
            &self.input,
            false,
            &HashMap::new(),
            None,
        )
    }

    fn promote(&self) {
        // No base-obsolescence check is needed for this already-published fixture.
        let mut input = self.input.clone();
        input.as_object_mut().unwrap().remove("base");
        let output = execute_deterministic_action(
            &orbit_core::test_support::EngineHost::new(&self.runtime),
            "pr_promote",
            &json!({}),
            &input,
            false,
            &HashMap::new(),
            None,
        )
        .unwrap();
        assert_eq!(self.status(), TaskStatus::Review);
        let mut state = orbit_core::app::run::read_run_state(self.runtime.stored(), &self.run)
            .unwrap()
            .unwrap();
        state.record_step(2, JobRunState::Success, Some(output.clone()), None);
        state.record_pipeline_output("promote_tasks", output);
        orbit_core::app::run::write_run_state(self.runtime.stored(), &self.run, &state).unwrap();
    }

    /// The early-implementation shape: promotion is not a reused checkpoint,
    /// so a lineage block readmits `in-progress` rather than restoring review.
    fn skip_promotion(&self) {
        let mut state = orbit_core::app::run::read_run_state(self.runtime.stored(), &self.run)
            .unwrap()
            .unwrap();
        state.step_states.insert(2, JobRunState::Skipped);
        state.step_outputs.remove(&2);
        orbit_core::app::run::write_run_state(self.runtime.stored(), &self.run, &state).unwrap();
        let path = self
            .cli
            .home
            .join(".orbit/resources/jobs")
            .join(format!("{JOB}.yaml"));
        let mut job: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        job["spec"]["steps"][2]["when"] = json!("false");
        fs::write(path, job.to_string()).unwrap();
    }

    /// A system failure-handoff block. `note` must carry the producer's `: run=<id>,` field.
    fn block_handoff(&self, event: &str, note: &str) {
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .apply_task_automation_update(
                &self.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Blocked),
                    status_event: Some(event.to_string()),
                    status_note: Some(note.to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(self.status(), TaskStatus::Blocked);
    }

    fn block(&self, run: &str) {
        task::apply_final_recovery(
            &self.runtime,
            &FinalRecoveryRequest {
                task_id: self.task.clone(),
                run_id: run.into(),
                observed: task::final_recovery_revision(
                    self.runtime.stored(),
                    &task::get_task(self.runtime.stored(), &self.task).unwrap(),
                )
                .unwrap(),
                repo_root: self.cli.repo.clone(),
                base_ref: "agent-main".into(),
                completion: FinalRecoveryCompletion::Done,
                requeue_bound: Default::default(),
            },
            Some(&json!({
                "decision": "escalate",
                "diagnosis": "Completion cannot proceed yet.",
                "human_action": "Resume after checks pass.",
            })),
        )
        .unwrap();
        assert_eq!(self.status(), TaskStatus::Blocked);
    }

    fn fail(&self, run: &str) {
        self.db
            .execute(
                "UPDATE job_runs SET state='failed', finished_at=?2 WHERE run_id=?1",
                params![run, Utc::now().to_rfc3339()],
            )
            .unwrap();
    }

    fn status(&self) -> TaskStatus {
        task::get_task(self.runtime.stored(), &self.task)
            .unwrap()
            .status
    }

    fn resume(&self, source: &str, expected: &str) -> String {
        // The fixture owns the detached worker from submission, so an assertion
        // below cannot unwind into removing the workspace while it still runs.
        let submitted = self.cli.submit_resume(source);
        let run = submitted["run_id"].as_str().unwrap().to_string();
        // These workers write their own terminal state. Keep killed-worker
        // reconciliation on the shared CLI poll path used by the other cases.
        let expected_state: JobRunState = expected.parse().unwrap();
        // Each phase owns its budget. A budget shared across both phases would
        // be spent by a slow terminal write, leaving the exit wait only the
        // remainder (down to nothing) even though cleanup had barely begun.
        let submitted_at = Instant::now();
        let state_deadline = submitted_at + Duration::from_secs(20);
        loop {
            let shown =
                orbit_core::app::run::show_job_run_observed(self.runtime.stored(), &run).unwrap();
            if shown.state == expected_state {
                break;
            }
            assert!(
                Instant::now() < state_deadline,
                "run did not reach {expected} within {:?}: {shown:?}",
                submitted_at.elapsed()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        let terminal_at = Instant::now();
        let completed = orbit_core::app::run::show_job_run(&self.runtime, &run).unwrap();
        assert_eq!(completed.retry_source_run_id.as_deref(), Some(source));
        // The terminal run write precedes task cleanup. Wait for the worker
        // to finish that cleanup before asserting task status or history;
        // observing `failed` alone can still find the task readmitted.
        let pid = completed.pid.expect("resumed run has a detached worker");
        let exit_deadline = terminal_at + Duration::from_secs(20);
        loop {
            let liveness = probe_process_liveness(pid, completed.pid_start_time.as_deref());
            if liveness == ProcessLiveness::Exited {
                break;
            }
            assert!(
                Instant::now() < exit_deadline,
                "resumed worker {pid} did not exit within {:?} of reaching {expected} \
                 ({:?} after submission): {completed:?}; {liveness:?}",
                terminal_at.elapsed(),
                submitted_at.elapsed()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        run
    }
}

fn insert_run(db: &Connection, workspace: &str, id: &str, parent: Option<&str>, input: &Value) {
    let now = Utc::now().to_rfc3339();
    db.execute("INSERT INTO job_runs (run_id,workspace_id,job_id,attempt,state,input_json,scheduled_at,started_at,finished_at,created_at,retry_source_run_id) VALUES (?1,?2,?3,1,'failed',?4,?5,?5,?5,?5,?6)", params![id,workspace,JOB,input.to_string(),now,parent]).unwrap();
}

fn isolated(name: &str) -> bool {
    // A local_shell waiter enters before this case creates its own resources.
    if crate::workflow_gate::wait_if_requested() {
        std::process::exit(0);
    }
    const MARKER: &str = "ORBIT_RESUME_LIFECYCLE_CHILD";
    if std::env::var(MARKER).ok().as_deref() == Some(name) {
        return true;
    }
    let root = tempfile::tempdir().unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    test_env::clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    let qualified = format!("job_resume_detached::lifecycle::{name}");
    command
        .args(["--exact", &qualified, "--nocapture", "--test-threads=1"])
        .env(MARKER, name)
        .env("HOME", root.path())
        .env("USERPROFILE", root.path())
        .current_dir(root.path());
    let logs = tempfile::tempdir().unwrap();
    let output = test_env::run_child_test(&mut command, &qualified, logs.path());
    test_env::assert_child_test_passed(&qualified, output.status, &output.stdout, &output.stderr);
    false
}

/// A shell forge substitute returns exactly the pinned PR. There is no network
/// or merge mutation; switching its response models delivery finishing elsewhere.
/// A red candidate check keeps these generic-resume scenarios on the failure
/// path. A required-review refusal is held and deliberately cannot be resumed
/// through generic checkpoint recovery.
fn forge(root: &std::path::Path, merged: bool) {
    let bin = root.join("bin");
    let install = !bin.exists();
    fs::create_dir_all(&bin).unwrap();
    let response = root.join("pr.json");
    fs::write(&response, json!({
        "state": if merged {"MERGED"} else {"OPEN"},
        "mergeStateStatus": "BLOCKED", "reviewDecision": "APPROVED",
        "headRefName": "orbit/candidate", "headRefOid": "candidate-sha", "baseRefName": "agent-main",
        "mergeCommit": if merged {json!({"oid":"landed-sha"})} else {Value::Null},
        "mergedAt": if merged {json!("2026-10-05T00:00:00Z")} else {Value::Null},
        "statusCheckRollup": [{"name":"test", "status":"COMPLETED", "conclusion":"FAILURE"}]
    }).to_string()).unwrap();
    let gh = bin.join("gh");
    fs::write(&gh, format!("#!/bin/sh\ncase \"$1 $2\" in\n 'pr view') cat '{}' ;;\n 'pr list') echo '[]' ;;\n *) echo \"Unexpected forge mutation: $*\" >&2; exit 1 ;;\nesac\n", response.display())).unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    // Install once in the isolated child before any runtime or worker starts.
    // Later forge responses change only the file, never the process environment.
    if install {
        unsafe {
            std::env::set_var(
                "PATH",
                format!(
                    "{}:{}",
                    bin.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            );
        }
    }
}

fn completion_resume_restores_review_and_completes_merged_pr() {
    let forge_root = tempfile::tempdir().unwrap();
    forge(forge_root.path(), false);
    let fx = Delivery::new();
    fx.promote();
    assert!(
        fx.action("pr_complete").is_err(),
        "pending delivery must fail before completion"
    );
    fx.block(&fx.run);
    fx.fail(&fx.run);
    let original_state = orbit_core::app::run::read_run_state(fx.runtime.stored(), &fx.run)
        .unwrap()
        .unwrap();
    let original_history = task::get_task_history(fx.runtime.stored(), &fx.task).unwrap();

    // First retry restores review, but the forge still refuses completion.
    let retry = fx.resume(&fx.run, "failed");
    assert_eq!(fx.status(), TaskStatus::Review);
    let history = task::get_task_history(fx.runtime.stored(), &fx.task).unwrap();
    assert_eq!(
        &history[..original_history.len()],
        original_history.as_slice()
    );
    let restoration = history.last().unwrap();
    assert_eq!(restoration.event, "resume_review_restored");
    assert_eq!(restoration.from_status, Some(TaskStatus::Blocked));
    assert_eq!(restoration.to_status, Some(TaskStatus::Review));
    assert!(restoration.note.as_ref().unwrap().contains(&retry));

    // Repeating completion-tail resume while already in review writes no
    // admission event, and never replays the implementation sentinels.
    let repeated = fx.resume(&retry, "failed");
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &fx.task).unwrap(),
        history
    );
    fx.block(&repeated);
    forge(forge_root.path(), true);
    let completed = fx.resume(&repeated, "success");
    assert_eq!(fx.status(), TaskStatus::Done);
    assert_eq!(
        task::get_task(fx.runtime.stored(), &fx.task)
            .unwrap()
            .job_run_id
            .as_deref(),
        Some(fx.run.as_str())
    );
    assert_eq!(
        orbit_core::app::run::read_run_state(fx.runtime.stored(), &fx.run)
            .unwrap()
            .unwrap(),
        original_state
    );
    let state = orbit_core::app::run::read_run_state(fx.runtime.stored(), &completed)
        .unwrap()
        .unwrap();
    assert_eq!(
        state.pipeline["complete_pr"]["completed_task_ids"],
        json!([fx.task])
    );
    assert_eq!(state.pipeline["complete_pr"]["merge"]["merged"], true);
    let history = task::get_task_history(fx.runtime.stored(), &fx.task).unwrap();
    assert!(
        history
            .last()
            .unwrap()
            .note
            .as_ref()
            .unwrap()
            .contains("merged as landed-sha")
    );
}

/// Resumed workers use the original checkpoint batch for delivery. Their
/// failure or orphan reconciliation must still block every readmitted task.
fn resumed_terminal_runs_block_readmitted_tasks() {
    for case in ["failed", "interrupted", "superseded"] {
        let fx = Delivery::new();
        fx.skip_promotion();
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &fx.task,
                orbit_core::test_support::fixture_engine::blocked_workflow_failure_update(
                    JOB, &fx.run, None, None,
                ),
            )
            .unwrap();
        let companion = fx.cli.json(&[
            "task",
            "add",
            "--title",
            "Companion delivery",
            "--description",
            "Exercise resumed bundle cleanup.",
            "--acceptance-criteria",
            "Resume cleans up the whole bundle.",
            "--plan",
            "Resume the bundle.",
            "--complexity",
            "low",
            "--status",
            "backlog",
            "--json",
        ])["id"]
            .as_str()
            .unwrap()
            .to_string();
        let descendant = "jrun-previous-resume";
        insert_run(
            &fx.db,
            &fx.runtime.base().workspace_id().unwrap(),
            descendant,
            Some(&fx.run),
            &json!({"task_ids": [companion]}),
        );
        // An earlier attempt changed this binding. Resume must restore the
        // checkpoint batch and couple this already-in-progress task as well.
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &companion,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::InProgress),
                    job_run_id: Some(descendant.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let input = if case == "interrupted" {
            // Jobs without an explicit task list still reconcile lineage tasks.
            json!({"completion": "done", "crew": "sol"})
        } else {
            json!({"task_ids": [fx.task, companion], "completion": "done", "crew": "sol"})
        };
        fx.db
            .execute(
                "UPDATE job_runs SET input_json=?2 WHERE run_id=?1",
                params![fx.run, input.to_string()],
            )
            .unwrap();
        let path = fx
            .cli
            .home
            .join(".orbit/resources/jobs")
            .join(format!("{JOB}.yaml"));
        let mut job: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        job["spec"]["steps"][4] = if case == "failed" {
            json!({"id": "fail_resume", "default_input": {"result": {"status": "failed", "run_id": "fixture_failure"}},
                "spec": {"type": "deterministic", "action": "pipeline_success_guard", "config": {}}})
        } else {
            fx.cli.gate.step("wait_resume")
        };
        fs::write(path, job.to_string()).unwrap();
        let retry = if case == "failed" {
            fx.resume(&fx.run, "failed")
        } else {
            let submitted = fx.cli.json(&["job", "resume", &fx.run, "--json"]);
            let retry = submitted["run_id"].as_str().unwrap().to_string();
            fx.cli.gate.wait_ready();
            let running = fx.cli.poll_run(&retry, "running", Duration::from_secs(20));
            assert_eq!(fx.status(), TaskStatus::InProgress);
            assert_eq!(
                task::get_task(fx.runtime.stored(), &companion)
                    .unwrap()
                    .status,
                TaskStatus::InProgress
            );
            if case == "superseded" {
                insert_run(
                    &fx.db,
                    &fx.runtime.base().workspace_id().unwrap(),
                    "jrun-unrelated",
                    None,
                    &json!({"task_ids": [fx.task]}),
                );
                orbit_core::test_support::EngineHost::new(&fx.runtime)
                    .apply_task_automation_update(
                        &fx.task,
                        TaskAutomationUpdate {
                            job_run_id: Some("jrun-unrelated".into()),
                            ..Default::default()
                        },
                    )
                    .unwrap();
            }
            let pid = running["run"]["pid"].as_u64().unwrap() as i32;
            assert_ne!(pid as u32, std::process::id());
            assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
            fx.cli.gate.release();
            fx.cli
                .poll_run(&retry, "interrupted", Duration::from_secs(20));
            retry
        };
        for id in [&fx.task, &companion] {
            let task = task::get_task(fx.runtime.stored(), id).unwrap();
            if case == "superseded" && id == &fx.task {
                assert_eq!(
                    task.status,
                    TaskStatus::InProgress,
                    "a newer binding is protected"
                );
                assert_eq!(task.job_run_id.as_deref(), Some("jrun-unrelated"));
                continue;
            }
            assert_eq!(
                task.status,
                TaskStatus::Blocked,
                "ORB-14346: {case} must not strand readmitted work"
            );
            assert_eq!(
                task.job_run_id.as_deref(),
                Some(fx.run.as_str()),
                "delivery keeps its checkpoint batch"
            );
            let history = task::get_task_history(fx.runtime.stored(), id).unwrap();
            let last = history.last().unwrap();
            assert_eq!(
                last.event,
                if case == "failed" {
                    "workflow_run_failed"
                } else {
                    "workflow_run_interrupted"
                }
            );
            assert_eq!(last.from_status, Some(TaskStatus::InProgress));
            assert!(last.note.as_ref().unwrap().contains(&retry));
        }
        if case == "failed" {
            let repeated = fx.resume(&retry, "failed");
            for id in [&fx.task, &companion] {
                let task = task::get_task(fx.runtime.stored(), id).unwrap();
                assert_eq!(
                    task.status,
                    TaskStatus::Blocked,
                    "repeated failures also clean up readmission"
                );
                let history = task::get_task_history(fx.runtime.stored(), id).unwrap();
                assert!(
                    history
                        .last()
                        .unwrap()
                        .note
                        .as_ref()
                        .unwrap()
                        .contains(&repeated)
                );
            }
        }
    }
}

fn completion_resume_cannot_invent_review_or_reverse_withdrawal() {
    let forge_root = tempfile::tempdir().unwrap();
    forge(forge_root.path(), true);
    for case in [
        "early",
        "missing_review",
        "missing_checkpoint",
        "no_authority",
        "unrelated",
        "superseding",
        "superseding_review",
        "manual_block",
        "proposed",
        "archived",
        "someday",
    ] {
        let fx = Delivery::new();
        if case != "early" && case != "missing_review" {
            fx.promote();
        }
        if case == "early" {
            orbit_core::test_support::EngineHost::new(&fx.runtime)
                .apply_task_automation_update(
                    &fx.task,
                    orbit_core::test_support::fixture_engine::blocked_workflow_failure_update(
                        JOB,
                        &fx.run,
                        Some("fixture_failure"),
                        Some("Implementation interrupted"),
                    ),
                )
                .unwrap();
        } else {
            fx.block(&fx.run);
        }
        fx.fail(&fx.run);
        let mut state = orbit_core::app::run::read_run_state(fx.runtime.stored(), &fx.run)
            .unwrap()
            .unwrap();
        match case {
            "early" | "missing_checkpoint" => {
                state.step_states.insert(2, JobRunState::Skipped);
                state.step_outputs.remove(&2);
                let path = fx
                    .cli
                    .home
                    .join(".orbit/resources/jobs")
                    .join(format!("{JOB}.yaml"));
                let mut job: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                job["spec"]["steps"][2]["when"] = json!("false");
                fs::write(path, job.to_string()).unwrap();
            }
            "missing_review" => {
                let output =
                    json!({"phase":"promote","performed_task_ids":[fx.task],"pr_number":"42"});
                state.record_step(2, JobRunState::Success, Some(output.clone()), None);
                state.record_pipeline_output("promote_tasks", output);
            }
            "no_authority" => {
                fx.db
                    .execute(
                        "UPDATE job_runs SET input_json=?2 WHERE run_id=?1",
                        params![
                            fx.run,
                            json!({"task_ids":[fx.task],"completion":"review","crew":"sol"})
                                .to_string()
                        ],
                    )
                    .unwrap();
            }
            "unrelated" | "superseding" | "superseding_review" => {
                let other = "jrun-superseding";
                insert_run(
                    &fx.db,
                    &fx.runtime.base().workspace_id().unwrap(),
                    other,
                    (case != "unrelated").then_some(fx.run.as_str()),
                    &json!({"task_ids":[fx.task]}),
                );
                orbit_core::test_support::EngineHost::new(&fx.runtime)
                    .apply_task_automation_update(
                        &fx.task,
                        TaskAutomationUpdate {
                            status: Some(TaskStatus::InProgress),
                            job_run_id: Some(other.to_string()),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                if case == "superseding_review" {
                    orbit_core::test_support::EngineHost::new(&fx.runtime)
                        .apply_task_automation_update(
                            &fx.task,
                            TaskAutomationUpdate {
                                status: Some(TaskStatus::Review),
                                ..Default::default()
                            },
                        )
                        .unwrap();
                }
                fx.block(other);
                fx.fail(other);
            }
            "manual_block" => {
                orbit_core::test_support::EngineHost::new(&fx.runtime)
                    .apply_task_automation_update(
                        &fx.task,
                        TaskAutomationUpdate {
                            status: Some(TaskStatus::InProgress),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                orbit_core::adapter::tool_execution::run_tool(
                    &fx.runtime,
                    "orbit.task.update",
                    json!({
                        "id":fx.task,"status":"blocked","model":"codex",
                        "note":"Operator holds this delivery."
                    }),
                )
                .unwrap();
            }
            "proposed" | "archived" | "someday" => {
                if case != "archived" {
                    orbit_core::adapter::tool_execution::run_tool(
                        &fx.runtime,
                        "orbit.task.update",
                        json!({"id":fx.task,"status":"backlog","model":"codex"}),
                    )
                    .unwrap();
                }
                orbit_core::adapter::tool_execution::run_tool(
                    &fx.runtime,
                    "orbit.task.update",
                    json!({"id":fx.task,"status":case,"model":"codex","note":"Withdraw delivery."}),
                )
                .unwrap();
            }
            _ => {}
        }
        orbit_core::app::run::write_run_state(fx.runtime.stored(), &fx.run, &state).unwrap();
        let before = task::get_task(fx.runtime.stored(), &fx.task).unwrap();
        // A task bound to a run outside this lineage is a foreign claim.
        // Resume refuses before it copies checkpoints; it does not start a
        // run that would later fail while attaching validation evidence.
        if case == "unrelated" {
            let output = fx
                .cli
                .command()
                .args(["job", "resume", &fx.run, "--json"])
                .assert()
                .failure()
                .get_output()
                .stderr
                .clone();
            let message = String::from_utf8(output).unwrap();
            assert!(
                message.contains("jrun-superseding") && message.contains(&before.id),
                "{message}"
            );
            assert!(
                message.contains("authorized rebind")
                    && message.contains("does not overwrite a foreign claim"),
                "{message}"
            );
            assert_eq!(
                task::get_task(fx.runtime.stored(), &fx.task).unwrap(),
                before,
                "unrelated binding stays untouched"
            );
            let children: i64 = fx
                .db
                .query_row(
                    "SELECT COUNT(*) FROM job_runs WHERE retry_source_run_id=?1",
                    [&fx.run],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(children, 0, "resume must not insert a run");
            assert!(
                fx.action("task_complete").is_err(),
                "{case}: completion guard remains authoritative"
            );
            assert!(
                !task::get_task_history(fx.runtime.stored(), &fx.task)
                    .unwrap()
                    .iter()
                    .any(|entry| entry.event == "resume_review_restored"),
                "{case}"
            );
            continue;
        }
        // An operator block or withdrawal now holds completion at its typed
        // promotion guard. Other cases still reach a genuine delivery failure.
        let not_promotable = matches!(case, "manual_block" | "proposed" | "archived" | "someday");
        let retry = fx.resume(&fx.run, if not_promotable { "held" } else { "failed" });
        if not_promotable {
            assert_eq!(
                orbit_core::app::run::show_job_run(&fx.runtime, &retry)
                    .unwrap()
                    .steps
                    .last()
                    .unwrap()
                    .error_code
                    .as_deref(),
                Some(DeliveryRefusal::TaskNotPromotable.error_code()),
                "{case}: the refusal preserves the operator's decision"
            );
        }
        let after = task::get_task(fx.runtime.stored(), &fx.task).unwrap();
        if case == "early" {
            assert_eq!(after.status, TaskStatus::Blocked);
        }
        assert!(
            !matches!(after.status, TaskStatus::Review | TaskStatus::Done),
            "{case} gained review authority"
        );
        if matches!(case, "manual_block" | "proposed" | "archived" | "someday") {
            assert_eq!(after, before, "{case} must remain untouched");
        }
        assert!(
            fx.action("task_complete").is_err(),
            "{case}: completion guard remains authoritative"
        );
        assert!(
            !task::get_task_history(fx.runtime.stored(), &fx.task)
                .unwrap()
                .iter()
                .any(|entry| entry.event == "resume_review_restored"),
            "{case}"
        );
    }
}

/// Note shapes written by `executor::automation::vcs::failure`. The assertion
/// is the resume outcome, not the wording.
fn failure_handoff_note(event: &str, run: &str) -> String {
    match event {
        "validation_environment_blocked" => format!(
            "required validation lacked a tool in its environment: run={run}, \
             failed_step=validate, candidate=abc, branch=orbit/candidate; the candidate was \
             not judged and no PR was opened"
        ),
        "pr_failure_handoff" => format!(
            "failure handoff published PR #7: run={run}, failed_step=validate, \
             original_base=base, target_base=agent-main, conflicts=none reported"
        ),
        "pr_conflict_blocked" => format!(
            "failure handoff published PR #7: run={run}, failed_step=sync_base, \
             original_base=base, target_base=agent-main, conflicts=src/lib.rs"
        ),
        "review_gate_escalation" => format!(
            "before-PR review gate stopped delivery: run={run}, failed_step=review_gate, \
             candidate=abc, branch=orbit/candidate; no PR was opened"
        ),
        _ => unreachable!("handoff note is only built for the four failure events"),
    }
}

fn latest_resume_event(fx: &Delivery) -> orbit_types::task::TaskHistoryEntry {
    task::get_task_history(fx.runtime.stored(), &fx.task)
        .unwrap()
        .into_iter()
        .rev()
        .find(|entry| {
            matches!(
                entry.event.as_str(),
                "resume_readmitted" | "resume_review_restored"
            )
        })
        .unwrap()
}

/// Promotion remains reused when a later non-completion step fails or the
/// scan exhausts the job. Neither skipped promotion nor an operator block
/// grants restoration authority.
fn resume_preserves_promotion_across_non_completion_tails() {
    let forge_root = tempfile::tempdir().unwrap();
    forge(forge_root.path(), false);
    for case in [
        "failed_tail",
        "post_completion_tail",
        "finished_scan",
        "early",
        "manual_block",
    ] {
        let fx = Delivery::new();
        if case == "early" {
            fx.skip_promotion();
        } else {
            fx.promote();
        }
        if case == "manual_block" {
            orbit_core::adapter::tool_execution::run_tool(
                &fx.runtime,
                "orbit.task.update",
                json!({
                    "id": fx.task, "status": "blocked", "model": "codex",
                    "note": "Operator holds this delivery."
                }),
            )
            .unwrap();
        } else {
            fx.block_handoff(
                "review_gate_escalation",
                &failure_handoff_note("review_gate_escalation", &fx.run),
            );
        }
        fx.fail(&fx.run);

        // Model a re-review tail after promotion. It must fail if executed;
        // the finished-scan case instead reuses its successful checkpoint.
        let path = fx
            .cli
            .home
            .join(".orbit/resources/jobs")
            .join(format!("{JOB}.yaml"));
        let mut job: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let tail = json!({
            "id": "re_review_tail",
            "default_input": {"result": {"status": "failed", "run_id": "tail-sentinel"}},
            "spec": {"type": "deterministic", "action": "pipeline_success_guard", "config": {}}
        });
        let mut state = orbit_core::app::run::read_run_state(fx.runtime.stored(), &fx.run)
            .unwrap()
            .unwrap();
        let tail_index = if case == "post_completion_tail" {
            // Successful PR completion may request re-review while leaving
            // the task in review, as the shipped workflow does after a rebase.
            let output = json!({"re_review_required": true});
            state.record_step(4, JobRunState::Success, Some(output.clone()), None);
            state.record_pipeline_output("complete_pr", output);
            job["spec"]["steps"].as_array_mut().unwrap().push(tail);
            5
        } else {
            job["spec"]["steps"][4] = tail;
            4
        };
        fs::write(path, job.to_string()).unwrap();
        if case == "finished_scan" {
            let output = json!({"status": "success"});
            state.record_step(tail_index, JobRunState::Success, Some(output.clone()), None);
            state.record_pipeline_output("re_review_tail", output);
        } else {
            state.record_step(tail_index, JobRunState::Failed, None, None);
        }
        orbit_core::app::run::write_run_state(fx.runtime.stored(), &fx.run, &state).unwrap();
        let original_history = task::get_task_history(fx.runtime.stored(), &fx.task).unwrap();
        let before = task::get_task(fx.runtime.stored(), &fx.task).unwrap();
        fx.resume(
            &fx.run,
            if case == "finished_scan" {
                "success"
            } else {
                "failed"
            },
        );
        let history = task::get_task_history(fx.runtime.stored(), &fx.task).unwrap();
        assert_eq!(
            &history[..original_history.len()],
            original_history.as_slice(),
            "{case}"
        );
        assert_eq!(
            orbit_core::app::run::read_run_state(fx.runtime.stored(), &fx.run)
                .unwrap()
                .unwrap(),
            state,
            "{case}"
        );
        if case == "manual_block" {
            assert_eq!(
                task::get_task(fx.runtime.stored(), &fx.task).unwrap(),
                before
            );
            assert_eq!(history, original_history, "operator block stays untouched");
        } else {
            let expected = if case == "early" {
                TaskStatus::InProgress
            } else {
                TaskStatus::Review
            };
            assert_eq!(
                fx.status(),
                if case == "early" {
                    TaskStatus::Blocked
                } else {
                    expected
                },
                "{case}: review stays restored; failed implementation is blocked"
            );
            let restored = latest_resume_event(&fx);
            assert_eq!(
                restored.event,
                if case == "early" {
                    "resume_readmitted"
                } else {
                    "resume_review_restored"
                },
                "{case}"
            );
            assert_eq!(restored.from_status, Some(TaskStatus::Blocked), "{case}");
            assert_eq!(restored.to_status, Some(expected), "{case}");
        }
    }
}

/// A lineage-owned failure-handoff block is resume provenance. The same event
/// naming a run outside the lineage, or a note that does not name a run, stays
/// blocked. After promotion, the handoff restores review instead of readmitting
/// implementation.
fn resume_readmits_lineage_failure_handoff_blocks() {
    let forge_root = tempfile::tempdir().unwrap();
    forge(forge_root.path(), false);

    // The existing core resume ownership matrix covers all four handoff
    // event forms and both malformed-note refusals at public admission.
    // Keep real CLI workers for unpromoted and promoted terminal outcomes.
    {
        let event = "pr_failure_handoff";
        let fx = Delivery::new();
        fx.skip_promotion();
        fx.block_handoff(event, &failure_handoff_note(event, &fx.run));
        fx.fail(&fx.run);
        fx.resume(&fx.run, "failed");
        assert_eq!(fx.status(), TaskStatus::Blocked, "{event}");
        let restored = latest_resume_event(&fx);
        assert_eq!(restored.event, "resume_readmitted", "{event}");
        assert_eq!(restored.from_status, Some(TaskStatus::Blocked), "{event}");
        assert_eq!(restored.to_status, Some(TaskStatus::InProgress), "{event}");
    }

    let fx = Delivery::new();
    fx.promote();
    fx.block_handoff(
        "pr_failure_handoff",
        &failure_handoff_note("pr_failure_handoff", &fx.run),
    );
    fx.fail(&fx.run);
    fx.resume(&fx.run, "failed");
    assert_eq!(fx.status(), TaskStatus::Review);
    let restored = latest_resume_event(&fx);
    assert_eq!(restored.event, "resume_review_restored");
    assert_eq!(restored.from_status, Some(TaskStatus::Blocked));
    assert_eq!(restored.to_status, Some(TaskStatus::Review));
}

#[test]
fn resume_lifecycle_contracts_0() {
    if !isolated("resume_lifecycle_contracts_0") {
        return;
    }
    for (name, check) in [
        (
            "completion_resume_restores_review_and_completes_merged_pr",
            completion_resume_restores_review_and_completes_merged_pr as fn(),
        ),
        (
            "resumed_terminal_runs_block_readmitted_tasks",
            resumed_terminal_runs_block_readmitted_tasks as fn(),
        ),
        (
            "completion_resume_cannot_invent_review_or_reverse_withdrawal",
            completion_resume_cannot_invent_review_or_reverse_withdrawal as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}

#[test]
fn resume_lifecycle_contracts_1() {
    if !isolated("resume_lifecycle_contracts_1") {
        return;
    }
    for (name, check) in [
        (
            "resume_preserves_promotion_across_non_completion_tails",
            resume_preserves_promotion_across_non_completion_tails as fn(),
        ),
        (
            "resume_readmits_lineage_failure_handoff_blocks",
            resume_readmits_lineage_failure_handoff_blocks as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}

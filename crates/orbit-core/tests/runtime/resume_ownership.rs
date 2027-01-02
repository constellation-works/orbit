//! Resume planning refuses a task bound to another machine's run before any
//! checkpoint, worktree, or validation input is reused. A binding still inside
//! the retry lineage keeps the checkpoint batch id. The attach guard still
//! rejects evidence from a run that does not own the task.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_core::app::run::JobRunCancelOutcome;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::Run;
use orbit_core::runtime::run::task_coupling::resumed_task_run_id;
use orbit_engine::Recovery;
use orbit_engine::ReviewGate;
use orbit_engine::RunLifecycle;
use orbit_store::TaskReservationReleaseReason;
use orbit_types::task::ExecutionLocation;
use orbit_types::task::{
    TASK_ARTIFACT_SCHEMA_VERSION, TaskComplexity, TaskDecision, TaskHistoryEntry, TaskStatus,
    TaskType,
};
use orbit_types::workflow::{DeliveryRefusal, JobRunState, PipelineState};
use serde_json::{Value, json};
use std::process::Command;
use std::sync::Arc;
use tempfile::TempDir;

const JOB: &str = "resume_binding_fixture";

const LOCAL_MACHINE: &str = "hm_local_resume";

const FOREIGN_MACHINE: &str = "hm_9ca6004473492f06";

const FOREIGN_NAME: &str = "Daniels-Mac-mini.local";

/// Which run of the split-set lineage is resumed, and how far it delivered.
#[derive(Clone, Copy, PartialEq)]
enum SplitSetResume {
    /// The held run itself.
    HeldSource,
    /// A failed descendant that never finished `pr_open`.
    DescendantHeldStepPending,
    /// A failed descendant that finished `pr_open` but not `pr_promote`.
    DescendantPromotionPending,
    /// A failed descendant whose only unfinished step delivers nothing.
    DescendantHoldResolved,
    /// A failed descendant with a downstream push that always skips.
    DescendantPushSkipped,
    /// A failed descendant that finished `pr_open` and `pr_promote` but
    /// not a downstream delivery step (`git_merge`).
    DescendantDownstreamPending,
}

fn run_isolated_test(test_name: &str) -> bool {
    const CHILD: &str = "ORBIT_TEST_RESUME_OWNERSHIP_CHILD";
    if std::env::var(CHILD).as_deref() == Ok(test_name) {
        return false;
    }
    let home = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    orbit_common::test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .args(["--exact", test_name, "--nocapture", "--test-threads=1"])
        .env(CHILD, test_name)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .current_dir(home.path());
    let logs = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let output = orbit_common::test_env::run_child_test(&mut command, test_name, logs.path());
    orbit_common::test_env::assert_child_test_passed(
        test_name,
        output.status,
        &output.stdout,
        &output.stderr,
    );
    true
}

struct Fixture {
    _root: TempDir,
    runtime: Run,
    jobs: Arc<JobRuns>,
    local: ExecutionLocation,
}

impl Fixture {
    fn new() -> Self {
        Self::new_for_job(JOB)
    }

    fn new_for_job(job: &str) -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        // The substitute stays alive until this directory is removed, so a
        // resumed run's worker does not exit and interrupt the run mid-assert.
        crate::worker_fixture::install(root.path(), "removed");
        let global = root.path().join("home/.orbit");
        let repo = root.path().join("repo");
        let jobs_dir = global.join("resources/jobs");
        std::fs::create_dir_all(&jobs_dir).unwrap();
        std::fs::create_dir_all(repo.join(".orbit")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        assert_eq!(
            std::path::Path::new(git(&repo, &["rev-parse", "--show-toplevel"]).trim()),
            repo.canonicalize().unwrap(),
        );
        std::fs::write(
            jobs_dir.join(format!("{job}.yaml")),
            format!(
                "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {job}\nspec:\n  state: enabled\n  steps: []\n"
            ),
        )
        .unwrap();
        let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap();
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
        );
        let local = ExecutionLocation {
            machine_id: LOCAL_MACHINE.into(),
            machine_name: Some("dk-server-1".into()),
        };
        Self {
            _root: root,
            runtime,
            jobs,
            local,
        }
    }

    /// Replace the fixture job's steps with the given IDs, actions and conditions.
    /// The substitute worker never runs them; resume planning reads them.
    fn set_job_steps(&self, steps: &[(&str, &str, Option<&str>)]) {
        let steps: String = steps
            .iter()
            .map(|(id, action, when)| {
                let when = when.map_or_else(String::new, |expr| format!("      when: {expr:?}\n"));
                format!(
                    "    - id: {id}\n{when}      spec:\n        type: deterministic\n        \
                     action: {action}\n"
                )
            })
            .collect();
        std::fs::write(
            self._root
                .path()
                .join(format!("home/.orbit/resources/jobs/{JOB}.yaml")),
            format!(
                "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {JOB}\nspec:\n  \
                 state: enabled\n  steps:\n{steps}"
            ),
        )
        .unwrap();
    }

    /// Settle a running run as held on the `pr_open` quota.
    fn hold_run(&self, run: &str) {
        self.hold_run_for(run, DeliveryRefusal::ForgeObservationUnavailable);
    }

    /// Settle a running run as held on `refusal`.
    fn hold_run_for(&self, run: &str, refusal: DeliveryRefusal) {
        let now = Utc::now();
        self.jobs
            .complete_job_run_step(
                run,
                &orbit_store::contract::JobRunStepParams {
                    lock_wait_ms: None,
                    step_index: 1,
                    target_type: orbit_types::workflow::JobTargetType::Activity,
                    target_id: "diagnostic".into(),
                    started_at: now,
                    finished_at: now,
                    duration_ms: Some(1),
                    exit_code: None,
                    agent_response_json: None,
                    state: JobRunState::Held,
                    error_code: Some(refusal.error_code().into()),
                    error_message: Some("held by the fixture".into()),
                },
            )
            .unwrap();
        self.jobs
            .finalize_job_run(run, JobRunState::Held, now, None)
            .unwrap();
    }

    fn corrupt_run_state(&self, run: &str) {
        let workspace = self.runtime.base().workspace_id().unwrap();
        self.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .with_transaction(|tx| {
                let changed = tx
                    .connection()
                    .execute(
                        "UPDATE job_run_states SET pipeline_state_json='{' \
                         WHERE workspace_id=?1 AND run_id=?2",
                        rusqlite::params![workspace, run],
                    )
                    .map_err(|error| OrbitError::Store(error.to_string()))?;
                assert_eq!(changed, 1, "{run} has a checkpoint to damage");
                Ok(())
            })
            .unwrap();
    }

    fn located(&self, location: ExecutionLocation) -> Arc<JobRuns> {
        self.jobs.with_execution_location(Some(location))
    }

    fn task(&self) -> String {
        orbit_core::app::task::add_task(
            &self.runtime,
            TaskAddParams {
                title: "Resume binding".into(),
                description: "A delivery whose binding resume must honor.".into(),
                acceptance_criteria: vec!["Resume honors the binding.".into()],
                plan: "1. Resume only the owning lineage.".into(),
                complexity: TaskComplexity::Low,
                task_type: Some(TaskType::Bug),
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    fn bind(&self, task: &str, run: &str) {
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .apply_task_automation_update(
                task,
                orbit_engine::TaskAutomationUpdate {
                    status: Some(TaskStatus::InProgress),
                    job_run_id: Some(run.to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
    }

    /// A failed run whose reused worktree checkpoint and stored input name `batch`.
    fn failed_run(&self, jobs: &JobRuns, task: &str, batch: &str, parent: Option<&str>) -> String {
        let run = self.running_run(jobs, task, batch, parent);
        jobs.finalize_job_run(&run, JobRunState::Failed, Utc::now(), Some(1u64))
            .unwrap();
        run
    }

    /// Every run id, and the task with its history.
    fn runs_and_task(&self, task: &str) -> (Vec<String>, String) {
        let runs = orbit_core::app::run::list_job_runs(&self.runtime, Default::default())
            .unwrap()
            .into_iter()
            .map(|run| run.run_id)
            .collect();
        let stored = self.runtime.stored();
        (
            runs,
            format!(
                "{:?} {:?}",
                task::get_task(stored, task).unwrap(),
                task::get_task_history(stored, task).unwrap()
            ),
        )
    }

    /// The same run before it stops.
    fn running_run(&self, jobs: &JobRuns, task: &str, batch: &str, parent: Option<&str>) -> String {
        let input = json!({
            "task_ids": [task],
            "job_run_id": batch,
            "completion": "done",
        });
        let run = jobs
            .insert_job_run(
                JOB,
                1,
                Utc::now(),
                Some(json!({"task_ids": [task]})),
                parent.map(str::to_string),
            )
            .unwrap();
        self.stamp_input(&run.run_id, &input);
        let mut state = PipelineState::new(run.run_id.clone(), JOB.into(), input);
        // A resume refuses reused checkpoints whose worktree is gone, so the
        // recorded checkout exists.
        let checkout = self._root.path().join("worktree");
        std::fs::create_dir_all(&checkout).unwrap();
        let worktree = json!({
            "job_run_id": batch,
            "batch_id": batch,
            "workspace_path": checkout,
            "task_ids": [task],
        });
        state.record_step(0, JobRunState::Success, Some(worktree.clone()), None);
        state.record_pipeline_output("worktree", worktree);
        jobs.write_run_state(&run.run_id, &state).unwrap();
        jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
            .unwrap();
        run.run_id
    }

    fn stamp_input(&self, run: &str, input: &Value) {
        let workspace = self.runtime.base().workspace_id().unwrap();
        self.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .with_transaction(|tx| {
                tx.connection()
                    .execute(
                        "UPDATE job_runs SET input_json=?3 WHERE workspace_id=?1 AND run_id=?2",
                        rusqlite::params![workspace, run, input.to_string()],
                    )
                    .map_err(|error| OrbitError::Store(error.to_string()))?;
                Ok(())
            })
            .unwrap();
    }
}

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let mut command = crate::git_test_support::command();
    let output = command
        .current_dir(repo)
        .env("GIT_ALLOW_PROTOCOL", "file")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// Two deterministic stops with real resume admission in between. The worker
/// substitute holds the resumed owner alive while we checkpoint its reviewer;
/// no provider timing or concurrent editing is needed.
#[cfg(unix)]
#[test]
fn checkpoint_resume_preserves_the_later_interrupted_review_repair() {
    if run_isolated_test(
        "resume_ownership::checkpoint_resume_preserves_the_later_interrupted_review_repair",
    ) {
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    std::fs::write(
        home.join(".gitconfig"),
        "[protocol]\nallow = never\n[protocol \"file\"]\nallow = always\n",
    )
    .unwrap();
    // Older already-resumed runs can still contain a carried record. Check
    // that guard too, including a different step/attempt on the current run.
    for stale in ["none", "ancestor", "attempt", "step", "legacy"] {
        let job = "task_pr_pipeline";
        let fx = Fixture::new_for_job(job);
        let repo = fx._root.path().join("repo");
        git(&repo, &["config", "user.name", "fixture"]);
        git(&repo, &["config", "user.email", "fixture@example.test"]);
        std::fs::write(repo.join("repair.rs"), "// candidate\n").unwrap();
        git(&repo, &["add", "repair.rs"]);
        git(&repo, &["commit", "-q", "-m", "candidate"]);
        let head = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        let origin = fx._root.path().join("origin.git");
        git(&repo, &["init", "--bare", "-q", origin.to_str().unwrap()]);
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        let task = fx.task();
        let source = fx
            .located(fx.local.clone())
            .insert_job_run(job, 1, Utc::now(), Some(json!({"task_ids": [task]})), None)
            .unwrap();
        fx.bind(&task, &source.run_id);
        let mut checkpoint = PipelineState::new(
            source.run_id.clone(),
            job.into(),
            source.input.clone().unwrap(),
        );
        let worktree = json!({
            "workspace_path": repo, "job_run_id": source.run_id, "task_ids": [task],
        });
        checkpoint.record_step(0, JobRunState::Success, Some(worktree.clone()), None);
        checkpoint.record_pipeline_output("worktree", worktree);
        checkpoint.record_pipeline_output(
            "review_gate_admit",
            crate::review_admission_shape::admitted_review("first-attempt", "lineage", "HEAD"),
        );
        fx.jobs
            .write_run_state(&source.run_id, &checkpoint)
            .unwrap();
        // A staged edit and a later unstaged edit must both be kept without
        // changing the candidate's real index.
        std::fs::write(repo.join("repair.rs"), "// first repair\n").unwrap();
        git(&repo, &["add", "repair.rs"]);
        let index = git(&repo, &["write-tree"]);
        fx.jobs
            .mark_job_run_running(
                &source.run_id,
                Utc::now() - chrono::Duration::minutes(10),
                999_999,
            )
            .unwrap();
        assert_eq!(
            orbit_core::app::run::show_job_run(&fx.runtime, &source.run_id)
                .unwrap()
                .state,
            JobRunState::Interrupted,
        );
        let first_state = fx.jobs.read_run_state(&source.run_id).unwrap().unwrap();
        let first = first_state.pipeline["interrupted_review"].clone();
        assert_eq!(first["run_id"], source.run_id, "{stale}: {first}");
        let first_ref = first["repair_ref"].as_str().unwrap();
        let first_commit = first["repair_commit"].as_str().unwrap();
        assert_eq!(
            first_ref,
            format!("refs/orbit/candidates/{task}/{}-review", source.run_id)
        );
        assert_eq!(
            git(&repo, &["show", &format!("{first_ref}:repair.rs")]),
            "// first repair\n"
        );

        let resumed = orbit_core::app::run::submit_resume_run(
            &fx.runtime,
            &source.run_id,
            Some("operator"),
            None,
        )
        .expect("resume the interrupted owner from its checkpoints");
        let mut seeded = fx.jobs.read_run_state(&resumed.run_id).unwrap().unwrap();
        assert_eq!(seeded.step_output(0), first_state.step_output(0));
        assert!(
            seeded.pipeline.get("interrupted_review").is_none(),
            "{stale}"
        );
        assert_eq!(
            fx.jobs
                .get_job_run(&resumed.run_id)
                .unwrap()
                .unwrap()
                .retry_source_run_id,
            Some(source.run_id.clone()),
        );
        if stale != "none" {
            let mut inherited = first.clone();
            match stale {
                "attempt" => inherited["run_id"] = json!(resumed.run_id),
                "step" => {
                    inherited["run_id"] = json!(resumed.run_id);
                    inherited["attempt_id"] = json!("second-attempt");
                    inherited["step_id"] = json!("landing_review");
                }
                "legacy" => {
                    inherited.as_object_mut().unwrap().remove("run_id");
                }
                _ => {}
            }
            seeded.pipeline["interrupted_review"] = inherited;
        }
        fx.jobs.write_run_state(&resumed.run_id, &seeded).unwrap();
        // The live engine checkpoint merges keys into the resumed pipeline;
        // an inherited record survives this write and must not suppress B.
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .checkpoint_step(
                &resumed.run_id,
                1,
                "review_gate_admit",
                &crate::review_admission_shape::admitted_review(
                    "second-attempt",
                    "lineage",
                    "HEAD",
                ),
                &Default::default(),
                &Default::default(),
            )
            .unwrap();
        std::fs::write(repo.join("repair.rs"), "// first repair\n// later repair\n").unwrap();
        std::fs::write(repo.join("later.rs"), "// later untracked repair\n").unwrap();
        let status = git(&repo, &["status", "--porcelain"]);
        let cancel = orbit_core::app::run::cancel_job_run(&fx.runtime, &resumed.run_id).unwrap();
        assert_eq!(cancel.final_state, "cancelled", "{stale}: {cancel:?}");
        let second_state = fx.jobs.read_run_state(&resumed.run_id).unwrap().unwrap();
        let second = &second_state.pipeline["interrupted_review"];
        assert_eq!(second["run_id"], resumed.run_id, "{stale}: {second}");
        assert_eq!(second["step_id"], "review", "{stale}: {second}");
        assert_eq!(second["attempt_id"], "second-attempt", "{stale}: {second}");
        assert_eq!(second["carried"], true, "{stale}: {second}");
        let second_ref = second["repair_ref"].as_str().unwrap();
        assert_eq!(
            second_ref,
            format!("refs/orbit/candidates/{task}/{}-review", resumed.run_id)
        );
        assert_ne!(second_ref, first_ref, "{stale}");
        assert_ne!(second["repair_commit"], first["repair_commit"], "{stale}");
        assert_eq!(
            git(&origin, &["show", &format!("{second_ref}:repair.rs")]),
            "// first repair\n// later repair\n"
        );
        assert_eq!(
            git(&origin, &["show", &format!("{second_ref}:later.rs")]),
            "// later untracked repair\n"
        );
        assert_eq!(
            git(&repo, &["rev-parse", &format!("{second_ref}^")]).trim(),
            head
        );
        assert_eq!(git(&repo, &["rev-parse", first_ref]).trim(), first_commit);
        assert_eq!(
            fx.jobs.read_run_state(&source.run_id).unwrap().unwrap(),
            first_state
        );
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]).trim(), head);
        assert_eq!(git(&repo, &["branch", "--show-current"]).trim(), "main");
        assert_eq!(git(&repo, &["write-tree"]), index);
        assert_eq!(git(&repo, &["status", "--porcelain"]), status);
        let comments = task::get_task_comments(fx.runtime.stored(), &task).unwrap();
        for repair_ref in [first_ref, second_ref] {
            assert_eq!(
                comments
                    .iter()
                    .filter(|comment| comment.message.contains(repair_ref))
                    .count(),
                1,
                "{stale}: {comments:?}"
            );
        }
        // Repeated stop requests must not mint another repair or comment.
        assert_eq!(
            orbit_core::app::run::cancel_job_run(&fx.runtime, &resumed.run_id)
                .unwrap()
                .outcome,
            JobRunCancelOutcome::AlreadyTerminal
        );
        assert_eq!(
            fx.jobs
                .read_run_state(&resumed.run_id)
                .unwrap()
                .unwrap()
                .pipeline["interrupted_review"],
            *second
        );
        assert_eq!(
            task::get_task_comments(fx.runtime.stored(), &task).unwrap(),
            comments
        );
        assert_eq!(
            git(&repo, &["rev-parse", second_ref]).trim(),
            second["repair_commit"].as_str().unwrap()
        );
    }
}

#[test]
fn resume_refuses_a_task_bound_to_another_machines_run_before_any_step() {
    if run_isolated_test(
        "resume_ownership::resume_refuses_a_task_bound_to_another_machines_run_before_any_step",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task = fx.task();
    let local_jobs = fx.located(fx.local.clone());
    let source = fx.failed_run(&local_jobs, &task, "placeholder", None);
    // The foreign task must be found through the reused worktree checkpoint.
    let source_input = json!({
        "job_run_id": source,
        "completion": "done",
    });
    fx.stamp_input(&source, &source_input);
    let mut owned = PipelineState::new(source.clone(), JOB.into(), source_input);
    let worktree = json!({
        "job_run_id": source,
        "batch_id": source,
        "workspace_path": "/fixture/worktree",
        "task_ids": [task],
    });
    owned.record_step(0, JobRunState::Success, Some(worktree.clone()), None);
    owned.record_pipeline_output("worktree", worktree);
    fx.jobs.write_run_state(&source, &owned).unwrap();
    let foreign = ExecutionLocation {
        machine_id: FOREIGN_MACHINE.into(),
        machine_name: Some(FOREIGN_NAME.into()),
    };
    let foreign_run = fx.failed_run(&fx.located(foreign.clone()), &task, "foreign-batch", None);
    fx.bind(&task, &foreign_run);
    let bound = task::get_task(fx.runtime.stored(), &task).unwrap();
    assert_eq!(bound.job_run_id.as_deref(), Some(foreign_run.as_str()));
    assert_eq!(bound.job_run_machine.as_ref(), Some(&foreign));
    let runs_before = fx.jobs.list_job_runs(JOB).unwrap();
    let state_before = fx.jobs.read_run_state(&source).unwrap().unwrap();
    let history_before = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    let artifacts_before = task::get_task_artifacts(fx.runtime.stored(), &task).unwrap();

    let error =
        orbit_core::app::run::submit_resume_run(&fx.runtime, &source, Some("operator"), None)
            .expect_err("a foreign binding must refuse resume");

    let OrbitError::JobValidation(message) = error else {
        panic!("resume must refuse before inserting a run: {error}");
    };
    assert!(message.contains(&task), "{message}");
    assert!(message.contains(&foreign_run), "{message}");
    assert!(message.contains(FOREIGN_MACHINE), "{message}");
    assert!(message.contains(FOREIGN_NAME), "{message}");
    assert!(message.contains(&source), "{message}");
    assert!(
        message.contains("authorized rebind"),
        "the refusal must name the supported next action: {message}"
    );
    assert!(
        message.contains("does not overwrite a foreign claim"),
        "{message}"
    );
    assert_eq!(
        fx.jobs.list_job_runs(JOB).unwrap().len(),
        runs_before.len(),
        "resume must not insert a run"
    );
    assert!(
        fx.jobs
            .list_job_runs(JOB)
            .unwrap()
            .iter()
            .all(|run| run.retry_source_run_id.is_none()),
        "no resumed run is linked"
    );
    assert_eq!(
        fx.jobs.read_run_state(&source).unwrap().unwrap(),
        state_before,
        "source checkpoints stay unread for a new run"
    );
    let task_after = task::get_task(fx.runtime.stored(), &task).unwrap();
    assert_eq!(task_after.job_run_id, bound.job_run_id);
    assert_eq!(task_after.job_run_machine, bound.job_run_machine);
    assert_eq!(task_after.status, bound.status);
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &task).unwrap(),
        history_before
    );
    assert_eq!(
        task::get_task_artifacts(fx.runtime.stored(), &task).unwrap(),
        artifacts_before,
        "validation evidence is not attached"
    );
}

#[test]
fn resume_of_a_lineage_binding_keeps_the_checkpoint_batch_id() {
    if run_isolated_test(
        "resume_ownership::resume_of_a_lineage_binding_keeps_the_checkpoint_batch_id",
    ) {
        return;
    }
    let fx = Fixture::new();
    let local_jobs = fx.located(fx.local.clone());

    // Still bound to the source run: admit, and do not rewrite ownership ids
    // onto the new run.
    let source_task = fx.task();
    let source = fx.failed_run(&local_jobs, &source_task, "placeholder", None);
    let source_input = json!({
        "task_ids": [source_task],
        "job_run_id": source,
        "completion": "done",
    });
    fx.stamp_input(&source, &source_input);
    let mut source_state = PipelineState::new(source.clone(), JOB.into(), source_input);
    let worktree = json!({
        "job_run_id": source,
        "batch_id": source,
        "task_ids": [source_task],
    });
    source_state.record_step(0, JobRunState::Success, Some(worktree.clone()), None);
    source_state.record_pipeline_output("worktree", worktree);
    source_state.record_steering_snapshot(
        &source_task,
        "implement",
        Some(orbit_types::workflow::CommentLogMark {
            position: 0,
            at: Utc::now(),
        }),
    );
    source_state.steering_rounds.insert(
        source_task.clone(),
        vec![orbit_types::workflow::SteeringRound {
            admitted_at: Utc::now(),
            outstanding: Vec::new(),
            candidate_source: None,
        }],
    );
    fx.jobs.write_run_state(&source, &source_state).unwrap();
    fx.bind(&source_task, &source);
    let admitted =
        orbit_core::app::run::submit_resume_run(&fx.runtime, &source, Some("operator"), None)
            .expect("a task bound to its source run still resumes");
    let seeded = fx.jobs.read_run_state(&admitted.run_id).unwrap().unwrap();
    assert_eq!(
        seeded.run_id, admitted.run_id,
        "the document id is re-keyed"
    );
    assert!(
        seeded.steering_watermarks.is_empty(),
        "a steering watermark names what one run's prompts carried; the resume starts its own"
    );
    assert!(
        seeded.steering_rounds.is_empty(),
        "steering rounds are one run's budget; the resume starts with all of its own"
    );
    assert_eq!(
        seeded.step_output(0).unwrap()["job_run_id"],
        json!(source),
        "checkpoint ownership stays the batch that created the worktree"
    );
    assert_eq!(seeded.initial_input["job_run_id"], json!(source));
    assert_eq!(
        fx.jobs
            .get_job_run(&admitted.run_id)
            .unwrap()
            .unwrap()
            .input
            .unwrap()["job_run_id"],
        json!(source)
    );
    let rebound = task::get_task(fx.runtime.stored(), &source_task).unwrap();
    assert_eq!(rebound.job_run_id.as_deref(), Some(source.as_str()));
    assert_eq!(rebound.job_run_machine.as_ref(), Some(&fx.local));

    // Re-keyed flow: the task is bound to a descendant, checkpoints name the
    // ancestor batch, and reconcile restamps onto that batch without rewriting
    // the checkpoint ownership id onto the new run.
    let batch_task = fx.task();
    let ancestor = fx.failed_run(&local_jobs, &batch_task, "placeholder", None);
    let ancestor_input = json!({
        "task_ids": [batch_task],
        "job_run_id": ancestor,
        "completion": "done",
    });
    fx.stamp_input(&ancestor, &ancestor_input);
    let mut ancestor_state = PipelineState::new(ancestor.clone(), JOB.into(), ancestor_input);
    let ancestor_output = json!({
        "job_run_id": ancestor,
        "batch_id": ancestor,
        "task_ids": [batch_task],
    });
    ancestor_state.record_step(0, JobRunState::Success, Some(ancestor_output.clone()), None);
    ancestor_state.record_pipeline_output("worktree", ancestor_output);
    fx.jobs.write_run_state(&ancestor, &ancestor_state).unwrap();
    let descendant = fx.failed_run(
        &local_jobs,
        &batch_task,
        ancestor.as_str(),
        Some(ancestor.as_str()),
    );
    fx.bind(&batch_task, &descendant);
    let resumed =
        orbit_core::app::run::submit_resume_run(&fx.runtime, &descendant, Some("operator"), None)
            .expect("a lineage restamp still resumes");
    let seeded = fx.jobs.read_run_state(&resumed.run_id).unwrap().unwrap();
    assert_eq!(
        seeded.step_output(0).unwrap()["job_run_id"],
        json!(ancestor)
    );
    assert_eq!(seeded.initial_input["job_run_id"], json!(ancestor));
    assert_ne!(seeded.run_id, ancestor);
    assert_eq!(
        task::get_task(fx.runtime.stored(), &batch_task)
            .unwrap()
            .job_run_id
            .as_deref(),
        Some(ancestor.as_str()),
        "lineage reconcile restamps onto the checkpoint batch"
    );
    // Handoff provenance is decided during public resume admission, before
    // the worker executes. Real terminal cleanup and promotion/completion
    // remain covered by the CLI lifecycle carriers.
    resume_handoff_admission_cases();
}

fn resume_handoff_admission_cases() {
    for (event, note_kind, promoted) in [
        ("validation_environment_blocked", "owned", false),
        ("pr_failure_handoff", "owned", false),
        ("pr_conflict_blocked", "owned", false),
        ("review_gate_escalation", "owned", false),
        ("pr_failure_handoff", "outside", false),
        ("validation_environment_blocked", "missing", false),
        // The typed decision alone names the run; the note names none.
        ("validation_environment_blocked", "typed", false),
        ("pr_failure_handoff", "owned", true),
    ] {
        let fx = Fixture::new();
        let task = fx.task();
        let source = fx.failed_run(&fx.located(fx.local.clone()), &task, "placeholder", None);
        let input = json!({"task_ids": [task], "job_run_id": source, "completion": "done"});
        fx.stamp_input(&source, &input);
        // Resolve the same host actions used by the CLI completion fixture:
        // restoration requires a successful reused pr_promote checkpoint,
        // never a step name or agent-provided claim.
        let job = json!({"schemaVersion": 2, "kind": "Job", "metadata": {"name": JOB},
        "spec": {"state": "enabled", "kind": "workflow", "steps": [
            {"id": "worktree", "spec": {"type": "deterministic", "action": "pipeline_success_guard", "config": {}}},
            {"id": "promote_tasks", "when": promoted.to_string(),
             "spec": {"type": "deterministic", "action": "pr_promote", "config": {}}},
            {"id": "complete_pr", "spec": {"type": "deterministic", "action": "pr_complete", "config": {}}}
        ]}});
        std::fs::write(
            fx._root
                .path()
                .join("home/.orbit/resources/jobs")
                .join(format!("{JOB}.yaml")),
            job.to_string(),
        )
        .unwrap();
        let mut state = PipelineState::new(source.clone(), JOB.into(), input);
        let worktree = json!({"job_run_id": source, "batch_id": source, "task_ids": [task]});
        state.record_step(0, JobRunState::Success, Some(worktree.clone()), None);
        state.record_pipeline_output("worktree", worktree);
        fx.bind(&task, &source);
        if promoted {
            orbit_core::test_support::EngineHost::new(&fx.runtime)
                .apply_task_automation_update(
                    &task,
                    orbit_engine::TaskAutomationUpdate {
                        status: Some(TaskStatus::Review),
                        external_refs: vec![orbit_types::task::ExternalRef {
                            system: "github-pr".into(),
                            id: "42".into(),
                            url: None,
                        }],
                        ..Default::default()
                    },
                )
                .unwrap();
            let output =
                json!({"phase": "promote", "performed_task_ids": [task], "pr_number": "42"});
            state.record_step(1, JobRunState::Success, Some(output.clone()), None);
            state.record_pipeline_output("promote_tasks", output);
        } else {
            state.record_step(1, JobRunState::Skipped, None, None);
        }
        fx.jobs.write_run_state(&source, &state).unwrap();
        let note_run = if note_kind == "outside" {
            "jrun-outside-lineage"
        } else {
            &source
        };
        let note = if matches!(note_kind, "missing" | "typed") {
            "required validation lacked a tool in its environment: failed_step=validate".into()
        } else {
            resume_handoff_note(event, note_run)
        };
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &task,
                orbit_engine::TaskAutomationUpdate {
                    status: Some(TaskStatus::Blocked),
                    status_event: Some(event.into()),
                    status_note: Some(note),
                    status_decision: (note_kind == "typed").then(|| {
                        orbit_types::task::TaskDecision::RunTransition {
                            run_id: source.clone(),
                            failure: None,
                        }
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        let before = task::get_task(fx.runtime.stored(), &task).unwrap();
        let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
        let resumed =
            orbit_core::app::run::submit_resume_run(&fx.runtime, &source, Some("operator"), None)
                .unwrap();
        let after = task::get_task(fx.runtime.stored(), &task).unwrap();
        let after_history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
        assert_eq!(
            &after_history[..history.len()],
            history.as_slice(),
            "{event}/{note_kind}"
        );
        assert_eq!(fx.jobs.read_run_state(&source).unwrap().unwrap(), state);
        let seeded = fx.jobs.read_run_state(&resumed.run_id).unwrap().unwrap();
        assert_eq!(seeded.run_id, resumed.run_id);
        assert_eq!(seeded.step_output(0), state.step_output(0));
        assert_eq!(seeded.step_output(1), state.step_output(1));
        assert_eq!(seeded.initial_input["job_run_id"], source);
        assert_eq!(
            fx.jobs
                .get_job_run(&resumed.run_id)
                .unwrap()
                .unwrap()
                .retry_source_run_id,
            Some(source.clone()),
        );
        if !matches!(note_kind, "owned" | "typed") {
            assert_eq!(
                after, before,
                "{event}/{note_kind}: unauthorized block stays untouched"
            );
            assert_eq!(
                after_history, history,
                "{event}/{note_kind}: no restoration event"
            );
        } else {
            let expected = if promoted {
                TaskStatus::Review
            } else {
                TaskStatus::InProgress
            };
            assert_eq!(after.status, expected, "{event}/{promoted}");
            assert_eq!(after.job_run_id.as_deref(), Some(source.as_str()));
            let restored = after_history.last().unwrap();
            assert_eq!(
                restored.event,
                if promoted {
                    "resume_review_restored"
                } else {
                    "resume_readmitted"
                },
            );
            assert_eq!(restored.from_status, Some(TaskStatus::Blocked));
            assert_eq!(restored.to_status, Some(expected));
            assert!(restored.note.as_ref().unwrap().contains(&resumed.run_id));
            assert_eq!(
                restored.decision,
                Some(TaskDecision::ResumeCoupling {
                    owner_run_id: source.clone(),
                    resumed_run_id: resumed.run_id.clone(),
                }),
                "{event}/{promoted}: both resume events persist ResumeCoupling"
            );
            assert_eq!(
                resumed_task_run_id(&after_history, &source),
                Some(resumed.run_id.as_str()),
                "{event}/{promoted}: typed lookup resolves the resumed run"
            );
            assert_eq!(
                after_history.len(),
                history.len() + 1,
                "one admission transition"
            );
        }
    }
}

fn resume_handoff_note(event: &str, run: &str) -> String {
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
        _ => unreachable!("the four production failure-handoff events"),
    }
}

#[test]
fn a_run_that_does_not_own_the_task_cannot_attach_validation_evidence() {
    if run_isolated_test(
        "resume_ownership::a_run_that_does_not_own_the_task_cannot_attach_validation_evidence",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task = fx.task();
    let owner = fx.failed_run(&fx.located(fx.local.clone()), &task, "owner", None);
    fx.bind(&task, &owner);
    let path = "validation-log.json";
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .attach_task_validation_log(&task, &owner, path, br#"{"ok":true}"#.to_vec())
        .expect("the owning run still attaches validation evidence");
    assert_eq!(
        task::get_task_artifacts(fx.runtime.stored(), &task)
            .unwrap()
            .len(),
        1
    );

    let other = "jrun-foreign-owner";
    let error = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .attach_task_validation_log(&task, other, path, br#"{"ok":false}"#.to_vec())
        .expect_err("a non-owning run cannot attach validation evidence");
    let OrbitError::PolicyDenied(message) = error else {
        panic!("the attach guard must stay a policy denial: {error}");
    };
    assert_eq!(
        message,
        format!("run '{other}' does not own task '{task}'; it cannot attach validation evidence")
    );
    let artifacts = task::get_task_artifacts(fx.runtime.stored(), &task).unwrap();
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].path, path);
    assert_eq!(artifacts[0].content, br#"{"ok":true}"#);
}

fn find_task_events_log(root: &std::path::Path, task_id: &str) -> std::path::PathBuf {
    fn walk(dir: &std::path::Path, task_id: &str) -> Option<std::path::PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().and_then(|name| name.to_str()) == Some(task_id) {
                    let candidate = path.join("events.jsonl");
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
                if let Some(found) = walk(&path, task_id) {
                    return Some(found);
                }
            }
        }
        None
    }
    walk(root, task_id).unwrap_or_else(|| panic!("events.jsonl for {task_id} under {root:?}"))
}

fn append_raw_event_row(root: &std::path::Path, task_id: &str, row: &Value) {
    use std::io::Write;

    let path = find_task_events_log(root, task_id);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(file, "{}", serde_json::to_string(row).unwrap()).unwrap();
}

#[test]
fn resume_coupling_decodes_typed_and_legacy_history_and_governs_cleanup_ownership() {
    if run_isolated_test(
        "resume_ownership::resume_coupling_decodes_typed_and_legacy_history_and_governs_cleanup_ownership",
    ) {
        return;
    }
    let fx = Fixture::new();
    let local_jobs = fx.located(fx.local.clone());

    // 1. Load actual decisionless old history fixtures from disk (events.jsonl)
    // for both event names with and without the exact auto-fix suffix.
    for (event, stage, reused_promotion) in [
        ("resume_readmitted", "in-progress", false),
        ("resume_review_restored", "review", true),
    ] {
        for suffix in ["", "; out_of_run_auto_fix=true"] {
            let task = fx.task();
            let note = format!(
                "resume lineage reconciliation: run 'retry' resumes 'batch'; stage={stage}; \
                 blocking_run=batch; reused_promotion={reused_promotion}; owner_run_id=batch{suffix}"
            );
            append_raw_event_row(
                fx._root.path(),
                &task,
                &json!({
                    "schema_version": TASK_ARTIFACT_SCHEMA_VERSION,
                    "event_id": "E-9001",
                    "at": "2026-12-17T00:00:00Z",
                    "by": "system",
                    "type": event,
                    "note": note,
                }),
            );
            let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
            assert_eq!(history.last().unwrap().decision, None, "{event}{suffix}");
            assert_eq!(
                resumed_task_run_id(&history, "batch"),
                Some("retry"),
                "{event}{suffix}: old decisionless fixture returns retry for batch"
            );
            assert_eq!(
                resumed_task_run_id(&history, "other-batch"),
                None,
                "{event}{suffix}: different owner cannot match"
            );
        }
    }

    // 2. Negative cases and typed-over-note precedence.
    let entry_of = |by: &str, event: &str, note: Option<&str>, decision: Option<TaskDecision>| {
        TaskHistoryEntry::new(Utc::now(), by, event)
            .with_note(note.map(str::to_string))
            .with_decision(decision)
    };
    let valid_note = "resume lineage reconciliation: run 'retry' resumes 'batch'; \
                      stage=in-progress; blocking_run=batch; reused_promotion=false; \
                      owner_run_id=batch";
    for (case, history) in [
        (
            "foreign actor legacy",
            vec![entry_of(
                "human:operator",
                "resume_readmitted",
                Some(valid_note),
                None,
            )],
        ),
        (
            "foreign actor typed",
            vec![entry_of(
                "human:operator",
                "resume_readmitted",
                Some(valid_note),
                Some(TaskDecision::ResumeCoupling {
                    owner_run_id: "batch".into(),
                    resumed_run_id: "retry".into(),
                }),
            )],
        ),
        (
            "unknown suffix",
            vec![entry_of(
                "system",
                "resume_readmitted",
                Some(&format!("{valid_note}; extra=true")),
                None,
            )],
        ),
        (
            "auto_fix=false suffix",
            vec![entry_of(
                "system",
                "resume_readmitted",
                Some(&format!("{valid_note}; out_of_run_auto_fix=false")),
                None,
            )],
        ),
        (
            "trailing data after exact auto-fix suffix",
            vec![entry_of(
                "system",
                "resume_review_restored",
                Some(&format!("{valid_note}; out_of_run_auto_fix=true; extra=1")),
                None,
            )],
        ),
        (
            "duplicated auto-fix suffix",
            vec![entry_of(
                "system",
                "resume_review_restored",
                Some(&format!(
                    "{valid_note}; out_of_run_auto_fix=true; out_of_run_auto_fix=true"
                )),
                None,
            )],
        ),
        (
            "trailing whitespace after exact auto-fix suffix",
            vec![entry_of(
                "system",
                "resume_review_restored",
                Some(&format!("{valid_note}; out_of_run_auto_fix=true ")),
                None,
            )],
        ),
        (
            "mismatched decision variant does not fall back to note",
            vec![entry_of(
                "system",
                "resume_readmitted",
                Some(valid_note),
                Some(TaskDecision::RunTransition {
                    run_id: "retry".into(),
                    failure: None,
                }),
            )],
        ),
        (
            "newer mismatched binding invalidates older coupling",
            vec![
                entry_of(
                    "system",
                    "resume_readmitted",
                    Some(valid_note),
                    Some(TaskDecision::ResumeCoupling {
                        owner_run_id: "batch".into(),
                        resumed_run_id: "retry".into(),
                    }),
                ),
                entry_of(
                    "system",
                    "resume_readmitted",
                    Some(
                        "resume lineage reconciliation: run 'later' resumes 'other'; \
                         stage=in-progress; blocking_run=other; reused_promotion=false; \
                         owner_run_id=other",
                    ),
                    Some(TaskDecision::ResumeCoupling {
                        owner_run_id: "other".into(),
                        resumed_run_id: "later".into(),
                    }),
                ),
            ],
        ),
        (
            "typed owner mismatch wins over matching legacy note",
            vec![entry_of(
                "system",
                "resume_readmitted",
                Some(valid_note),
                Some(TaskDecision::ResumeCoupling {
                    owner_run_id: "other".into(),
                    resumed_run_id: "typed-retry".into(),
                }),
            )],
        ),
    ] {
        assert_eq!(
            resumed_task_run_id(&history, "batch"),
            None,
            "{case}: must not authorize cleanup"
        );
    }

    // Typed ownership wins over a conflicting note (and works without a note).
    let conflicting_note = "resume lineage reconciliation: run 'note-retry' resumes 'other'; \
                            stage=in-progress; blocking_run=other; reused_promotion=false; \
                            owner_run_id=other";
    let typed_override = vec![entry_of(
        "system",
        "resume_readmitted",
        Some(conflicting_note),
        Some(TaskDecision::ResumeCoupling {
            owner_run_id: "batch".into(),
            resumed_run_id: "typed-retry".into(),
        }),
    )];
    assert_eq!(
        resumed_task_run_id(&typed_override, "batch"),
        Some("typed-retry")
    );
    assert_eq!(resumed_task_run_id(&typed_override, "other"), None);
    let typed_noteless = vec![entry_of(
        "system",
        "resume_review_restored",
        None,
        Some(TaskDecision::ResumeCoupling {
            owner_run_id: "batch".into(),
            resumed_run_id: "typed-retry".into(),
        }),
    )];
    assert_eq!(
        resumed_task_run_id(&typed_noteless, "batch"),
        Some("typed-retry")
    );

    // 3. Recoupling and failure cleanup ownership for eligible tasks vs Review.
    let start_running_run = |task: &str, parent: Option<&str>| -> String {
        let run = local_jobs
            .insert_job_run(
                JOB,
                1,
                Utc::now(),
                Some(json!({"task_ids": [task]})),
                parent.map(str::to_string),
            )
            .unwrap();
        local_jobs
            .mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
            .unwrap();
        run.run_id
    };
    let finalize_failed = |run_id: &str| {
        orbit_core::app::run::finalize_job_run_with_reservation_cleanup(
            &fx.runtime,
            run_id,
            JobRunState::Failed,
            Utc::now(),
            Some(1),
            TaskReservationReleaseReason::RunTerminal,
        )
        .unwrap();
    };

    // 3a. Legacy decisionless auto-fix coupling on disk: retry owns failure
    // cleanup while batch does not.
    let legacy_task = fx.task();
    let legacy_batch = start_running_run(&legacy_task, None);
    let legacy_retry = start_running_run(&legacy_task, Some(&legacy_batch));
    fx.bind(&legacy_task, &legacy_batch);
    append_raw_event_row(
        fx._root.path(),
        &legacy_task,
        &json!({
            "schema_version": TASK_ARTIFACT_SCHEMA_VERSION,
            "event_id": "E-9002",
            "at": "2026-12-17T00:00:00Z",
            "by": "system",
            "type": "resume_readmitted",
            "note": format!(
                "resume lineage reconciliation: run '{legacy_retry}' resumes '{legacy_batch}'; \
                 stage=in-progress; blocking_run={legacy_batch}; reused_promotion=false; \
                 owner_run_id={legacy_batch}; out_of_run_auto_fix=true"
            ),
        }),
    );
    finalize_failed(&legacy_batch);
    assert_eq!(
        task::get_task(fx.runtime.stored(), &legacy_task)
            .unwrap()
            .status,
        TaskStatus::InProgress,
        "failing the batch run cannot block a task coupled to the resumed run"
    );
    finalize_failed(&legacy_retry);
    assert_eq!(
        task::get_task(fx.runtime.stored(), &legacy_task)
            .unwrap()
            .status,
        TaskStatus::Blocked,
        "failing the resumed run blocks the eligible in-progress task"
    );

    // 3b. Real recoupling chain: resuming source binds retry_1 via typed
    // ResumeCoupling; failing retry_1 blocks the task; resuming retry_1
    // recouples to retry_2 and old retry_1 no longer owns cleanup.
    let recouple_task = fx.task();
    let source = fx.failed_run(&fx.jobs, &recouple_task, "placeholder", None);
    let source_input = json!({
        "task_ids": [recouple_task],
        "job_run_id": source,
        "completion": "done",
    });
    fx.stamp_input(&source, &source_input);
    let mut source_state = PipelineState::new(source.clone(), JOB.into(), source_input);
    let worktree = json!({
        "job_run_id": source,
        "batch_id": source,
        "task_ids": [recouple_task],
    });
    source_state.record_step(0, JobRunState::Success, Some(worktree.clone()), None);
    source_state.record_pipeline_output("worktree", worktree);
    fx.jobs.write_run_state(&source, &source_state).unwrap();
    fx.bind(&recouple_task, &source);
    let retry_1 =
        orbit_core::app::run::submit_resume_run(&fx.runtime, &source, Some("operator"), None)
            .unwrap();
    let history_after_1 = task::get_task_history(fx.runtime.stored(), &recouple_task).unwrap();
    assert_eq!(
        history_after_1.last().unwrap().decision,
        Some(TaskDecision::ResumeCoupling {
            owner_run_id: source.clone(),
            resumed_run_id: retry_1.run_id.clone(),
        })
    );
    fx.jobs
        .mark_job_run_running(&retry_1.run_id, Utc::now(), std::process::id())
        .unwrap();
    finalize_failed(&retry_1.run_id);
    assert_eq!(
        task::get_task(fx.runtime.stored(), &recouple_task)
            .unwrap()
            .status,
        TaskStatus::Blocked
    );
    let retry_2 = orbit_core::app::run::submit_resume_run(
        &fx.runtime,
        &retry_1.run_id,
        Some("operator"),
        None,
    )
    .unwrap();
    assert_eq!(
        task::get_task(fx.runtime.stored(), &recouple_task)
            .unwrap()
            .status,
        TaskStatus::InProgress
    );
    let history_after_2 = task::get_task_history(fx.runtime.stored(), &recouple_task).unwrap();
    assert_eq!(
        history_after_2.last().unwrap().decision,
        Some(TaskDecision::ResumeCoupling {
            owner_run_id: source.clone(),
            resumed_run_id: retry_2.run_id.clone(),
        })
    );
    assert_eq!(
        resumed_task_run_id(&history_after_2, &source),
        Some(retry_2.run_id.as_str())
    );
    // Keep batch binding intact and verify failing retry_2 blocks the task.
    assert_eq!(
        task::get_task(fx.runtime.stored(), &recouple_task)
            .unwrap()
            .job_run_id
            .as_deref(),
        Some(source.as_str())
    );
    fx.jobs
        .mark_job_run_running(&retry_2.run_id, Utc::now(), std::process::id())
        .unwrap();
    finalize_failed(&retry_2.run_id);
    assert_eq!(
        task::get_task(fx.runtime.stored(), &recouple_task)
            .unwrap()
            .status,
        TaskStatus::Blocked
    );

    // 3c. Negative authorization on failure cleanup: unknown suffix / foreign
    // actor cannot authorize cleanup for retry.
    let denied_task = fx.task();
    let denied_batch = start_running_run(&denied_task, None);
    let denied_retry = start_running_run(&denied_task, Some(&denied_batch));
    fx.bind(&denied_task, &denied_batch);
    append_raw_event_row(
        fx._root.path(),
        &denied_task,
        &json!({
            "schema_version": TASK_ARTIFACT_SCHEMA_VERSION,
            "event_id": "E-9003",
            "at": "2026-12-17T00:00:00Z",
            "by": "system",
            "type": "resume_readmitted",
            "note": format!(
                "resume lineage reconciliation: run '{denied_retry}' resumes '{denied_batch}'; \
                 stage=in-progress; blocking_run={denied_batch}; reused_promotion=false; \
                 owner_run_id={denied_batch}; unknown_suffix=true"
            ),
        }),
    );
    finalize_failed(&denied_retry);
    assert_eq!(
        task::get_task(fx.runtime.stored(), &denied_task)
            .unwrap()
            .status,
        TaskStatus::InProgress,
        "unknown suffix cannot authorize cleanup for retry"
    );

    // 3d. Review exemption stays intact even with typed ResumeCoupling.
    let review_task = fx.task();
    let review_batch = start_running_run(&review_task, None);
    let review_retry = start_running_run(&review_task, Some(&review_batch));
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &review_task,
            orbit_engine::TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                job_run_id: Some(review_batch.clone()),
                status_event: Some("resume_review_restored".into()),
                status_note: Some(format!(
                    "resume lineage reconciliation: run '{review_retry}' resumes '{review_batch}'; \
                     stage=review; blocking_run={review_batch}; reused_promotion=true; \
                     owner_run_id={review_batch}; out_of_run_auto_fix=true"
                )),
                status_decision: Some(TaskDecision::ResumeCoupling {
                    owner_run_id: review_batch.clone(),
                    resumed_run_id: review_retry.clone(),
                }),
                ..Default::default()
            },
        )
        .unwrap();
    let review_history = task::get_task_history(fx.runtime.stored(), &review_task).unwrap();
    assert_eq!(
        resumed_task_run_id(&review_history, &review_batch),
        Some(review_retry.as_str())
    );
    finalize_failed(&review_retry);
    assert_eq!(
        task::get_task(fx.runtime.stored(), &review_task)
            .unwrap()
            .status,
        TaskStatus::Review,
        "review tasks remain untouched on resumed run failure"
    );
}

#[test]
fn resume_refuses_blocked_task_overlapping_execution_claim_until_holder_finishes() {
    if run_isolated_test(
        "resume_ownership::resume_refuses_blocked_task_overlapping_execution_claim_until_holder_finishes",
    ) {
        return;
    }
    use orbit_store::contract::{
        AdmissionRunContext, ExecutionClaim, ExecutionClaimPhase,
        ExecutionLocation as ClaimLocation,
    };

    let fx = Fixture::new();
    let repo = fx._root.path().join("repo");
    std::fs::write(repo.join("shared.rs"), "fn shared() {}\n").unwrap();
    let holder = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "Claim holder".into(),
            description: "Holds a live execution claim on shared.rs.".into(),
            acceptance_criteria: vec!["Holder completes.".into()],
            plan: "1. Hold shared.rs.".into(),
            complexity: TaskComplexity::Low,
            task_type: Some(TaskType::Bug),
            status: Some(TaskStatus::InProgress),
            context_files: vec!["file:shared.rs".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let blocked_task = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "Blocked resume candidate".into(),
            description: "Blocked by its own failed lineage run.".into(),
            acceptance_criteria: vec!["Resumes after overlap clears.".into()],
            plan: "1. Resume once holder finishes.".into(),
            complexity: TaskComplexity::Low,
            task_type: Some(TaskType::Bug),
            status: Some(TaskStatus::Backlog),
            context_files: vec!["file:shared.rs".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;

    let local_jobs = fx.located(fx.local.clone());
    let source = fx.failed_run(&local_jobs, &blocked_task, "placeholder", None);
    let source_input = json!({
        "task_ids": [blocked_task],
        "job_run_id": source,
        "completion": "done",
    });
    fx.stamp_input(&source, &source_input);
    let mut source_state = PipelineState::new(source.clone(), JOB.into(), source_input);
    let worktree = fx._root.path().join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let worktree_output = json!({
        "job_run_id": source,
        "batch_id": source,
        "workspace_path": worktree,
        "task_ids": [blocked_task],
    });
    source_state.record_step(0, JobRunState::Success, Some(worktree_output.clone()), None);
    source_state.record_pipeline_output("worktree", worktree_output);
    fx.jobs.write_run_state(&source, &source_state).unwrap();
    fx.bind(&blocked_task, &source);
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &blocked_task,
            orbit_engine::TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                status_event: Some("pr_failure_handoff".into()),
                status_note: Some(resume_handoff_note("pr_failure_handoff", &source)),
                ..Default::default()
            },
        )
        .unwrap();

    // Insert a live execution claim owned by another task on the same file.
    let holder_run_id = "jrun-holder-overlap";
    let claim = ExecutionClaim {
        claim_id: "claim-resume-overlap".into(),
        task_id: holder.id.clone(),
        request_id: "req-resume-overlap".into(),
        executed_on: ClaimLocation {
            machine_id: LOCAL_MACHINE.into(),
            machine_name: None,
        },
        run_context: AdmissionRunContext {
            run_id: holder_run_id.into(),
            job_name: JOB.into(),
            machine_name: None,
        },
        footprint: vec!["file:shared.rs".into()],
        reservation_id: "res-resume-overlap".into(),
        reservation_expires_at: (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        phase: ExecutionClaimPhase::Running,
        repair: None,
    };
    let workspace_id = fx.runtime.base().workspace_id().unwrap();
    let db_path = fx.runtime.base().global_root().join("orbit.db");
    let connection = rusqlite::Connection::open(&db_path).unwrap();
    connection
        .execute(
            "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at)
             VALUES (?1, 'distributed-execution-claim-v1', ?2, ?3, 'fixture', ?4)",
            rusqlite::params![
                workspace_id,
                claim.claim_id,
                serde_json::to_string(&claim).unwrap(),
                Utc::now().to_rfc3339()
            ],
        )
        .unwrap();
    drop(connection);

    let runs_before = fx.jobs.list_job_runs(JOB).unwrap();
    let source_state_before = fx.jobs.read_run_state(&source).unwrap().unwrap();
    let task_before = task::get_task(fx.runtime.stored(), &blocked_task).unwrap();
    let history_before = task::get_task_history(fx.runtime.stored(), &blocked_task).unwrap();
    let artifacts_before = task::get_task_artifacts(fx.runtime.stored(), &blocked_task).unwrap();

    // 1. Blocked task overlapping the live claim is refused before any run starts.
    let error =
        orbit_core::app::run::submit_resume_run(&fx.runtime, &source, Some("operator"), None)
            .expect_err("resume must refuse when a blocked task cannot be readmitted");
    let OrbitError::JobValidation(message) = error else {
        panic!("expected JobValidation refusal before run insert: {error}");
    };
    assert!(message.contains(&blocked_task), "{message}");
    assert!(message.contains(&holder.id), "{message}");
    assert!(message.contains(holder_run_id), "{message}");
    assert!(
        message.contains("Wait for the holding run to finish"),
        "refusal must say what clears the overlap: {message}"
    );
    assert_eq!(
        fx.jobs.list_job_runs(JOB).unwrap().len(),
        runs_before.len(),
        "no resumed or recovery run is inserted"
    );
    assert_eq!(
        fx.jobs.read_run_state(&source).unwrap().unwrap(),
        source_state_before,
        "source run state is unchanged"
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &blocked_task).unwrap(),
        task_before,
        "task status and binding are unchanged"
    );
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &blocked_task).unwrap(),
        history_before,
        "task history is unchanged"
    );
    assert_eq!(
        task::get_task_artifacts(fx.runtime.stored(), &blocked_task).unwrap(),
        artifacts_before,
        "task artifacts are unchanged"
    );

    // 2. A task already in `in_progress` (accepted by delivery steps) still
    //    resumes even when the overlapping claim blocks recoupling/restamp.
    let in_progress_task = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "Already in-progress resume candidate".into(),
            description: "Already in a delivery-accepted status.".into(),
            acceptance_criteria: vec!["Still resumes with overlap warning.".into()],
            plan: "1. Resume while overlap exists.".into(),
            complexity: TaskComplexity::Low,
            task_type: Some(TaskType::Bug),
            status: Some(TaskStatus::Backlog),
            context_files: vec!["file:shared.rs".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let ip_source = fx.failed_run(&local_jobs, &in_progress_task, "placeholder", None);
    let ip_input = json!({
        "task_ids": [in_progress_task],
        "job_run_id": ip_source,
        "completion": "done",
    });
    fx.stamp_input(&ip_source, &ip_input);
    let mut ip_state = PipelineState::new(ip_source.clone(), JOB.into(), ip_input);
    let ip_worktree = json!({
        "job_run_id": ip_source,
        "batch_id": ip_source,
        "workspace_path": worktree,
        "task_ids": [in_progress_task],
    });
    ip_state.record_step(0, JobRunState::Success, Some(ip_worktree.clone()), None);
    ip_state.record_pipeline_output("worktree", ip_worktree);
    fx.jobs.write_run_state(&ip_source, &ip_state).unwrap();
    fx.bind(&in_progress_task, &ip_source);
    let ip_resumed =
        orbit_core::app::run::submit_resume_run(&fx.runtime, &ip_source, Some("operator"), None)
            .expect("an already in-progress task still resumes when overlap blocks reconciliation");
    assert_eq!(
        fx.jobs
            .get_job_run(&ip_resumed.run_id)
            .unwrap()
            .unwrap()
            .retry_source_run_id,
        Some(ip_source),
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &in_progress_task)
            .unwrap()
            .status,
        TaskStatus::InProgress
    );

    // 3. Once the holder claim clears, the exact same resume succeeds and
    //    readmits the blocked task.
    let connection = rusqlite::Connection::open(&db_path).unwrap();
    connection
        .execute(
            "DELETE FROM task_coordination_rows WHERE workspace_id = ?1 AND row_id = ?2",
            rusqlite::params![workspace_id, claim.claim_id],
        )
        .unwrap();
    drop(connection);
    let resumed =
        orbit_core::app::run::submit_resume_run(&fx.runtime, &source, Some("operator"), None)
            .expect("resume succeeds once the holding execution claim finishes");
    assert_eq!(
        fx.jobs
            .get_job_run(&resumed.run_id)
            .unwrap()
            .unwrap()
            .retry_source_run_id,
        Some(source.clone()),
    );
    let readmitted = task::get_task(fx.runtime.stored(), &blocked_task).unwrap();
    assert_eq!(readmitted.status, TaskStatus::InProgress);
    assert_eq!(readmitted.job_run_id.as_deref(), Some(source.as_str()));
}

#[test]
fn resume_refuses_blocked_split_set_quota_hold_delivery_task_overlapping_execution_claim() {
    if run_isolated_test(
        "resume_ownership::resume_refuses_blocked_split_set_quota_hold_delivery_task_overlapping_execution_claim",
    ) {
        return;
    }
    split_set_quota_hold_resume(SplitSetResume::HeldSource);
}

#[test]
fn resume_failed_descendant_readmits_split_set_quota_delivery_task() {
    if run_isolated_test(
        "resume_ownership::resume_failed_descendant_readmits_split_set_quota_delivery_task",
    ) {
        return;
    }
    split_set_quota_hold_resume(SplitSetResume::DescendantHeldStepPending);
}

#[test]
fn resume_failed_descendant_keeps_the_quota_delivery_task_while_promotion_is_pending() {
    if run_isolated_test(
        "resume_ownership::resume_failed_descendant_keeps_the_quota_delivery_task_while_promotion_is_pending",
    ) {
        return;
    }
    split_set_quota_hold_resume(SplitSetResume::DescendantPromotionPending);
}

#[test]
fn resume_failed_descendant_keeps_the_quota_delivery_task_while_git_merge_is_pending() {
    if run_isolated_test(
        "resume_ownership::resume_failed_descendant_keeps_the_quota_delivery_task_while_git_merge_is_pending",
    ) {
        return;
    }
    split_set_quota_hold_resume(SplitSetResume::DescendantDownstreamPending);
}

#[test]
fn resume_after_checkpointed_pr_open_ignores_the_resolved_quota_hold() {
    if run_isolated_test(
        "resume_ownership::resume_after_checkpointed_pr_open_ignores_the_resolved_quota_hold",
    ) {
        return;
    }
    split_set_quota_hold_resume(SplitSetResume::DescendantHoldResolved);
}

#[test]
fn resume_after_checkpointed_pr_open_ignores_an_always_skipped_push() {
    if run_isolated_test(
        "resume_ownership::resume_after_checkpointed_pr_open_ignores_an_always_skipped_push",
    ) {
        return;
    }
    split_set_quota_hold_resume(SplitSetResume::DescendantPushSkipped);
}

/// Every run of a lineage goes back to the same delivery. So once one of them
/// stopped at a task's hold, no other is resumed: not an earlier one, not a
/// later one, not one beside it. A replay of the held run is a retry child
/// too: it may run from the start, but it is not resumed either. A lineage
/// that stopped for another reason is resumed as before.
#[test]
fn a_stop_at_a_task_hold_ends_the_resume_of_its_whole_lineage() {
    if run_isolated_test(
        "resume_ownership::a_stop_at_a_task_hold_ends_the_resume_of_its_whole_lineage",
    ) {
        return;
    }
    let fx = Fixture::new();
    for refusal in [
        DeliveryRefusal::TaskHeld,
        DeliveryRefusal::ForgeObservationUnavailable,
    ] {
        let task = fx.task();
        let first = fx.failed_run(&fx.jobs, &task, "batch", None);
        let second = fx.failed_run(&fx.jobs, &task, "batch", Some(&first));
        let held = fx.running_run(&fx.jobs, &task, "batch", Some(&second));
        fx.hold_run_for(&held, refusal);
        let after = fx.failed_run(&fx.jobs, &task, "batch", Some(&held));
        let beside = fx.failed_run(&fx.jobs, &task, "batch", Some(&first));
        fx.bind(&task, &after);
        for source in [&first, &second, &held, &after, &beside] {
            let observed =
                orbit_core::app::run::observe_job_run_resumable_for_test(&fx.runtime, source);
            if refusal == DeliveryRefusal::TaskHeld {
                let before = fx.runs_and_task(&task);
                let submitted = orbit_core::app::run::submit_resume_run(
                    &fx.runtime,
                    source,
                    Some("operator"),
                    None,
                )
                .expect_err("a run of a lineage that met a hold is not resumed")
                .to_string();
                assert_eq!(fx.runs_and_task(&task), before, "a refusal writes nothing");
                for message in [observed.expect_err("the check says so too"), submitted] {
                    assert!(
                        message.contains(&held)
                            && message.contains("cannot be resumed")
                            && message.contains("--approve"),
                        "{source}: {message}"
                    );
                }
            } else {
                observed.unwrap_or_else(|error| panic!("{source} stays resumable: {error}"));
            }
        }
        if refusal != DeliveryRefusal::TaskHeld {
            orbit_core::app::run::submit_resume_run(&fx.runtime, &first, Some("operator"), None)
                .expect("a lineage that never met a hold is resumed");
        }
    }

    // The later run stops after the resume of the first one was planned: the
    // insert reads the lineage again and writes nothing.
    for refusal in [
        DeliveryRefusal::TaskHeld,
        DeliveryRefusal::ForgeObservationUnavailable,
    ] {
        let task = fx.task();
        let first = fx.failed_run(&fx.jobs, &task, "batch", None);
        let later = fx.running_run(&fx.jobs, &task, "batch", Some(&first));
        fx.bind(&task, &later);
        use orbit_core::runtime::ResumeAdmission;

        let insert = |admission| {
            fx.jobs.insert_resume_job_run(
                JOB,
                2,
                Utc::now(),
                Some(json!({"task_ids": [task]})),
                &first,
                admission,
            )
        };
        assert!(matches!(
            insert(ResumeAdmission::ReuseDelivery),
            Err(OrbitError::ResumeRunInFlight { .. })
        ));
        fx.hold_run_for(&later, refusal);
        let before = fx.runs_and_task(&task);
        let planned = insert(ResumeAdmission::ReuseDelivery);
        if refusal == DeliveryRefusal::TaskHeld {
            let message = planned.expect_err("a stale plan is refused").to_string();
            assert!(message.contains(&later), "{message}");
            assert_eq!(fx.runs_and_task(&task), before, "a refusal writes nothing");
            insert(ResumeAdmission::NewDelivery).expect("a source repair is a new delivery");
        } else {
            planned.expect("a stop for another reason stays resumable");
        }
    }

    // A run that is gone may have been the one that stopped at the hold.
    let task = fx.task();
    let gone = fx.failed_run(&fx.jobs, &task, "batch", None);
    let left = fx.failed_run(&fx.jobs, &task, "batch", Some(&gone));
    fx.bind(&task, &left);
    fx.jobs.delete_job_run(&gone).unwrap();
    let refused =
        orbit_core::app::run::submit_resume_run(&fx.runtime, &left, Some("operator"), None)
            .expect_err("an incomplete lineage cannot rule out a hold")
            .to_string();
    assert!(
        refused.contains(&gone) && refused.contains("has no record"),
        "{refused}"
    );
}

/// A global activity file that does not load says nothing about the run, so
/// callers must not be told to discard a candidate that can still be resumed.
#[test]
fn an_unreadable_global_activity_file_leaves_resumability_unchecked() {
    if run_isolated_test(
        "resume_ownership::an_unreadable_global_activity_file_leaves_resumability_unchecked",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task = fx.task();
    let source = fx.failed_run(&fx.jobs, &task, "batch", None);
    fx.bind(&task, &source);
    orbit_core::app::run::observe_job_run_resumable_for_test(&fx.runtime, &source)
        .expect("the run is resumable while the catalog loads");

    let activities = fx._root.path().join("home/.orbit/resources/activities");
    std::fs::create_dir_all(&activities).unwrap();
    std::fs::write(
        activities.join("mid_edit.yaml"),
        "schemaVersion: 2\nkind: Activity\nmetadata: [",
    )
    .unwrap();

    assert!(
        orbit_core::app::run::job_run_resumability_unavailable_for_test(&fx.runtime, &source),
        "an unloadable catalog is not a refusal of the run"
    );
    let error =
        orbit_core::app::run::submit_resume_run(&fx.runtime, &source, Some("operator"), None)
            .expect_err("a resume cannot be planned without the catalog");
    assert!(
        matches!(&error, OrbitError::Execution(message) if message.contains("activity catalog")),
        "{error}"
    );
}

#[test]
fn resume_reads_an_unreadable_ancestor_only_when_it_may_hold_the_delivery() {
    if run_isolated_test(
        "resume_ownership::resume_reads_an_unreadable_ancestor_only_when_it_may_hold_the_delivery",
    ) {
        return;
    }
    let fx = Fixture::new();
    fx.set_job_steps(&[
        ("worktree", "worktree_setup", None),
        ("pr_open", "pr_open", None),
    ]);

    // A failed ancestor's row rules out a hold, so its checkpoint is not needed.
    let task = fx.task();
    let ancestor = fx.failed_run(&fx.jobs, &task, "batch-failed", None);
    let descendant = fx.failed_run(&fx.jobs, &task, "batch-failed", Some(&ancestor));
    fx.bind(&task, &descendant);
    fx.corrupt_run_state(&ancestor);
    orbit_core::app::run::observe_job_run_resumable_for_test(&fx.runtime, &descendant)
        .expect("an unneeded unreadable ancestor keeps the check available");
    orbit_core::app::run::submit_resume_run(&fx.runtime, &descendant, Some("operator"), None)
        .expect("an unneeded unreadable ancestor does not block the resume");

    // A held ancestor may record the delivery this resume still has to make.
    let held_task = fx.task();
    let held = fx
        .jobs
        .insert_job_run(
            JOB,
            1,
            Utc::now(),
            Some(json!({"task_ids": [held_task]})),
            None,
        )
        .unwrap()
        .run_id;
    fx.jobs
        .write_run_state(
            &held,
            &PipelineState::new(held.clone(), JOB.into(), json!({})),
        )
        .unwrap();
    fx.jobs
        .mark_job_run_running(&held, Utc::now(), std::process::id())
        .unwrap();
    fx.hold_run(&held);
    let retry = fx.failed_run(&fx.jobs, &held_task, "batch-held", Some(&held));
    fx.bind(&held_task, &retry);
    fx.corrupt_run_state(&held);
    let reason = orbit_core::app::run::observe_job_run_resumable_for_test(&fx.runtime, &retry)
        .expect_err("a needed unreadable hold makes the check fail");
    let error =
        orbit_core::app::run::submit_resume_run(&fx.runtime, &retry, Some("operator"), None)
            .expect_err("a needed unreadable hold refuses the resume");
    for message in [reason, error.to_string()] {
        assert!(message.contains(&held), "{message}");
        assert!(message.contains("invalid pipeline_state_json"), "{message}");
    }
}

fn split_set_quota_hold_resume(case: SplitSetResume) {
    use orbit_store::contract::{
        AdmissionRunContext, ExecutionClaim, ExecutionClaimPhase,
        ExecutionLocation as ClaimLocation,
    };
    use orbit_types::workflow::PrOpenGraphqlQuotaHold;

    let fx = Fixture::new();
    let steps: &[(&str, &str, Option<&str>)] = match case {
        SplitSetResume::DescendantPromotionPending => &[
            ("worktree", "worktree_setup", None),
            ("pr_open", "pr_open", None),
            ("promote_tasks", "pr_promote", None),
        ],
        SplitSetResume::DescendantDownstreamPending => &[
            ("worktree", "worktree_setup", None),
            ("pr_open", "pr_open", None),
            ("promote_tasks", "pr_promote", None),
            ("merge_pr", "git_merge", None),
        ],
        SplitSetResume::DescendantPushSkipped => &[
            ("worktree", "worktree_setup", None),
            ("pr_open", "pr_open", None),
            ("notify", "sleep", None),
            ("push", "git_push", Some("false")),
        ],
        _ => &[
            ("worktree", "worktree_setup", None),
            ("pr_open", "pr_open", None),
            ("notify", "sleep", None),
        ],
    };
    fx.set_job_steps(steps);
    let repo = fx._root.path().join("repo");
    std::fs::write(repo.join("shared.rs"), "fn shared() {}\n").unwrap();
    std::fs::write(repo.join("sibling.rs"), "fn sibling() {}\n").unwrap();
    let holder = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "Claim holder".into(),
            description: "Holds a live execution claim on shared.rs.".into(),
            acceptance_criteria: vec!["Holder completes.".into()],
            plan: "1. Hold shared.rs.".into(),
            complexity: TaskComplexity::Low,
            task_type: Some(TaskType::Bug),
            status: Some(TaskStatus::InProgress),
            context_files: vec!["file:shared.rs".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let input_task = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "Split-set input task".into(),
            description: "Task named in input.task_ids on a split-set run.".into(),
            acceptance_criteria: vec!["Untouched on pre-insert refusal.".into()],
            plan: "1. Stay blocked until delivery overlap clears.".into(),
            complexity: TaskComplexity::Low,
            task_type: Some(TaskType::Bug),
            status: Some(TaskStatus::Backlog),
            context_files: vec!["file:sibling.rs".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let delivery_task = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "Split-set delivery task".into(),
            description: "Recorded only in pr_open_graphql_quota_hold.delivery_task_ids.".into(),
            acceptance_criteria: vec!["Refused pre-insert while claim overlaps.".into()],
            plan: "1. Readmit cleanly once claim clears.".into(),
            complexity: TaskComplexity::Low,
            task_type: Some(TaskType::Bug),
            status: Some(TaskStatus::Backlog),
            context_files: vec!["file:shared.rs".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;

    // 1. Create held split-set Run 1 whose input names only `input_task` while
    //    `pr_open_graphql_quota_hold.delivery_task_ids` carries `delivery_task`.
    //    Insert through `fx.jobs` so Run 1 and resumed Run 2 share the runtime's
    //    execution location (`task_coupled_to_run` matches machine IDs).
    let now = Utc::now();
    let reset_at = now + chrono::Duration::hours(1);
    let source = fx
        .jobs
        .insert_job_run(JOB, 1, now, Some(json!({"task_ids": [input_task]})), None)
        .unwrap()
        .run_id;
    let source_input = json!({
        "task_ids": [input_task],
        "job_run_id": source,
        "completion": "done",
    });
    fx.stamp_input(&source, &source_input);
    let worktree = fx._root.path().join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let mut source_state = PipelineState::new(source.clone(), JOB.into(), source_input);
    let worktree_output = json!({
        "job_run_id": source,
        "batch_id": source,
        "workspace_path": worktree,
        "task_ids": [input_task, delivery_task],
    });
    source_state.record_step(0, JobRunState::Success, Some(worktree_output.clone()), None);
    source_state.record_pipeline_output("worktree", worktree_output);
    source_state.pull_drain.pr_open_graphql_quota_hold = Some(PrOpenGraphqlQuotaHold {
        reset_epoch_seconds: u64::try_from(reset_at.timestamp()).unwrap(),
        held_at: now,
        delivery_task_ids: vec![delivery_task.clone()],
    });
    fx.jobs.write_run_state(&source, &source_state).unwrap();
    fx.jobs
        .mark_job_run_running(&source, now, std::process::id())
        .unwrap();
    fx.hold_run(&source);
    fx.bind(&input_task, &source);
    fx.bind(&delivery_task, &source);

    // 2. Resume Run 1 as Run 2 (recoupling both tasks to Run 2), then fail Run 2
    //    so both tasks become `blocked` by Run 2 while `job_run_id` stays Run 1.
    let child =
        orbit_core::app::run::submit_resume_run(&fx.runtime, &source, Some("operator"), None)
            .expect("initial split-set quota-hold resume succeeds");
    let delivery_after_child_resume =
        task::get_task_history(fx.runtime.stored(), &delivery_task).unwrap();
    assert_eq!(
        delivery_after_child_resume.last().unwrap().decision,
        Some(TaskDecision::ResumeCoupling {
            owner_run_id: source.clone(),
            resumed_run_id: child.run_id.clone(),
        }),
        "Run 2 must recouple the split-set delivery task"
    );
    // A worker seeds the reused checkpoints while clearing the old hold.
    let mut child_state = source_state.clone();
    child_state.run_id = child.run_id.clone();
    child_state.pull_drain.pr_open_graphql_quota_hold = None;
    if matches!(
        case,
        SplitSetResume::DescendantPromotionPending
            | SplitSetResume::DescendantHoldResolved
            | SplitSetResume::DescendantDownstreamPending
            | SplitSetResume::DescendantPushSkipped
    ) {
        let pr_open = json!({"pr_number": "41"});
        child_state.record_step(1, JobRunState::Success, Some(pr_open.clone()), None);
        child_state.record_pipeline_output("pr_open", pr_open);
    }
    if case == SplitSetResume::DescendantPushSkipped {
        child_state.record_step(2, JobRunState::Failed, None, None);
    }
    if case == SplitSetResume::DescendantDownstreamPending {
        // `pr_promote` already delivered the split-set task; only the
        // downstream `git_merge` step is unfinished.
        let promote = json!({
            "phase": "promote",
            "decision": "performed",
            "performed_task_ids": [delivery_task],
            "reused_task_ids": [],
            "pr_number": "41",
        });
        child_state.record_step(2, JobRunState::Success, Some(promote.clone()), None);
        child_state.record_pipeline_output("promote_tasks", promote);
    }
    fx.jobs
        .write_run_state(&child.run_id, &child_state)
        .unwrap();
    fx.jobs
        .mark_job_run_running(&child.run_id, Utc::now(), std::process::id())
        .unwrap();
    orbit_core::app::run::finalize_job_run_with_reservation_cleanup(
        &fx.runtime,
        &child.run_id,
        JobRunState::Failed,
        Utc::now(),
        Some(1),
        TaskReservationReleaseReason::RunTerminal,
    )
    .unwrap();
    for tid in [&input_task, &delivery_task] {
        let t = task::get_task(fx.runtime.stored(), tid).unwrap();
        assert_eq!(t.status, TaskStatus::Blocked, "{tid}");
        assert_eq!(t.job_run_id.as_deref(), Some(source.as_str()), "{tid}");
        let hist = task::get_task_history(fx.runtime.stored(), tid).unwrap();
        assert_eq!(
            hist.iter()
                .rev()
                .find(|entry| entry.to_status == Some(TaskStatus::Blocked))
                .and_then(TaskHistoryEntry::transition_run_id),
            Some(child.run_id.as_str()),
            "{tid} must be blocked by descendant Run 2"
        );
    }

    // A lineage-owned task absent from the delivery hold must stay untouched.
    let unrelated = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "Unrelated lineage task".into(),
            description: "Not admitted by this delivery.".into(),
            acceptance_criteria: vec!["Remain unchanged.".into()],
            plan: "1. Remain outside the delivery.".into(),
            complexity: TaskComplexity::Low,
            task_type: Some(TaskType::Bug),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    fx.bind(&unrelated, &source);
    let unrelated_before = task::get_task(fx.runtime.stored(), &unrelated).unwrap();
    let unrelated_history = task::get_task_history(fx.runtime.stored(), &unrelated).unwrap();
    let holder_before = task::get_task(fx.runtime.stored(), &holder.id).unwrap();

    // 3. Insert a live execution claim overlapping only `delivery_task`'s footprint.
    let holder_run_id = "jrun-holder-split-overlap";
    let claim = ExecutionClaim {
        claim_id: "claim-resume-split-overlap".into(),
        task_id: holder.id.clone(),
        request_id: "req-resume-split-overlap".into(),
        executed_on: ClaimLocation {
            machine_id: LOCAL_MACHINE.into(),
            machine_name: None,
        },
        run_context: AdmissionRunContext {
            run_id: holder_run_id.into(),
            job_name: JOB.into(),
            machine_name: None,
        },
        footprint: vec!["file:shared.rs".into()],
        reservation_id: "res-resume-split-overlap".into(),
        reservation_expires_at: (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        phase: ExecutionClaimPhase::Running,
        repair: None,
    };
    let workspace_id = fx.runtime.base().workspace_id().unwrap();
    let db_path = fx.runtime.base().global_root().join("orbit.db");
    let connection = rusqlite::Connection::open(&db_path).unwrap();
    connection
        .execute(
            "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at)
             VALUES (?1, 'distributed-execution-claim-v1', ?2, ?3, 'fixture', ?4)",
            rusqlite::params![
                workspace_id,
                claim.claim_id,
                serde_json::to_string(&claim).unwrap(),
                Utc::now().to_rfc3339()
            ],
        )
        .unwrap();
    drop(connection);

    let runs_before = fx.jobs.list_job_runs(JOB).unwrap();
    let source_state_before = fx.jobs.read_run_state(&source).unwrap().unwrap();
    let delivery_before = task::get_task(fx.runtime.stored(), &delivery_task).unwrap();
    let delivery_history_before =
        task::get_task_history(fx.runtime.stored(), &delivery_task).unwrap();
    let delivery_artifacts_before =
        task::get_task_artifacts(fx.runtime.stored(), &delivery_task).unwrap();
    let input_before = task::get_task(fx.runtime.stored(), &input_task).unwrap();
    let input_history_before = task::get_task_history(fx.runtime.stored(), &input_task).unwrap();
    let input_artifacts_before =
        task::get_task_artifacts(fx.runtime.stored(), &input_task).unwrap();

    let resume_source = if case == SplitSetResume::HeldSource {
        &source
    } else {
        &child.run_id
    };
    if matches!(
        case,
        SplitSetResume::DescendantHoldResolved | SplitSetResume::DescendantPushSkipped
    ) {
        // The claim covers only a task no remaining step delivers.
        orbit_core::app::run::observe_job_run_resumable_for_test(&fx.runtime, resume_source)
            .expect("a resolved hold leaves the run resumable");
        let resumed = orbit_core::app::run::submit_resume_run(
            &fx.runtime,
            resume_source,
            Some("operator"),
            None,
        )
        .expect("a resolved hold's delivery footprint does not block the retry");
        assert_eq!(
            task::get_task(fx.runtime.stored(), &delivery_task).unwrap(),
            delivery_before
        );
        assert_eq!(
            task::get_task_history(fx.runtime.stored(), &delivery_task).unwrap(),
            delivery_history_before
        );
        assert_eq!(
            task::get_task_artifacts(fx.runtime.stored(), &delivery_task).unwrap(),
            delivery_artifacts_before
        );
        let readmitted = task::get_task(fx.runtime.stored(), &input_task).unwrap();
        assert_eq!(readmitted.status, TaskStatus::InProgress);
        assert_eq!(
            task::get_task_history(fx.runtime.stored(), &input_task)
                .unwrap()
                .last()
                .unwrap()
                .decision,
            Some(TaskDecision::ResumeCoupling {
                owner_run_id: source.clone(),
                resumed_run_id: resumed.run_id,
            })
        );
        return;
    }
    // Refuse before insertion while the delivery footprint is claimed.
    let error =
        orbit_core::app::run::submit_resume_run(&fx.runtime, resume_source, Some("operator"), None)
            .expect_err(
                "resume must refuse pre-insert when quota-hold delivery task overlaps claim",
            );
    let OrbitError::JobValidation(message) = error else {
        panic!("expected JobValidation refusal before run insert: {error}");
    };
    assert!(message.contains(&delivery_task), "{message}");
    assert!(message.contains(&holder.id), "{message}");
    assert!(message.contains(holder_run_id), "{message}");
    assert!(
        message.contains("Nothing was changed."),
        "refusal must happen pre-insert: {message}"
    );
    assert!(
        message.contains("Wait for the holding run to finish"),
        "{message}"
    );
    assert_eq!(
        fx.jobs.list_job_runs(JOB).unwrap().len(),
        runs_before.len(),
        "no spurious run is inserted"
    );
    assert_eq!(
        fx.jobs.read_run_state(&source).unwrap().unwrap(),
        source_state_before,
        "source run state is unchanged"
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &delivery_task).unwrap(),
        delivery_before
    );
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &delivery_task).unwrap(),
        delivery_history_before
    );
    assert_eq!(
        task::get_task_artifacts(fx.runtime.stored(), &delivery_task).unwrap(),
        delivery_artifacts_before
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &input_task).unwrap(),
        input_before,
        "sibling task must not be readmitted before the pre-insert guard rejects delivery task"
    );
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &input_task).unwrap(),
        input_history_before
    );
    assert_eq!(
        task::get_task_artifacts(fx.runtime.stored(), &input_task).unwrap(),
        input_artifacts_before
    );

    // 5. Once the overlapping claim clears, resuming Run 1 succeeds and readmits both tasks.
    let connection = rusqlite::Connection::open(&db_path).unwrap();
    connection
        .execute(
            "DELETE FROM task_coordination_rows WHERE workspace_id = ?1 AND row_id = ?2",
            rusqlite::params![workspace_id, claim.claim_id],
        )
        .unwrap();
    drop(connection);
    let resumed =
        orbit_core::app::run::submit_resume_run(&fx.runtime, resume_source, Some("operator"), None)
            .expect("resume succeeds once the holding execution claim clears");
    assert_eq!(
        fx.jobs
            .get_job_run(&resumed.run_id)
            .unwrap()
            .unwrap()
            .retry_source_run_id,
        Some(resume_source.clone()),
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &unrelated).unwrap(),
        unrelated_before
    );
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &unrelated).unwrap(),
        unrelated_history
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &holder.id).unwrap(),
        holder_before
    );
    for tid in [&input_task, &delivery_task] {
        let readmitted = task::get_task(fx.runtime.stored(), tid).unwrap();
        assert_eq!(readmitted.status, TaskStatus::InProgress, "{tid}");
        assert_eq!(
            readmitted.job_run_id.as_deref(),
            Some(source.as_str()),
            "{tid}"
        );
        let hist = task::get_task_history(fx.runtime.stored(), tid).unwrap();
        assert_eq!(
            hist.last().unwrap().decision,
            Some(TaskDecision::ResumeCoupling {
                owner_run_id: source.clone(),
                resumed_run_id: resumed.run_id.clone(),
            }),
            "{tid}"
        );
    }
}

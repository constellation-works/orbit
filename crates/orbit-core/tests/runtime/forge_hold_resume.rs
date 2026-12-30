//! [ORB-14617] The clock retries a run held because the forge refused its
//! push: each tick inside the retry window resumes it once, a run held for
//! another reason is left alone, and past the window the clock stops and
//! blocks the run's in-progress task for a human, whose resume re-admits it.
//! Expiry acts once and leaves tasks admitted under an unrelated run alone.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_core::app::routine::{DiscoveredWorkspaces, RoutineWorkspaceProvider};
use orbit_core::app::routine::{RoutineMachineIdentity, SweepOptions};
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::Run;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::contract::JobRunStepParams;
use orbit_types::task::{
    TASK_ARTIFACT_SCHEMA_VERSION, TaskComplexity, TaskDecision, TaskStatus, TaskType,
};
use orbit_types::workflow::activity_job::{V2AuditEvent, V2AuditEventKind};
use orbit_types::workflow::{
    DeliveryRefusal, FORGE_UNAVAILABLE_ERROR_CODE, FORGE_UNAVAILABLE_EXPIRED_EVENT,
    FinalRecoveryCheckpoint, ForgeUnavailableHold, JobRunState, JobTargetType, PipelineState,
    PrOpenGraphqlQuotaHold, SOURCE_REPAIR_KEY,
};
use orbit_types::workspace::{Workspace, WorkspaceStatus};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;
use tracing_subscriber::prelude::*;

/// The one rulesets read the completion gate may send for the `main` base.
const RULES_READ: &str = "api repos/{owner}/{repo}/rules/branches/main?per_page=100";

/// The one classic-protection read the completion gate may send for `main`.
const PROTECTION_READ: &str = "api repos/{owner}/{repo}/branches/main/protection";

struct RunEvents {
    run_id: String,
    count: Arc<AtomicUsize>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for RunEvents {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Visitor<'a> {
            run_id: &'a str,
            matches: bool,
        }
        impl tracing::field::Visit for Visitor<'_> {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if matches!(field.name(), "run_id" | "source_run_id")
                    && format!("{value:?}") == self.run_id
                {
                    self.matches = true;
                }
            }
        }
        if event.metadata().target() == "orbit.core.sweep" {
            let mut visitor = Visitor {
                run_id: &self.run_id,
                matches: false,
            };
            event.record(&mut visitor);
            if visitor.matches {
                self.count.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
}

struct WarningRecord {
    task_id: Option<String>,
    message: String,
}

#[derive(Clone, Default)]
struct CapturedWarnings(Arc<std::sync::Mutex<Vec<WarningRecord>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CapturedWarnings {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Visitor {
            task_id: Option<String>,
            message: String,
        }
        impl tracing::field::Visit for Visitor {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                match field.name() {
                    "task_id" => self.task_id = Some(value.to_string()),
                    "message" => self.message = value.to_string(),
                    _ => {}
                }
            }
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                match field.name() {
                    "task_id" => self.task_id = Some(format!("{value:?}").trim_matches('"').into()),
                    "message" => self.message = format!("{value:?}"),
                    _ => {}
                }
            }
        }
        if *event.metadata().level() <= tracing::Level::WARN {
            let mut visitor = Visitor {
                task_id: None,
                message: String::new(),
            };
            event.record(&mut visitor);
            self.0.lock().unwrap().push(WarningRecord {
                task_id: visitor.task_id,
                message: visitor.message,
            });
        }
    }
}

struct SingleWorkspace(Run);

impl RoutineWorkspaceProvider for SingleWorkspace {
    fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        let workspace = Workspace {
            id: self.0.base().workspace_id()?,
            name: "test-workspace".into(),
            retired_names: Vec::new(),
            owner_machine_id: None,
            git_remote: None,
            ship_mode: None,
            base_branch: "main".into(),
            status: WorkspaceStatus::Active,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        Ok(DiscoveredWorkspaces {
            entries: vec![(workspace, self.0.clone())],
            ..DiscoveredWorkspaces::default()
        })
    }
}

fn run_isolated_test(test_name: &str) -> bool {
    const CHILD: &str = "ORBIT_TEST_FORGE_HOLD_RESUME_CHILD";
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
    let output = orbit_common::test_env::run_child_test(&mut command, test_name, home.path());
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
    global: PathBuf,
    runtime: Run,
    jobs: Arc<JobRuns>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_job("test_pipeline", json!([]))
    }

    fn with_job(job_id: &str, steps: serde_json::Value) -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        // Submitted runs execute in-process. The substitute child test
        // stays alive while the fixture does, so the supervisor never sees a
        // resumed run's worker exit before its run starts and interrupts the
        // run (blocking its task) while the test is still asserting.
        crate::worker_fixture::install(root.path(), "removed");
        let global = root.path().join("home/.orbit");
        let repo = root.path().join("repo");
        let jobs_dir = global.join("resources/jobs");
        std::fs::create_dir_all(&jobs_dir).unwrap();
        std::fs::create_dir_all(repo.join(".orbit")).unwrap();
        std::fs::write(
            jobs_dir.join(format!("{job_id}.yaml")),
            json!({
                "schemaVersion": 2, "kind": "Job", "metadata": {"name": job_id},
                "spec": {"state": "enabled", "steps": steps},
            })
            .to_string(),
        )
        .unwrap();
        let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap();
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
        );
        Self {
            _root: root,
            global,
            runtime,
            jobs,
        }
    }

    /// An in-progress task whose delivery run ended held: with a forge hold
    /// first held at `held_since`, or, without one, for another reason.
    fn held_delivery(&self, held_since: Option<DateTime<Utc>>) -> (String, String) {
        self.held_delivery_for_job("test_pipeline", held_since)
    }

    fn held_delivery_for_job(
        &self,
        job_id: &str,
        held_since: Option<DateTime<Utc>>,
    ) -> (String, String) {
        let task = task::add_task(
            &self.runtime,
            TaskAddParams {
                title: "Forge hold fixture".to_string(),
                description: "A task whose delivery push the forge refused.".to_string(),
                acceptance_criteria: vec!["Delivered.".to_string()],
                plan: "1. Deliver it.".to_string(),
                complexity: TaskComplexity::Medium,
                task_type: Some(TaskType::Bug),
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        let input = json!({
            "task_ids": [task], "workspace_path": self._root.path().join("repo"),
        });
        let run = self
            .jobs
            .insert_job_run(job_id, 1, Utc::now(), Some(input.clone()), None)
            .unwrap();
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .apply_task_automation_update(
                &task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::InProgress),
                    job_run_id: Some(run.run_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();

        self.hold_run(&run.run_id, held_since);
        (task, run.run_id)
    }

    fn hold_run(&self, run_id: &str, held_since: Option<DateTime<Utc>>) {
        let run = self.jobs.get_job_run(run_id).unwrap().unwrap();
        // Its worker has exited, as a finished run's has.
        let mut worker = Command::new("true").spawn().unwrap();
        worker.wait().unwrap();
        self.jobs
            .mark_job_run_running(&run.run_id, Utc::now(), worker.id())
            .unwrap();

        let mut state = self
            .jobs
            .read_run_state(run_id)
            .unwrap()
            .unwrap_or_else(|| {
                PipelineState::new(run.run_id.clone(), run.job_id, run.input.unwrap())
            });
        state.pull_drain.forge_hold = held_since.map(|held_since| ForgeUnavailableHold {
            target_ref: "refs/heads/orbit/candidate".to_string(),
            head_sha: "0123456789abcdef0123456789abcdef01234567".to_string(),
            attempts: 6,
            waited_ms: 300_000,
            diagnostic: "! [remote rejected] orbit/candidate -> orbit/candidate \
                         (Internal Server Error)"
                .to_string(),
            step_id: "push".to_string(),
            held_at: held_since,
            held_since,
        });
        self.jobs.write_run_state(&run.run_id, &state).unwrap();
        let now = Utc::now();
        self.jobs
            .complete_job_run_step(
                &run.run_id,
                &JobRunStepParams {
                    lock_wait_ms: None,
                    step_index: 1,
                    target_type: JobTargetType::Activity,
                    target_id: "diagnostic".to_string(),
                    started_at: now,
                    finished_at: now,
                    duration_ms: Some(1),
                    exit_code: None,
                    agent_response_json: None,
                    state: JobRunState::Held,
                    error_code: Some(
                        held_since
                            .map_or("review_evidence_pending", |_| FORGE_UNAVAILABLE_ERROR_CODE)
                            .to_string(),
                    ),
                    error_message: Some("held".to_string()),
                },
            )
            .unwrap();
        self.jobs
            .finalize_job_run(&run.run_id, JobRunState::Held, now, None)
            .unwrap();
    }

    fn admit_unrelated_run(&self, task: &str) -> String {
        let run = self
            .jobs
            .insert_job_run(
                "test_pipeline",
                1,
                Utc::now(),
                Some(json!({"task_ids": [task]})),
                None,
            )
            .unwrap();
        self.jobs
            .mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
            .unwrap();
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .apply_task_automation_update(
                task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::InProgress),
                    job_run_id: Some(run.run_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        run.run_id
    }

    fn tick(&self) {
        self.tick_at(chrono::Utc::now());
    }

    fn tick_at(&self, now: DateTime<Utc>) {
        let sweep = orbit_core::test_support::run_sweep_at(
            &self.global,
            SweepOptions::default(),
            RoutineMachineIdentity {
                machine_id: "test-mach".into(),
                machine_name: "test-host".into(),
            },
            &SingleWorkspace(self.runtime.clone()),
            now,
        )
        .expect("sweep runs");
        assert!(!sweep.lock_busy);
    }

    fn held_pr_open_quota_delivery(
        &self,
        extra_input: serde_json::Map<String, serde_json::Value>,
        hold: Option<PrOpenGraphqlQuotaHold>,
        refusal: DeliveryRefusal,
    ) -> (String, String) {
        let task = task::add_task(
            &self.runtime,
            TaskAddParams {
                title: "pr_open quota hold fixture".to_string(),
                description: "A task held at pr_open on local graphql quota.".to_string(),
                acceptance_criteria: vec!["Delivered.".to_string()],
                plan: "1. Deliver it.".to_string(),
                complexity: TaskComplexity::Medium,
                task_type: Some(TaskType::Bug),
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        let mut input = json!({
            "task_ids": [task], "workspace_path": self._root.path().join("repo"),
        });
        input.as_object_mut().unwrap().extend(extra_input);
        let run = self
            .jobs
            .insert_job_run("test_pipeline", 1, Utc::now(), Some(input.clone()), None)
            .unwrap();
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .apply_task_automation_update(
                &task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::InProgress),
                    job_run_id: Some(run.run_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();

        let mut worker = Command::new("true").spawn().unwrap();
        worker.wait().unwrap();
        self.jobs
            .mark_job_run_running(&run.run_id, Utc::now(), worker.id())
            .unwrap();

        let mut state = PipelineState::new(run.run_id.clone(), run.job_id.clone(), input);
        state.record_step(
            0,
            JobRunState::Success,
            Some(json!({"job_run_id": run.run_id})),
            None,
        );
        state.pull_drain.pr_open_graphql_quota_hold = hold.map(|mut hold| {
            if hold.delivery_task_ids.is_empty() {
                hold.delivery_task_ids = vec![task.clone()];
            }
            hold
        });
        self.jobs.write_run_state(&run.run_id, &state).unwrap();
        let now = Utc::now();
        self.jobs
            .complete_job_run_step(
                &run.run_id,
                &JobRunStepParams {
                    lock_wait_ms: None,
                    step_index: 1,
                    target_type: JobTargetType::Activity,
                    target_id: "diagnostic".to_string(),
                    started_at: now,
                    finished_at: now,
                    duration_ms: Some(1),
                    exit_code: None,
                    agent_response_json: None,
                    state: JobRunState::Held,
                    error_code: Some(refusal.error_code().to_string()),
                    error_message: Some("held".to_string()),
                },
            )
            .unwrap();
        self.jobs
            .finalize_job_run(&run.run_id, JobRunState::Held, now, None)
            .unwrap();
        (task, run.run_id)
    }

    fn retries(&self, run: &str) -> usize {
        self.jobs.job_run_retries(run, 10).unwrap().len()
    }

    fn status(&self, task: &str) -> TaskStatus {
        task::get_task(self.runtime.stored(), task).unwrap().status
    }
}

/// Keep `orbit_clock::clock_status` probes off the real host service
/// manager (STD-03 §R20): drop the session-bus environment and, on Unix,
/// shadow `systemctl`/`launchctl` with stubs that report the Orbit clock
/// unit missing, so a busy search-index failure resolves deterministically
/// as "no scheduled sweep active" on any host. The isolated child runs one
/// test, so the process-environment changes cannot leak into siblings.
fn isolate_native_clock_manager(_fx: &Fixture) {
    // SAFETY: the isolated child executes a single test; no sibling test
    // reads these variables concurrently.
    unsafe {
        std::env::remove_var("XDG_RUNTIME_DIR");
        std::env::remove_var("DBUS_SESSION_BUS_ADDRESS");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let bin = _fx._root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for (program, script) in [
            (
                "systemctl",
                "#!/bin/sh\necho 'Unit orbit-sweep.timer could not be found.' >&2\nexit 4\n",
            ),
            (
                "launchctl",
                "#!/bin/sh\necho 'Could not find service \"com.orbit.sweep\" in domain for user gui: 501' >&2\nexit 1\n",
            ),
        ] {
            let stub = bin.join(program);
            std::fs::write(&stub, script).unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )))
        .unwrap();
        // SAFETY: same single-test child process as above.
        unsafe { std::env::set_var("PATH", path) };
    }
}

fn refuse_interrupted_child(fx: &Fixture, child: &str) {
    fx.jobs
        .finalize_job_run(child, JobRunState::Interrupted, Utc::now(), None)
        .unwrap();
    let result =
        orbit_core::app::run::submit_resume_run(&fx.runtime, child, Some("operator"), None);
    assert!(
        matches!(result, Err(OrbitError::JobValidation(_))),
        "{result:?}"
    );
    fx.tick();
    assert_eq!(fx.retries(child), 0);
}

#[test]
fn a_released_batch_waits_for_every_member_and_resumes_once() {
    if run_isolated_test(
        "forge_hold_resume::a_released_batch_waits_for_every_member_and_resumes_once",
    ) {
        return;
    }
    let steps = [
        ("worktree", "worktree_setup"),
        ("push", "git_push"),
        ("pr_open", "pr_open"),
        ("merge", "git_merge"),
    ].map(|(id, action)| {
        json!({"id": id, "spec": {"type": "deterministic", "action": action, "config": {}}})
    });
    let fx = Fixture::with_job("test_pipeline", json!(steps));
    let (peer, _) = fx.held_delivery(None);
    let (first, run) = fx.held_pr_open_quota_delivery(
        serde_json::Map::from_iter([("task_id".into(), json!(peer))]),
        None,
        DeliveryRefusal::TaskHeld,
    );
    for id in [&first, &peer] {
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                id,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Review),
                    job_run_id: Some(run.clone()),
                    execution_summary: Some("Candidate published and reviewed.".into()),
                    external_refs: vec![orbit_types::task::ExternalRef {
                        system: orbit_types::task::GITHUB_PR_EXTERNAL_REF_SYSTEM.into(),
                        id: "42".into(),
                        url: None,
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let mut state = fx.jobs.read_run_state(&run).unwrap().unwrap();
    for (index, (name, output)) in (0u32..).zip([
        (
            "worktree",
            json!({"job_run_id": run, "workspace_path": fx._root.path().join("repo")}),
        ),
        ("push", json!({"local_sha": "a".repeat(40)})),
        ("pr_open", json!({"pr_number": "42", "base": "main"})),
    ]) {
        state.record_step(
            index,
            JobRunState::Success,
            Some(output.clone()),
            Some(json!({(name): output})),
        );
    }
    state.completion_deadlines.insert("42".into(), 1);
    fx.jobs.write_run_state(&run, &state).unwrap();
    crate::task_hold_fixture::set(&fx.runtime, &peer);
    fx.tick();
    assert_eq!(fx.retries(&run), 0);
    crate::task_hold_fixture::release(&fx.runtime, &peer);
    orbit_core::app::run::submit_resume_run(&fx.runtime, &run, Some("operator"), None)
        .expect_err("only the clock may continue the batch");
    assert_eq!(fx.retries(&run), 0);
    fx.tick();
    fx.tick();
    assert_eq!(fx.retries(&run), 1);
    let child = fx.jobs.job_run_retries(&run, 1).unwrap().remove(0);
    let fresh = fx.jobs.read_run_state(&child.run_id).unwrap().unwrap();
    assert!(!fresh.completion_deadlines.contains_key("42"));
    refuse_interrupted_child(&fx, &child.run_id);
}

#[test]
fn a_released_local_delivery_has_one_clock_continuation() {
    if run_isolated_test("forge_hold_resume::a_released_local_delivery_has_one_clock_continuation")
    {
        return;
    }
    let step = |id: &str, action: &str| {
        json!({
            "id": id, "spec": {"type": "deterministic", "action": action, "config": {}}
        })
    };
    let fx = Fixture::with_job(
        "test_pipeline",
        json!([
            step("worktree", "worktree_setup"),
            step("commit", "git_commit"),
            step("merge", "git_merge")
        ]),
    );
    let held = || {
        let (task, id) =
            fx.held_pr_open_quota_delivery(Default::default(), None, DeliveryRefusal::TaskHeld);
        let mut state = fx.jobs.read_run_state(&id).unwrap().unwrap();
        let worktree = json!({"job_run_id": id, "workspace_path": fx._root.path().join("repo")});
        let commit = json!({"commit_sha": "a".repeat(40)});
        state.record_step(0, JobRunState::Success, Some(worktree.clone()), None);
        state.record_step(1, JobRunState::Success, Some(commit.clone()), None);
        state.pipeline = json!({"worktree": worktree, "commit": commit});
        fx.jobs.write_run_state(&id, &state).unwrap();
        (task, id)
    };
    let manual =
        |id: &str| orbit_core::app::run::submit_resume_run(&fx.runtime, id, Some("operator"), None);
    let (task, source) = held();
    crate::task_hold_fixture::set(&fx.runtime, &task);
    fx.tick();
    assert_eq!(fx.retries(&source), 0);
    crate::task_hold_fixture::release(&fx.runtime, &task);
    assert!(matches!(manual(&source), Err(OrbitError::JobValidation(_))));
    assert_eq!(fx.retries(&source), 0);
    fx.tick();
    assert_eq!(fx.retries(&source), 1);
    assert!(matches!(manual(&source), Err(OrbitError::JobValidation(_))));
    fx.tick();
    assert_eq!(fx.retries(&source), 1);

    let child = fx.jobs.job_run_retries(&source, 1).unwrap().remove(0);
    refuse_interrupted_child(&fx, &child.run_id);
    let (_, second) = held();
    fx.tick();
    let child = fx.jobs.job_run_retries(&second, 1).unwrap().remove(0);
    fx.jobs
        .finalize_job_run(&child.run_id, JobRunState::Cancelled, Utc::now(), None)
        .unwrap();
    fx.tick();
    assert_eq!(
        fx.retries(&second),
        1,
        "even a terminal child consumes the clock continuation"
    );
    // Simulate a tick whose earlier observation preceded the first child.
    assert!(
        fx.jobs
            .insert_resume_job_run("test_pipeline", 2, Utc::now(), None, &second, true)
            .is_err()
    );
    assert_eq!(fx.retries(&second), 1);
    assert!(matches!(manual(&second), Err(OrbitError::JobValidation(_))));
    assert_eq!(fx.retries(&second), 1);

    // The ordinary forge resumer cannot adopt a stopped clock continuation.
    let (_, third) = held();
    fx.tick();
    let child = fx.jobs.job_run_retries(&third, 1).unwrap().remove(0);
    fx.hold_run(&child.run_id, Some(Utc::now() - Duration::minutes(1)));
    fx.tick();
    assert_eq!(fx.retries(&child.run_id), 0);
}

#[test]
fn the_clock_resumes_a_forge_held_run_once_per_hold_inside_the_window() {
    if run_isolated_test(
        "forge_hold_resume::the_clock_resumes_a_forge_held_run_once_per_hold_inside_the_window",
    ) {
        return;
    }
    let fx = Fixture::new();
    let (forge_task, forge_run) = fx.held_delivery(Some(Utc::now() - Duration::minutes(30)));
    let (other_task, other_run) = fx.held_delivery(None);

    fx.tick();

    assert_eq!(fx.retries(&forge_run), 1, "the forge-held run is resumed");
    let resumed = &fx.jobs.job_run_retries(&forge_run, 1).unwrap()[0];
    assert_eq!(
        resumed.retry_source_run_id.as_deref(),
        Some(forge_run.as_str())
    );
    assert_eq!(fx.retries(&other_run), 0, "a run held for another reason");
    assert_eq!(fx.status(&forge_task), TaskStatus::InProgress);
    assert_eq!(fx.status(&other_task), TaskStatus::InProgress);

    fx.tick();
    assert_eq!(
        fx.retries(&forge_run),
        1,
        "the retry is the lineage's attempt now; the source is not resumed again"
    );
}

/// One held run whose stored state does not parse is left for a later tick;
/// the pass still resumes and expires the runs around it.
#[test]
fn an_unreadable_held_run_does_not_stop_the_forge_hold_pass() {
    if run_isolated_test(
        "forge_hold_resume::an_unreadable_held_run_does_not_stop_the_forge_hold_pass",
    ) {
        return;
    }
    let fx = Fixture::new();
    let recent = Some(Utc::now() - Duration::minutes(30));
    // Unreadable runs on both sides, so either listing order reaches one first.
    let (_, first) = fx.held_delivery(recent);
    let (_, retried) = fx.held_delivery(recent);
    let (expired_task, expired) = fx.held_delivery(Some(Utc::now() - Duration::hours(3)));
    let (_, last) = fx.held_delivery(recent);
    for run in [&first, &last] {
        let changed = fx
            .runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .connection()
            .lock()
            .unwrap()
            .execute(
                "UPDATE job_run_states SET pipeline_state_json = '{' \
                 WHERE workspace_id = ?1 AND run_id = ?2",
                rusqlite::params![fx.runtime.base().workspace_id().unwrap(), run],
            )
            .unwrap();
        assert_eq!(changed, 1);
    }

    fx.tick();

    assert_eq!(fx.retries(&retried), 1, "the readable hold is resumed");
    assert_eq!(fx.retries(&expired), 0);
    assert_eq!(fx.status(&expired_task), TaskStatus::Blocked);
    for run in [&first, &last] {
        assert_eq!(fx.retries(run), 0, "an unreadable hold is not resumed");
    }
}

#[test]
fn past_the_window_the_clock_blocks_the_task_and_a_manual_resume_readmits_it() {
    if run_isolated_test(
        "forge_hold_resume::past_the_window_the_clock_blocks_the_task_and_a_manual_resume_readmits_it",
    ) {
        return;
    }
    let fx = Fixture::new();
    let (task, run) = fx.held_delivery(Some(Utc::now() - Duration::hours(3)));
    // A real resumed delivery keeps the original batch binding through its
    // successful worktree checkpoint, even though the retry owns cleanup.
    fx.jobs
        .update_run_state(&run, &mut |_, state| {
            state.record_step(
                0,
                JobRunState::Success,
                Some(json!({"job_run_id": run})),
                None,
            );
            Ok(())
        })
        .unwrap();

    fx.tick();

    assert_eq!(fx.retries(&run), 0, "the clock stops retrying");
    assert_eq!(fx.status(&task), TaskStatus::Blocked);
    let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    let entry = history.last().unwrap();
    assert_eq!(entry.event, FORGE_UNAVAILABLE_EXPIRED_EVENT, "{entry:?}");
    let note = entry.note.as_deref().unwrap();
    assert!(note.contains(&format!("run={run};")), "{note}");
    assert!(
        note.contains("0123456789abcdef"),
        "names the held head: {note}"
    );

    fx.tick();
    assert_eq!(fx.retries(&run), 0);
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &task)
            .unwrap()
            .len(),
        history.len()
    );

    let invoke = orbit_core::app::run::submit_resume_run(&fx.runtime, &run, Some("operator"), None)
        .expect("a forge-held run is resumable");
    assert_eq!(fx.retries(&run), 1);
    assert_eq!(fx.status(&task), TaskStatus::InProgress);
    let readmitted = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    let entry = readmitted.last().unwrap();
    assert_eq!(entry.event, "resume_readmitted", "{entry:?}");
    assert_eq!(
        entry.decision,
        Some(TaskDecision::ResumeCoupling {
            owner_run_id: run.clone(),
            resumed_run_id: invoke.run_id.clone(),
        }),
        "{entry:?}"
    );
    assert!(
        entry.note.as_deref().unwrap().contains(&invoke.run_id),
        "{entry:?}"
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &task)
            .unwrap()
            .job_run_id
            .as_deref(),
        Some(run.as_str())
    );
    let resumed_state = fx.jobs.read_run_state(&invoke.run_id).unwrap().unwrap();
    assert!(
        resumed_state.pull_drain.forge_hold_expired_at.is_none(),
        "expiry belongs to the source hold"
    );

    // If a manually resumed push holds again, that attempt expires once too,
    // using its durable coupling rather than the older checkpoint binding.
    fx.hold_run(&invoke.run_id, Some(Utc::now() - Duration::hours(3)));
    fx.tick();
    assert_eq!(fx.status(&task), TaskStatus::Blocked);
    let retry_history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    let entry = retry_history.last().unwrap();
    assert_eq!(entry.event, FORGE_UNAVAILABLE_EXPIRED_EVENT);
    assert!(
        entry
            .note
            .as_deref()
            .unwrap()
            .contains(&format!("run={};", invoke.run_id))
    );
    fx.tick();
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &task)
            .unwrap()
            .len(),
        retry_history.len()
    );
}

#[test]
fn expired_hold_does_not_block_or_log_again_after_readmission() {
    if run_isolated_test(
        "forge_hold_resume::expired_hold_does_not_block_or_log_again_after_readmission",
    ) {
        return;
    }
    for unrelated_run in [true, false] {
        let fx = Fixture::new();
        let (task, run) = fx.held_delivery(Some(Utc::now() - Duration::hours(3)));
        let events = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(RunEvents {
            run_id: run.clone(),
            count: events.clone(),
        });
        let _subscriber = tracing::subscriber::set_default(subscriber);
        fx.tick();
        assert_eq!(fx.status(&task), TaskStatus::Blocked);
        assert_eq!(events.load(Ordering::SeqCst), 1, "one expiry diagnostic");
        let expired_state =
            serde_json::to_value(fx.jobs.read_run_state(&run).unwrap().unwrap()).unwrap();
        assert!(!expired_state["forge_hold_expired_at"].is_null());

        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap();
        let current_run = if unrelated_run {
            fx.admit_unrelated_run(&task)
        } else {
            orbit_core::test_support::EngineHost::new(&fx.runtime)
                .apply_task_automation_update(
                    &task,
                    TaskAutomationUpdate {
                        status: Some(TaskStatus::InProgress),
                        ..Default::default()
                    },
                )
                .unwrap();
            run.clone()
        };
        let admitted_task =
            serde_json::to_value(task::get_task(fx.runtime.stored(), &task).unwrap()).unwrap();
        let admitted_run =
            serde_json::to_value(fx.jobs.get_job_run(&current_run).unwrap().unwrap()).unwrap();
        let history =
            serde_json::to_value(task::get_task_history(fx.runtime.stored(), &task).unwrap())
                .unwrap();
        for _ in 0..2 {
            fx.tick();
            assert_eq!(
                serde_json::to_value(task::get_task(fx.runtime.stored(), &task).unwrap()).unwrap(),
                admitted_task
            );
            assert_eq!(
                serde_json::to_value(fx.jobs.get_job_run(&current_run).unwrap().unwrap()).unwrap(),
                admitted_run
            );
            assert_eq!(
                serde_json::to_value(task::get_task_history(fx.runtime.stored(), &task).unwrap())
                    .unwrap(),
                history
            );
            assert_eq!(
                serde_json::to_value(fx.jobs.read_run_state(&run).unwrap().unwrap()).unwrap(),
                expired_state
            );
            assert_eq!(
                events.load(Ordering::SeqCst),
                1,
                "expired hold is not logged again"
            );
            assert_eq!(fx.retries(&run), 0);
        }
        if !unrelated_run {
            // Simulate interruption after the task event committed but before
            // the run acknowledgement: history must still prevent a second block.
            fx.jobs
                .update_run_state(&run, &mut |_, state| {
                    state.pull_drain.forge_hold_expired_at = None;
                    Ok(())
                })
                .unwrap();
            fx.tick();
            assert_eq!(
                serde_json::to_value(task::get_task(fx.runtime.stored(), &task).unwrap()).unwrap(),
                admitted_task
            );
            assert_eq!(
                serde_json::to_value(task::get_task_history(fx.runtime.stored(), &task).unwrap())
                    .unwrap(),
                history
            );
            assert_eq!(events.load(Ordering::SeqCst), 1);
            assert!(
                fx.jobs
                    .read_run_state(&run)
                    .unwrap()
                    .unwrap()
                    .pull_drain
                    .forge_hold_expired_at
                    .is_some()
            );
        }
    }
}

#[test]
fn expiry_leaves_a_task_admitted_under_an_unrelated_run_alone() {
    if run_isolated_test(
        "forge_hold_resume::expiry_leaves_a_task_admitted_under_an_unrelated_run_alone",
    ) {
        return;
    }
    let fx = Fixture::new();
    let (task, held_run) = fx.held_delivery(Some(Utc::now() - Duration::hours(3)));
    let current_run = fx.admit_unrelated_run(&task);
    let task_before =
        serde_json::to_value(task::get_task(fx.runtime.stored(), &task).unwrap()).unwrap();
    let run_before =
        serde_json::to_value(fx.jobs.get_job_run(&current_run).unwrap().unwrap()).unwrap();
    let history_before =
        serde_json::to_value(task::get_task_history(fx.runtime.stored(), &task).unwrap()).unwrap();

    fx.tick();
    fx.tick();

    assert_eq!(
        serde_json::to_value(task::get_task(fx.runtime.stored(), &task).unwrap()).unwrap(),
        task_before
    );
    assert_eq!(
        serde_json::to_value(fx.jobs.get_job_run(&current_run).unwrap().unwrap()).unwrap(),
        run_before
    );
    assert_eq!(
        serde_json::to_value(task::get_task_history(fx.runtime.stored(), &task).unwrap()).unwrap(),
        history_before
    );
    assert!(
        fx.jobs
            .read_run_state(&held_run)
            .unwrap()
            .unwrap()
            .pull_drain
            .forge_hold_expired_at
            .is_some()
    );
    assert_eq!(fx.retries(&held_run), 0);
}

#[cfg(unix)]
#[test]
fn completion_with_inconclusive_check_evidence_can_be_resumed() {
    if run_isolated_test(
        "forge_hold_resume::completion_with_inconclusive_check_evidence_can_be_resumed",
    ) {
        return;
    }
    use std::os::unix::fs::PermissionsExt;

    let step = |id: &str, action: &str| json!({"id": id, "spec": {"type": "deterministic", "action": action, "config": {}}});
    let completed = [
        ("worktree", "pipeline_success_guard", json!({})),
        (
            "implement_bundle",
            "pipeline_success_guard",
            json!({"success": true}),
        ),
        ("commit", "git_commit", json!({"commit_sha": "candidate"})),
        (
            "prepare_branch",
            "pr_prepare",
            json!({"head": "orbit/candidate"}),
        ),
        (
            "sync_base",
            "git_rebase",
            json!({"head_sha": "published-head"}),
        ),
        (
            "validate",
            "pipeline_success_guard",
            json!({"validated": true}),
        ),
        (
            "push",
            "git_push",
            json!({"branch": "orbit/candidate", "local_sha": "published-head"}),
        ),
        (
            "pr_open",
            "pr_open",
            json!({"pr_number": "17", "head": "orbit/candidate", "base": "main"}),
        ),
    ];
    let completion = completed.len();
    // Retain the normal completion bindings so a replay that drops any of
    // these checkpoint outputs cannot make a successful forge observation.
    let steps = completed
        .iter()
        .map(|(id, action, _)| step(id, action))
        .chain([json!({
            "id": "complete_pr", "spec": {"type": "deterministic", "action": "pr_complete", "config": {}},
            "default_input": {
                "job_run_id": "{{ steps.worktree.output.job_run_id }}",
                "workspace_path": "{{ input.workspace_path }}",
                "completed_task_ids": "{{ input.task_ids }}",
                "pr_number": "{{ steps.pr_open.output.pr_number }}",
                "head": "{{ steps.pr_open.output.head }}",
                "base": "{{ steps.pr_open.output.base }}",
                "published_head_sha": "{{ steps.push.output.local_sha }}",
                "completion": "review", "auto_fix": true, "max_wait_seconds": 0,
            }
        })])
        .collect::<Vec<_>>();
    let fx = Fixture::with_job("task_pr_pipeline", json!(steps));
    let (task, run) = fx.held_delivery_for_job("task_pr_pipeline", None);
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                execution_summary: Some(
                    "Delivered the candidate and opened its pull request; completion awaits readable check evidence."
                        .into(),
                ),
                ..Default::default()
            },
        )
        .unwrap();
    let recovery: FinalRecoveryCheckpoint = serde_json::from_value(json!({
        "key": {"run_id": run, "attempt": 1},
        "task_id": task, "failed_step_id": "implement_bundle", "admitted_at": Utc::now(),
        "decision": {"decision": "resume", "step_id": "implement_bundle", "rationale": "Repair the candidate"},
        "outcome": {"kind": "resume"},
        "resume_context": {
            "step_id": "implement_bundle", "failed_step_id": "implement_bundle",
            "rationale": "Repair the candidate", "refusal": "fixture failure", "refused_output": null,
        }
    }))
    .unwrap();
    fx.jobs
        .update_run_state(&run, &mut |_, state| {
            for (index, (id, _, mut output)) in (0..).zip(completed.clone()) {
                if id == "worktree" {
                    output["job_run_id"] = json!(run);
                }
                state.record_step(
                    index,
                    JobRunState::Success,
                    Some(output.clone()),
                    Some(json!({id: output})),
                );
            }
            state.final_recovery = Some(recovery.clone());
            Ok(())
        })
        .unwrap();
    let bin = fx._root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let calls = fx._root.path().join("forge-calls");
    let gh = bin.join("gh");
    let mut observation = json!({
        "state": "OPEN", "mergeStateStatus": "CLEAN", "headRefOid": "published-head",
        "headRefName": "orbit/candidate", "baseRefName": "main",
        "reviewDecision": "APPROVED", "statusCheckRollup": [],
    });
    let required_checks = json!({"data":{"repository":{"pullRequest":{
        "headRefOid":"published-head", "commits":{"nodes":[{"commit":{
            "oid":"published-head", "statusCheckRollup":null,
        }}]},
    }}}});
    let status = bin.join("status.json");
    std::fs::write(
        &gh,
        format!(
            concat!(
                "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$*\" >> '{calls}'\n",
                "case \"$*\" in\n",
                "'{rules}') echo '[]'; exit ;;\n",
                "'{protection}')\n",
                "  echo '{{\"message\":\"Branch not protected\",\"status\":\"404\"}}'\n",
                "  echo 'gh: Branch not protected (HTTP 404)' >&2; exit 1 ;;\n",
                "esac\n",
                "case \"$1 $2\" in\n'pr view') cat '{status}' ;;\n",
                "'api graphql') echo '{required_checks}' ;;\n*) exit 1 ;;\nesac\n",
            ),
            calls = calls.display(),
            status = status.display(),
            rules = RULES_READ,
            protection = PROTECTION_READ,
            required_checks = required_checks,
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    // This complete fixture runs in its own exact-test child.
    unsafe { std::env::set_var("PATH", path) };
    let now = Utc::now();
    fx.jobs
        .complete_job_run_step(
            &run,
            &JobRunStepParams {
                lock_wait_ms: None,
                step_index: completion,
                // Finalization appends a diagnostic for the job, after the
                // activity audit row; the refusal belongs to this last row.
                target_type: JobTargetType::Job,
                target_id: "task_pr_pipeline".into(),
                started_at: now,
                finished_at: now,
                duration_ms: Some(1),
                exit_code: None,
                agent_response_json: None,
                state: JobRunState::Held,
                error_code: Some(
                    DeliveryRefusal::CheckEvidenceInconclusive
                        .error_code()
                        .into(),
                ),
                error_message: Some("failed-job log was throttled after bounded waits".into()),
            },
        )
        .unwrap();
    let source = fx.jobs.read_run_state(&run).unwrap().unwrap();
    for (head, expected) in [
        ("published-head", JobRunState::Success),
        ("foreign-head", JobRunState::Held),
    ] {
        observation["headRefOid"] = json!(head);
        std::fs::write(&status, observation.to_string()).unwrap();
        std::fs::write(&calls, "").unwrap();
        let resumed =
            orbit_core::app::run::submit_resume_run(&fx.runtime, &run, Some("operator"), None)
                .expect("completion can re-observe the existing pull request");
        let outcome = orbit_core::app::run::execute_pipeline_run_worker(
            &orbit_core::test_support::with_runtime_env(
                fx.runtime.clone(),
                orbit_common::Env::capture(),
            ),
            &resumed.run_id,
        );
        let finished = fx.jobs.get_job_run(&resumed.run_id).unwrap().unwrap();
        assert_eq!(finished.state, expected, "{outcome:?} {:?}", finished.steps);
        if expected == JobRunState::Held {
            assert_eq!(
                finished.steps.last().unwrap().error_code.as_deref(),
                Some(DeliveryRefusal::HeadChanged.error_code())
            );
        }
        let started = orbit_core::runtime::list_v2_audit_events(
            fx.runtime.stored(),
            orbit_store::V2AuditEventFilter {
                workspace_id: fx.runtime.base().workspace_id().unwrap(),
                run_id: Some(resumed.run_id.clone()),
                event_type: Some("step.started".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .into_iter()
        .map(|row| {
            serde_json::from_str::<V2AuditEvent>(&row.payload_json)
                .unwrap()
                .kind
        })
        .collect::<Vec<_>>();
        assert!(
            matches!(
                started.as_slice(),
                [V2AuditEventKind::StepStarted { step_id }] if step_id == "complete_pr"
            ),
            "{started:?}"
        );
        let resumed_state = fx.jobs.read_run_state(&resumed.run_id).unwrap().unwrap();
        for (index, (id, _, _)) in (0..).zip(&completed) {
            assert_eq!(resumed_state.pipeline[id], source.pipeline[id], "{id}");
            assert_eq!(
                resumed_state.step_output(index),
                source.step_output(index),
                "{id}"
            );
        }
        assert_eq!(resumed_state.final_recovery.as_ref(), Some(&recovery));
        let observed = std::fs::read_to_string(&calls).unwrap();
        assert!(observed.starts_with("pr view 17 "), "{observed}");
        // Completion re-observes read-only: the pull request, its checks, and the base
        // branch's rulesets and classic protection that the required-check gate reads.
        assert!(
            observed.lines().all(|line| {
                line.starts_with("pr view 17 ")
                    || line.starts_with("api graphql ")
                    || line == RULES_READ
                    || line == PROTECTION_READ
            }),
            "{observed}"
        );
    }
    assert_eq!(fx.retries(&run), 2);
}

fn find_task_events_log(root: &Path, task_id: &str) -> PathBuf {
    fn walk(dir: &Path, task_id: &str) -> Option<PathBuf> {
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

#[test]
fn forge_expiry_honors_typed_and_legacy_auto_fix_resume_coupling_and_leaves_review_untouched() {
    if run_isolated_test(
        "forge_hold_resume::forge_expiry_honors_typed_and_legacy_auto_fix_resume_coupling_and_leaves_review_untouched",
    ) {
        return;
    }
    use std::io::Write;

    let fx = Fixture::new();
    let expired_at = Utc::now() - Duration::hours(3);

    // 1. Typed ResumeCoupling takes precedence over a conflicting note:
    // expiring the old batch leaves the task alone, expiring the retry blocks it.
    let (typed_task, typed_batch) = fx.held_delivery(Some(expired_at));
    let typed_retry = fx
        .jobs
        .insert_job_run(
            "test_pipeline",
            2,
            Utc::now(),
            Some(json!({
                "task_ids": [typed_task],
                "workspace_path": fx._root.path().join("repo"),
            })),
            Some(typed_batch.clone()),
        )
        .unwrap()
        .run_id;
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &typed_task,
            TaskAutomationUpdate {
                status_event: Some("resume_readmitted".into()),
                status_note: Some(
                    "resume lineage reconciliation: run 'wrong-run' resumes 'wrong-batch'; \
                     stage=in-progress; blocking_run=wrong-batch; reused_promotion=false; \
                     owner_run_id=wrong-batch"
                        .into(),
                ),
                status_decision: Some(TaskDecision::ResumeCoupling {
                    owner_run_id: typed_batch.clone(),
                    resumed_run_id: typed_retry.clone(),
                }),
                ..Default::default()
            },
        )
        .unwrap();
    fx.tick();
    assert_eq!(
        fx.status(&typed_task),
        TaskStatus::InProgress,
        "expired batch cannot block a task whose typed ResumeCoupling names retry"
    );
    fx.hold_run(&typed_retry, Some(expired_at));
    fx.tick();
    assert_eq!(fx.status(&typed_task), TaskStatus::Blocked);
    let typed_history = task::get_task_history(fx.runtime.stored(), &typed_task).unwrap();
    let typed_last = typed_history.last().unwrap();
    assert_eq!(typed_last.event, FORGE_UNAVAILABLE_EXPIRED_EVENT);
    assert_eq!(
        typed_last.transition_run_id(),
        Some(typed_retry.as_str()),
        "{typed_last:?}"
    );

    // 2. Actual old decisionless events.jsonl row with the exact auto-fix suffix.
    let (legacy_task, legacy_batch) = fx.held_delivery(Some(expired_at));
    let legacy_retry = fx
        .jobs
        .insert_job_run(
            "test_pipeline",
            2,
            Utc::now(),
            Some(json!({
                "task_ids": [legacy_task],
                "workspace_path": fx._root.path().join("repo"),
            })),
            Some(legacy_batch.clone()),
        )
        .unwrap()
        .run_id;
    let events_path = find_task_events_log(fx._root.path(), &legacy_task);
    let legacy_row = json!({
        "schema_version": TASK_ARTIFACT_SCHEMA_VERSION,
        "event_id": "E-9010",
        "at": "2026-12-17T00:00:00Z",
        "by": "system",
        "type": "resume_readmitted",
        "note": format!(
            "resume lineage reconciliation: run '{legacy_retry}' resumes '{legacy_batch}'; \
             stage=in-progress; blocking_run={legacy_batch}; reused_promotion=false; \
             owner_run_id={legacy_batch}; out_of_run_auto_fix=true"
        ),
    });
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&events_path)
        .unwrap();
    writeln!(file, "{}", serde_json::to_string(&legacy_row).unwrap()).unwrap();
    drop(file);
    fx.tick();
    assert_eq!(
        fx.status(&legacy_task),
        TaskStatus::InProgress,
        "legacy auto-fix suffix couples cleanup to retry rather than batch"
    );
    fx.hold_run(&legacy_retry, Some(expired_at));
    fx.tick();
    assert_eq!(fx.status(&legacy_task), TaskStatus::Blocked);
    let legacy_history = task::get_task_history(fx.runtime.stored(), &legacy_task).unwrap();
    assert_eq!(
        legacy_history.last().unwrap().transition_run_id(),
        Some(legacy_retry.as_str())
    );

    // 3. Review task with typed ResumeCoupling remains untouched on forge expiry.
    let (review_task, review_batch) = fx.held_delivery(Some(expired_at));
    let review_retry = fx
        .jobs
        .insert_job_run(
            "test_pipeline",
            2,
            Utc::now(),
            Some(json!({
                "task_ids": [review_task],
                "workspace_path": fx._root.path().join("repo"),
            })),
            Some(review_batch.clone()),
        )
        .unwrap()
        .run_id;
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &review_task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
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
    fx.hold_run(&review_retry, Some(expired_at));
    fx.tick();
    assert_eq!(
        fx.status(&review_task),
        TaskStatus::Review,
        "forge expiry leaves review tasks untouched"
    );
}

#[test]
fn search_repairs_a_task_after_index_lock() {
    if run_isolated_test("forge_hold_resume::search_repairs_a_task_after_index_lock") {
        return;
    }
    let fx = Fixture::new();
    isolate_native_clock_manager(&fx);
    let task = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "Search repair fixture".into(),
            description: "original text".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let stores = fx.runtime.stored().stores();
    let index = stores.lexical_index().unwrap().store().unwrap();
    let lock = rusqlite::Connection::open(&fx.runtime.base().persistence().semantic_db).unwrap();
    let update = |text: &str| {
        task::update_task_as_human(
            &fx.runtime,
            &task.id,
            task::TaskUpdateParams {
                description: Some(text.into()),
                ..Default::default()
            },
            "test".into(),
        )
        .unwrap()
    };
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    update("firstquasarbeacon");
    assert!(
        !index
            .substring_task_ids("firstquasarbeacon")
            .unwrap()
            .contains(&task.id)
    );
    lock.execute_batch("ROLLBACK").unwrap();
    fx.tick();
    assert!(
        index
            .substring_task_ids("firstquasarbeacon")
            .unwrap()
            .contains(&task.id)
    );
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    update("stalequasarbeacon");
    lock.execute_batch("ROLLBACK").unwrap();
    update("newestquasarbeacon");
    fx.tick();
    assert!(
        index
            .substring_task_ids("newestquasarbeacon")
            .unwrap()
            .contains(&task.id)
    );
    assert!(
        !index
            .substring_task_ids("stalequasarbeacon")
            .unwrap()
            .contains(&task.id)
    );
}

#[test]
fn search_repair_skips_unreadable_task_and_repairs_later_pending_tasks() {
    if run_isolated_test(
        "forge_hold_resume::search_repair_skips_unreadable_task_and_repairs_later_pending_tasks",
    ) {
        return;
    }
    let fx = Fixture::new();
    isolate_native_clock_manager(&fx);
    let add = |title: &str| {
        task::add_task(
            &fx.runtime,
            TaskAddParams {
                title: title.into(),
                description: "original text".into(),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let first = add("First pending task");
    let second = add("Second pending task");
    let stores = fx.runtime.stored().stores();
    let index = stores.lexical_index().unwrap().store().unwrap();
    let lock = rusqlite::Connection::open(&fx.runtime.base().persistence().semantic_db).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    for (id, text) in [
        (&first.id, "unreadablefirstbeacon"),
        (&second.id, "repairedsecondbeacon"),
    ] {
        task::update_task_as_human(
            &fx.runtime,
            id,
            task::TaskUpdateParams {
                description: Some(text.into()),
                ..Default::default()
            },
            "test".into(),
        )
        .unwrap();
    }
    lock.execute_batch("ROLLBACK").unwrap();
    let pending_before = stores.task_coordination().pending_search_repairs().unwrap();
    assert!(pending_before.contains(&first.id));
    assert!(pending_before.contains(&second.id));

    let first_bundle = find_task_events_log(fx._root.path(), &first.id)
        .parent()
        .unwrap()
        .to_path_buf();
    std::fs::write(first_bundle.join("task.yaml"), ": invalid: [yaml").unwrap();

    let warnings = CapturedWarnings::default();
    let subscriber = tracing_subscriber::registry().with(warnings.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    fx.tick();

    let pending_after = stores.task_coordination().pending_search_repairs().unwrap();
    assert!(
        pending_after.contains(&first.id),
        "unreadable task stays pending: {pending_after:?}"
    );
    assert!(
        !pending_after.contains(&second.id),
        "later pending task is settled: {pending_after:?}"
    );
    assert!(
        index
            .substring_task_ids("repairedsecondbeacon")
            .unwrap()
            .contains(&second.id),
        "later pending task's new text is indexed"
    );
    let logged = warnings.0.lock().unwrap();
    assert!(
        logged.iter().any(|record| {
            record.task_id.as_deref() == Some(first.id.as_str())
                && record.message.contains("search repair")
        }),
        "unreadable task is reported: {:?}",
        logged
            .iter()
            .map(|r| (&r.task_id, &r.message))
            .collect::<Vec<_>>()
    );
}

#[test]
fn scheduled_search_repair_skips_a_held_shard_and_honors_deadline() {
    if run_isolated_test(
        "forge_hold_resume::scheduled_search_repair_skips_a_held_shard_and_honors_deadline",
    ) {
        return;
    }
    let fx = Fixture::new();
    let mut ids = Vec::new();
    while ids.len() < 2 {
        let candidate = task::add_task(
            &fx.runtime,
            TaskAddParams {
                title: format!("repair candidate {}", ids.len()),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        if ids.first().is_none_or(|first: &String| {
            blake3::hash(first.as_bytes()).as_bytes()[0]
                != blake3::hash(candidate.as_bytes()).as_bytes()[0]
        }) {
            ids.push(candidate);
        }
    }
    ids.sort();
    let stores = fx.runtime.stored().stores();
    for id in &ids {
        stores
            .task_coordination()
            .set_search_repair_pending(id, true)
            .unwrap();
    }
    let shard = blake3::hash(ids[0].as_bytes()).as_bytes()[0];
    let target = fx
        .runtime
        .base()
        .persistence()
        .semantic_db
        .parent()
        .unwrap()
        .join(".search-index-locks")
        .join(format!("shard-{shard:02x}"));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _lock = orbit_common::fs::io::hold_exclusive_file_lock_options(
            &target,
            "test shard",
            Default::default(),
        )
        .unwrap();
        ready_tx.send(()).unwrap();
        release_rx.recv().unwrap();
    });
    ready_rx.recv().unwrap();
    let started = std::time::Instant::now();
    task::repair_search_for_test(&fx.runtime, started + std::time::Duration::from_secs(2)).unwrap();
    let pending = stores.task_coordination().pending_search_repairs().unwrap();
    assert!(pending.contains(&ids[0]));
    assert!(!pending.contains(&ids[1]), "a free shard must still repair");
    let started = std::time::Instant::now();
    task::repair_search_for_test(&fx.runtime, started + std::time::Duration::from_millis(100))
        .unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .contains(&ids[0])
    );
    release_tx.send(()).unwrap();
    holder.join().unwrap();
}

#[test]
fn scheduled_search_repair_bounds_database_busy_by_deadline() {
    if run_isolated_test(
        "forge_hold_resume::scheduled_search_repair_bounds_database_busy_by_deadline",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "pending deadline".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let stores = fx.runtime.stored().stores();
    stores
        .task_coordination()
        .set_search_repair_pending(&task.id, true)
        .unwrap();
    let lock = rusqlite::Connection::open(&fx.runtime.base().persistence().semantic_db).unwrap();
    lock.execute(
        "DELETE FROM chunks WHERE source_kind = 'task' AND source_id = ?1",
        [&task.id],
    )
    .unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = std::time::Instant::now();
    let _ =
        task::repair_search_for_test(&fx.runtime, started + std::time::Duration::from_millis(150));
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    lock.execute_batch("ROLLBACK").unwrap();
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .contains(&task.id)
    );
}

#[test]
fn search_lock_does_not_block_reads_admissions_or_repeat_busy_timeout_in_repair() {
    if run_isolated_test(
        "forge_hold_resume::search_lock_does_not_block_reads_admissions_or_repeat_busy_timeout_in_repair",
    ) {
        return;
    }
    let fx = Fixture::new();
    isolate_native_clock_manager(&fx);
    let other = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "Unrelated task".into(),
            description: "unrelated readable text".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let pending_ids: Vec<String> = (0..3)
        .map(|i| {
            task::add_task(
                &fx.runtime,
                TaskAddParams {
                    title: format!("Pending {i}"),
                    description: format!("pendingbeacon{i}"),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
        })
        .collect();
    let stores = fx.runtime.stored().stores();
    let index = stores.lexical_index().unwrap().store().unwrap();
    let lock = rusqlite::Connection::open(&fx.runtime.base().persistence().semantic_db).unwrap();

    // Part 1: repair pass stops after one busy timeout instead of waiting once per task.
    // Remove stored chunks so each pending task actually needs a write to semantic.db.
    for id in &pending_ids {
        lock.execute(
            "DELETE FROM chunks WHERE source_kind = 'task' AND source_id = ?1",
            [id],
        )
        .unwrap();
        stores
            .task_coordination()
            .set_search_repair_pending(id, true)
            .unwrap();
    }
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let repair_started = std::time::Instant::now();
    fx.tick();
    let repair_elapsed = repair_started.elapsed();
    lock.execute_batch("ROLLBACK").unwrap();
    let busy_timeout = std::time::Duration::from_millis(u64::from(
        orbit_common::storage::sqlite::sqlite_busy_timeout_ms(),
    ));
    assert!(
        repair_elapsed < busy_timeout + std::time::Duration::from_secs(3),
        "repair pass waited {repair_elapsed:?} across {} pending tasks (busy timeout {busy_timeout:?})",
        pending_ids.len()
    );
    let still_pending = stores.task_coordination().pending_search_repairs().unwrap();
    for id in &pending_ids {
        assert!(
            still_pending.contains(id),
            "{id} stays pending while locked"
        );
    }

    // Part 2: creating a task while the index is held does not stall admission or unrelated reads.
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (create_at_index_tx, create_at_index_rx) = std::sync::mpsc::channel();
    let (create_proceed_tx, create_proceed_rx) = std::sync::mpsc::channel();
    let creator_runtime = fx.runtime.clone();
    let creator = std::thread::spawn(move || {
        task::with_search_index_write_checkpoint(
            move || {
                assert!(
                    !orbit_store::TaskCommitBoundary::in_boundary_section(),
                    "search index write must run outside task commit boundary"
                );
                create_at_index_tx.send(()).unwrap();
                create_proceed_rx
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap();
            },
            || {
                task::add_task(
                    &creator_runtime,
                    TaskAddParams {
                        title: "Blocked create".into(),
                        description: "blockedcreatebeacon".into(),
                        ..Default::default()
                    },
                )
                .unwrap()
            },
        )
    });
    create_at_index_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();

    let admission_started = std::time::Instant::now();
    stores
        .task_coordination()
        .commit_boundary()
        .with_admission(|| Ok(()))
        .unwrap();
    let admission_waited = admission_started.elapsed();

    let read_started = std::time::Instant::now();
    let read = task::get_task(fx.runtime.stored(), &other.id).unwrap();
    let read_waited = read_started.elapsed();
    assert_eq!(read.id, other.id);

    create_proceed_tx.send(()).unwrap();
    let created = creator.join().unwrap();
    lock.execute_batch("ROLLBACK").unwrap();

    assert!(
        admission_waited < std::time::Duration::from_secs(2),
        "admission waited {admission_waited:?} for index contention"
    );
    assert!(
        read_waited < std::time::Duration::from_secs(2),
        "unrelated task read waited {read_waited:?} for index contention"
    );

    // Part 3: after the lock clears, a later write leaves the newest text indexed.
    task::update_task_as_human(
        &fx.runtime,
        &created.id,
        task::TaskUpdateParams {
            description: Some("finalnewestcreatebeacon".into()),
            ..Default::default()
        },
        "test".into(),
    )
    .unwrap();
    fx.tick();
    assert!(
        index
            .substring_task_ids("finalnewestcreatebeacon")
            .unwrap()
            .contains(&created.id)
    );
    assert!(
        !index
            .substring_task_ids("blockedcreatebeacon")
            .unwrap()
            .contains(&created.id)
    );
    for id in &pending_ids {
        assert!(
            index
                .substring_task_ids(&format!(
                    "pendingbeacon{}",
                    pending_ids.iter().position(|p| p == id).unwrap()
                ))
                .unwrap()
                .contains(id)
        );
    }
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn normal_update_releases_task_and_partition_locks_before_search_index_and_clock_probe() {
    if run_isolated_test(
        "forge_hold_resume::normal_update_releases_task_and_partition_locks_before_search_index_and_clock_probe",
    ) {
        return;
    }
    let fx = Fixture::new();
    isolate_native_clock_manager(&fx);
    let stores = fx.runtime.stored().stores();
    // Open semantic.db first with a short busy timeout so SQLite contention
    // fails promptly after our deterministic lock-freedom checks complete.
    let index = orbit_common::storage::sqlite::with_sqlite_busy_timeout(500, || {
        stores.lexical_index().unwrap().store().unwrap().clone()
    });
    let target = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "Contended update target".into(),
            description: "initial target text".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let other = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "Unrelated task".into(),
            description: "unrelated readable text".into(),
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();
    let lock = rusqlite::Connection::open(&fx.runtime.base().persistence().semantic_db).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();

    let (index_entered_tx, index_entered_rx) = std::sync::mpsc::channel();
    let (index_proceed_tx, index_proceed_rx) = std::sync::mpsc::channel();
    let (probe_entered_tx, probe_entered_rx) = std::sync::mpsc::channel();
    let (probe_proceed_tx, probe_proceed_rx) = std::sync::mpsc::channel();

    let updater_runtime = fx.runtime.clone();
    let target_id = target.id.clone();
    let updater = std::thread::spawn(move || {
        task::with_search_index_write_checkpoint(
            move || {
                assert!(
                    !orbit_store::TaskCommitBoundary::in_boundary_section(),
                    "normal task update must release task commit boundary before search indexing"
                );
                index_entered_tx.send(()).unwrap();
                index_proceed_rx
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap();
            },
            move || {
                task::with_search_clock_probe_checkpoint(
                    move || {
                        assert!(
                            !orbit_store::TaskCommitBoundary::in_boundary_section(),
                            "clock-manager health probe must run outside task commit boundary"
                        );
                        probe_entered_tx.send(()).unwrap();
                        probe_proceed_rx
                            .recv_timeout(std::time::Duration::from_secs(10))
                            .unwrap();
                    },
                    || {
                        task::update_task_as_human(
                            &updater_runtime,
                            &target_id,
                            task::TaskUpdateParams {
                                description: Some("contendednormalupdatebeacon".into()),
                                ..Default::default()
                            },
                            "test".into(),
                        )
                        .unwrap()
                    },
                )
            },
        )
    });

    // Wait deterministically until the normal update has committed and reached
    // the semantic.db write, with semantic.db still write-locked.
    index_entered_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();

    // Unrelated same-partition exclusive admission, same-task write lock, and
    // reads must all complete while semantic.db remains write-locked.
    stores
        .task_coordination()
        .commit_boundary()
        .with_admission(|| Ok(()))
        .unwrap();
    stores
        .tasks()
        .with_task_write_lock(&target.id, &mut || Ok(()))
        .unwrap();
    assert_eq!(
        task::get_task(fx.runtime.stored(), &other.id).unwrap().id,
        other.id
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &target.id)
            .unwrap()
            .description,
        "contendednormalupdatebeacon"
    );

    // Let the index attempt hit SQLite busy timeout and proceed to the
    // clock-manager health probe while semantic.db stays write-locked.
    index_proceed_tx.send(()).unwrap();
    probe_entered_rx
        .recv_timeout(std::time::Duration::from_secs(15))
        .unwrap();

    // While paused at the clock-manager health probe, task and partition locks
    // must remain free and the durable repair mark must already be recorded.
    stores
        .task_coordination()
        .commit_boundary()
        .with_admission(|| Ok(()))
        .unwrap();
    stores
        .tasks()
        .with_task_write_lock(&target.id, &mut || Ok(()))
        .unwrap();
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .contains(&target.id),
        "durable repair mark must be recorded before the clock-manager probe"
    );

    probe_proceed_tx.send(()).unwrap();
    let updated = updater.join().unwrap();
    assert_eq!(updated.description, "contendednormalupdatebeacon");
    assert!(
        !index
            .substring_task_ids("contendednormalupdatebeacon")
            .unwrap()
            .contains(&target.id),
        "contended text is not yet in semantic.db while write-locked"
    );

    // A task transition whose implementation calls `task_records().update`
    // inside `with_task_write_locked` must also release its locks before
    // indexing.
    let (approve_index_tx, approve_index_rx) = std::sync::mpsc::channel();
    let (approve_proceed_tx, approve_proceed_rx) = std::sync::mpsc::channel();
    let approver_runtime = fx.runtime.clone();
    let approve_target_id = other.id.clone();
    let approver = std::thread::spawn(move || {
        task::with_search_index_write_checkpoint(
            move || {
                assert!(
                    !orbit_store::TaskCommitBoundary::in_boundary_section(),
                    "locked transition must release task commit boundary before search indexing"
                );
                approve_index_tx.send(()).unwrap();
                approve_proceed_rx
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap();
            },
            || {
                task::approve_task(
                    &approver_runtime,
                    &approve_target_id,
                    Some("approved during contention".into()),
                    Some("approvedundercontentionbeacon".into()),
                )
                .unwrap()
            },
        )
    });
    approve_index_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    stores
        .task_coordination()
        .commit_boundary()
        .with_admission(|| Ok(()))
        .unwrap();
    stores
        .tasks()
        .with_task_write_lock(&other.id, &mut || Ok(()))
        .unwrap();

    // Release semantic.db before letting the approval finish indexing, then
    // update `target` to newer text and verify repair publishes only the latest.
    lock.execute_batch("ROLLBACK").unwrap();
    approve_proceed_tx.send(()).unwrap();
    approver.join().unwrap();
    assert!(
        index
            .substring_task_ids("approvedundercontentionbeacon")
            .unwrap()
            .contains(&other.id),
        "deferred post-boundary indexing publishes the approved task comment"
    );

    // Keep the durable repair mark active across a newer contended write, then
    // verify the repair sweep publishes the latest text and settles the mark.
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    task::update_task_as_human(
        &fx.runtime,
        &target.id,
        task::TaskUpdateParams {
            description: Some("latestcontendedupdatebeacon".into()),
            ..Default::default()
        },
        "test".into(),
    )
    .unwrap();
    lock.execute_batch("ROLLBACK").unwrap();
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .contains(&target.id),
        "contended update retains a durable repair mark"
    );

    fx.tick();
    assert!(
        index
            .substring_task_ids("latestcontendedupdatebeacon")
            .unwrap()
            .contains(&target.id),
        "repair publishes the latest text after contention clears"
    );
    assert!(
        !index
            .substring_task_ids("contendednormalupdatebeacon")
            .unwrap()
            .contains(&target.id),
        "older contended text is replaced by the latest text"
    );
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .is_empty(),
        "repair marks settle after publishing"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn search_lock_warning_names_reindex_without_active_clock() {
    if run_isolated_test(
        "forge_hold_resume::search_lock_warning_names_reindex_without_active_clock",
    ) {
        return;
    }
    let fx = Fixture::new();
    isolate_native_clock_manager(&fx);

    let task = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "No-clock warning fixture".into(),
            description: "original text".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let lock = rusqlite::Connection::open(&fx.runtime.base().persistence().semantic_db).unwrap();
    let warnings = CapturedWarnings::default();
    let subscriber = tracing_subscriber::registry().with(warnings.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    task::update_task_as_human(
        &fx.runtime,
        &task.id,
        task::TaskUpdateParams {
            description: Some("noclockbeacon".into()),
            ..Default::default()
        },
        "test".into(),
    )
    .unwrap();
    lock.execute_batch("ROLLBACK").unwrap();

    let logged = warnings.0.lock().unwrap();
    assert!(
        logged.iter().any(|record| {
            record.task_id.as_deref() == Some(task.id.as_str())
                && record.message.contains("orbit search reindex")
                && !record.message.contains("catch up automatically")
        }),
        "expected reindex warning without active clock, got: {:?}",
        logged
            .iter()
            .map(|r| (&r.task_id, &r.message))
            .collect::<Vec<_>>()
    );
}

#[test]
fn the_clock_resumes_a_pr_open_graphql_quota_hold_once_after_reset_and_not_before() {
    if run_isolated_test(
        "forge_hold_resume::the_clock_resumes_a_pr_open_graphql_quota_hold_once_after_reset_and_not_before",
    ) {
        return;
    }
    let fx = Fixture::new();
    let held_at = Utc::now();
    let reset_epoch_seconds = u64::try_from(held_at.timestamp()).unwrap() + 1_800;
    let reset_at =
        DateTime::from_timestamp(i64::try_from(reset_epoch_seconds).unwrap(), 0).unwrap();

    let (task, held_run) = fx.held_pr_open_quota_delivery(
        Default::default(),
        Some(PrOpenGraphqlQuotaHold {
            reset_epoch_seconds,
            held_at,
            delivery_task_ids: Vec::new(),
        }),
        DeliveryRefusal::ForgeObservationUnavailable,
    );

    // Before the recorded reset: leave the run held.
    fx.tick_at(reset_at - Duration::seconds(1));
    assert_eq!(fx.retries(&held_run), 0, "must not resume before reset");
    assert_eq!(fx.status(&task), TaskStatus::InProgress);

    // At/after the recorded reset: resume once without an operator.
    fx.tick_at(reset_at);
    assert_eq!(fx.retries(&held_run), 1, "must resume after reset");
    let resumed = &fx.jobs.job_run_retries(&held_run, 1).unwrap()[0];
    assert_eq!(
        resumed.retry_source_run_id.as_deref(),
        Some(held_run.as_str())
    );
    let resumed_state = fx.jobs.read_run_state(&resumed.run_id).unwrap().unwrap();
    assert_eq!(
        resumed_state.pull_drain.pr_open_graphql_quota_hold, None,
        "resumed run must not inherit the source run's pr_open quota hold"
    );
    assert_eq!(fx.status(&task), TaskStatus::InProgress);

    // A later tick must not resume the source run a second time.
    fx.tick_at(reset_at + Duration::minutes(5));
    assert_eq!(fx.retries(&held_run), 1, "must resume at most once");
}

#[test]
fn split_delivery_task_survives_two_quota_windows_and_respects_takeover() {
    if run_isolated_test(
        "forge_hold_resume::split_delivery_task_survives_two_quota_windows_and_respects_takeover",
    ) {
        return;
    }
    let fx = Fixture::new();
    let held_at = Utc::now();
    let first_reset = held_at + Duration::minutes(30);
    let second_reset = held_at + Duration::minutes(60);
    let mut children = Vec::new();
    for _ in 0..2 {
        let mut input = serde_json::Map::new();
        let submitted = task::add_task(
            &fx.runtime,
            TaskAddParams {
                title: "Submitted task".into(),
                description: "Separate from delivery".into(),
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        input.insert("task_ids".into(), json!([submitted]));
        let (task, source) = fx.held_pr_open_quota_delivery(
            input,
            Some(PrOpenGraphqlQuotaHold {
                reset_epoch_seconds: u64::try_from(first_reset.timestamp()).unwrap(),
                held_at,
                delivery_task_ids: Vec::new(),
            }),
            DeliveryRefusal::ForgeObservationUnavailable,
        );
        children.push((task, source));
    }
    fx.tick_at(first_reset);
    let mut held_children = Vec::new();
    for (task, source) in children {
        assert_eq!(fx.retries(&source), 1);
        let child = fx.jobs.job_run_retries(&source, 1).unwrap()[0]
            .run_id
            .clone();
        let mut worker = Command::new("true").spawn().unwrap();
        worker.wait().unwrap();
        fx.jobs
            .mark_job_run_running(&child, Utc::now(), worker.id())
            .unwrap();
        let mut state = fx.jobs.read_run_state(&child).unwrap().unwrap();
        state.pull_drain.pr_open_graphql_quota_hold = Some(PrOpenGraphqlQuotaHold {
            reset_epoch_seconds: u64::try_from(second_reset.timestamp()).unwrap(),
            held_at: first_reset,
            delivery_task_ids: vec![task.clone()],
        });
        fx.jobs.write_run_state(&child, &state).unwrap();
        let now = Utc::now();
        fx.jobs
            .complete_job_run_step(
                &child,
                &JobRunStepParams {
                    lock_wait_ms: None,
                    step_index: 1,
                    target_type: JobTargetType::Activity,
                    target_id: "diagnostic".into(),
                    started_at: now,
                    finished_at: now,
                    duration_ms: Some(1),
                    exit_code: None,
                    agent_response_json: None,
                    state: JobRunState::Held,
                    error_code: Some(
                        DeliveryRefusal::ForgeObservationUnavailable
                            .error_code()
                            .into(),
                    ),
                    error_message: Some("held".into()),
                },
            )
            .unwrap();
        fx.jobs
            .finalize_job_run(&child, JobRunState::Held, now, None)
            .unwrap();
        held_children.push((task, child));
    }
    fx.admit_unrelated_run(&held_children[1].0);
    fx.tick_at(second_reset - Duration::seconds(1));
    assert_eq!(fx.retries(&held_children[0].1), 0);
    fx.tick_at(second_reset);
    assert_eq!(
        fx.retries(&held_children[0].1),
        1,
        "second hold resumes after reset"
    );
    assert_eq!(
        fx.retries(&held_children[1].1),
        0,
        "taken-over task stays excluded"
    );
    fx.tick_at(second_reset + Duration::minutes(1));
    assert_eq!(
        fx.retries(&held_children[0].1),
        1,
        "second hold resumes only once"
    );
}

#[test]
fn pr_open_graphql_quota_clock_resume_skips_claimed_source_repair_other_holds_and_moved_tasks() {
    if run_isolated_test(
        "forge_hold_resume::pr_open_graphql_quota_clock_resume_skips_claimed_source_repair_other_holds_and_moved_tasks",
    ) {
        return;
    }
    let fx = Fixture::new();
    let held_at = Utc::now() - Duration::hours(1);
    let reset_epoch_seconds =
        u64::try_from((Utc::now() - Duration::minutes(5)).timestamp()).unwrap();
    let after_reset = Utc::now();
    let make_hold = || PrOpenGraphqlQuotaHold {
        reset_epoch_seconds,
        held_at,
        delivery_task_ids: Vec::new(),
    };

    // Eligible local pr_open graphql quota hold (control case).
    let (_, eligible_run) = fx.held_pr_open_quota_delivery(
        Default::default(),
        Some(make_hold()),
        DeliveryRefusal::ForgeObservationUnavailable,
    );

    // Claimed run carrying claimed input flag.
    let mut claimed_input = serde_json::Map::new();
    claimed_input.insert("claimed".to_string(), json!(true));
    let (_, claimed_run) = fx.held_pr_open_quota_delivery(
        claimed_input,
        Some(make_hold()),
        DeliveryRefusal::ForgeObservationUnavailable,
    );

    // Explicit operator source-repair run.
    let mut source_repair_input = serde_json::Map::new();
    source_repair_input.insert(SOURCE_REPAIR_KEY.to_string(), json!({}));
    let (_, source_repair_run) = fx.held_pr_open_quota_delivery(
        source_repair_input,
        Some(make_hold()),
        DeliveryRefusal::ForgeObservationUnavailable,
    );

    // Other ForgeObservationUnavailable hold without the typed pr_open quota record.
    let (_, other_obs_run) = fx.held_pr_open_quota_delivery(
        Default::default(),
        None,
        DeliveryRefusal::ForgeObservationUnavailable,
    );

    // Another delivery refusal (MergeQuotaUnsent), even if a record were present.
    let (_, merge_quota_run) = fx.held_pr_open_quota_delivery(
        Default::default(),
        Some(make_hold()),
        DeliveryRefusal::MergeQuotaUnsent,
    );

    // Another delivery refusal (CheckEvidenceInconclusive).
    let (_, check_evidence_run) = fx.held_pr_open_quota_delivery(
        Default::default(),
        None,
        DeliveryRefusal::CheckEvidenceInconclusive,
    );

    // Held run whose task was already moved back to backlog by an operator.
    let (requeued_task, requeued_run) = fx.held_pr_open_quota_delivery(
        Default::default(),
        Some(make_hold()),
        DeliveryRefusal::ForgeObservationUnavailable,
    );
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &requeued_task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap();

    // Held run whose task was already taken over by an unrelated run.
    let (taken_task, taken_run) = fx.held_pr_open_quota_delivery(
        Default::default(),
        Some(make_hold()),
        DeliveryRefusal::ForgeObservationUnavailable,
    );
    fx.admit_unrelated_run(&taken_task);

    fx.tick_at(after_reset);

    assert_eq!(fx.retries(&eligible_run), 1, "eligible local hold resumes");
    assert_eq!(fx.retries(&claimed_run), 0, "claimed run is skipped");
    assert_eq!(
        fx.retries(&source_repair_run),
        0,
        "operator source-repair run is skipped"
    );
    assert_eq!(
        fx.retries(&other_obs_run),
        0,
        "other ForgeObservationUnavailable hold is skipped"
    );
    assert_eq!(
        fx.retries(&merge_quota_run),
        0,
        "MergeQuotaUnsent hold is skipped"
    );
    assert_eq!(
        fx.retries(&check_evidence_run),
        0,
        "CheckEvidenceInconclusive hold is skipped"
    );
    assert_eq!(
        fx.retries(&requeued_run),
        0,
        "hold whose task left in-progress is skipped"
    );
    assert_eq!(
        fx.retries(&taken_run),
        0,
        "hold whose task moved to an unrelated run is skipped"
    );
}

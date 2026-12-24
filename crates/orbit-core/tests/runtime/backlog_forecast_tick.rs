//! The owner's clock tick never computes the hourly backlog forecast. It
//! submits at most one detached `backlog_forecast_pipeline` run per pass, none
//! while one is live on the host, and none for a follower or under a shutdown
//! hold. A failing forecast is submitted again after an hour.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_core::app::routine::{DiscoveredWorkspaces, RoutineWorkspaceProvider};
use orbit_core::app::routine::{
    RoutineMachineIdentity, SweepContext, SweepOptions, run_sweep_pass,
};
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::host_signal::{FixedHostSignals, ScheduledShutdown};
use orbit_core::runtime::{JobRuns, Run};
use orbit_core::unit::backlog_forecast::{backlog_forecasts, record_backlog_forecast};
use orbit_engine::RunLifecycle;
use orbit_store::contract::{InvocationInsertParams, JobRunQuery, JobRunStepParams};
use orbit_types::task::TaskStatus;
use orbit_types::telemetry::{InvocationTrace, TokenUsage};
use orbit_types::workflow::{JobRun, JobRunState, JobTargetType};
use orbit_types::workspace::{Workspace, WorkspaceStatus};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tempfile::TempDir;

const JOB: &str = "backlog_forecast_pipeline";

const SHIPPED_JOB: &str = include_str!("../../assets/jobs/backlog_forecast_pipeline.yaml");

const SHIPPED_ACTIVITY: &str = include_str!("../../assets/activities/record_backlog_forecast.yaml");

/// Workspaces sharing one host store, each with open work, and substitute
/// workers that stay alive until released.
struct Host {
    root: TempDir,
    owners: Vec<(String, Run)>,
    followers: Vec<(String, Run)>,
}

impl Host {
    fn new(owners: &[&str], followers: &[&str]) -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("home/.orbit");
        let resources = global.join("resources");
        std::fs::create_dir_all(resources.join("activities")).unwrap();
        std::fs::create_dir_all(resources.join("jobs")).unwrap();
        std::fs::write(
            resources.join("activities/record_backlog_forecast.yaml"),
            SHIPPED_ACTIVITY,
        )
        .unwrap();
        std::fs::write(resources.join(format!("jobs/{JOB}.yaml")), SHIPPED_JOB).unwrap();
        let open = |name: &str| {
            let orbit = root.path().join(name).join(".orbit");
            std::fs::create_dir_all(&orbit).unwrap();
            let runtime = orbit_core::composition::from_roots(&global, &orbit).unwrap();
            task::add_task(
                &runtime,
                TaskAddParams {
                    title: "Pending delivery".into(),
                    status: Some(TaskStatus::Backlog),
                    context_files: vec!["file:pending.rs".into()],
                    ..Default::default()
                },
            )
            .unwrap();
            completed_delivery(&runtime);
            (name.to_string(), runtime)
        };
        let owners = owners.iter().map(|name| open(name)).collect();
        let followers = followers
            .iter()
            .map(|name| {
                let (name, runtime) = open(name);
                let runtime = orbit_core::runtime::with_coordination_write_owner(
                    runtime,
                    Some("hm_owner".into()),
                );
                (name, runtime)
            })
            .collect();
        crate::worker_fixture::install(&root.path().join("release"), "created");
        Self {
            root,
            owners,
            followers,
        }
    }

    fn global(&self) -> PathBuf {
        self.root.path().join("home/.orbit")
    }

    fn tick(&self, now: DateTime<Utc>) {
        self.tick_under(now, FixedHostSignals::none());
    }

    fn tick_under(&self, now: DateTime<Utc>, signals: FixedHostSignals) {
        let outcome = run_sweep_pass(
            orbit_core::composition::store_opener(),
            SweepContext {
                env: &orbit_common::EnvSnapshot::capture(),
                global_root: &self.global(),
                workspace_provider: self,
                host_signals: Arc::new(signals),
                now_utc: now,
            },
            SweepOptions::default(),
            RoutineMachineIdentity {
                machine_id: "forecast-machine".into(),
                machine_name: "forecast-host".into(),
            },
        )
        .expect("the tick runs");
        assert!(!outcome.lock_busy);
    }

    /// Every forecast run on the host's workspaces, read without reconciling.
    fn runs(&self) -> Vec<(usize, JobRun)> {
        self.owners
            .iter()
            .chain(&self.followers)
            .enumerate()
            .flat_map(|(at, (_, runtime))| {
                JobRuns::shared(
                    runtime.stored().sqlite_store().unwrap(),
                    runtime.base().workspace_id().unwrap(),
                )
                .list_job_runs_filtered(&JobRunQuery {
                    job_id: Some(JOB.to_string()),
                    include_steps: false,
                    ..JobRunQuery::default()
                })
                .unwrap()
                .into_iter()
                .map(move |run| (at, run))
            })
            .collect()
    }

    fn stored_forecasts(&self, at: usize) -> usize {
        backlog_forecasts(self.owners[at].1.stored(), 10)
            .unwrap()
            .len()
    }

    /// Let every substitute worker exit and wait until each is reaped.
    fn release_workers(&self) {
        std::fs::write(self.root.path().join("release"), "").unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(60);
        for (_, runtime) in &self.owners {
            let repo = &runtime.base().paths().repo_root;
            for (run_id, pid) in orbit_core::test_support::pipeline_workers_spawned(repo) {
                while !orbit_core::test_support::pipeline_worker_observer_completed(
                    repo, &run_id, pid,
                ) {
                    assert!(
                        Instant::now() < deadline,
                        "substitute worker for {run_id} was not reaped"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
    }
}

impl RoutineWorkspaceProvider for Host {
    fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        let entry = |(name, runtime): &(String, Run)| {
            let workspace = Workspace {
                id: runtime.base().workspace_id().unwrap(),
                name: name.clone(),
                retired_names: Vec::new(),
                owner_machine_id: None,
                git_remote: None,
                ship_mode: None,
                base_branch: "main".into(),
                status: WorkspaceStatus::Active,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            };
            (workspace, runtime.clone())
        };
        Ok(DiscoveredWorkspaces {
            entries: self.owners.iter().map(entry).collect(),
            replicas: self.followers.iter().map(entry).collect(),
            ..DiscoveredWorkspaces::default()
        })
    }
}

/// One done task with an hour of recorded agent work: the history without
/// which a forecast stores nothing.
fn completed_delivery(runtime: &Run) {
    let done = task::add_task(
        runtime,
        TaskAddParams {
            title: "Observed delivery".into(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    let finished = Utc::now();
    let run = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run(
            "task_pr_pipeline",
            1,
            finished,
            Some(json!({"task_id": done.id})),
            None,
        )
        .unwrap();
    let engine = orbit_core::test_support::EngineHost::new(runtime);
    engine
        .complete_job_run_step(
            &run.run_id,
            &JobRunStepParams {
                step_index: 0,
                target_type: JobTargetType::Activity,
                target_id: "agent_implement".into(),
                started_at: finished - Duration::hours(1),
                finished_at: finished,
                duration_ms: Some(3_600_000),
                exit_code: Some(0),
                agent_response_json: None,
                state: JobRunState::Success,
                lock_wait_ms: None,
                error_code: None,
                error_message: None,
            },
        )
        .unwrap();
    runtime
        .stored()
        .insert_invocation_trace_record(&InvocationInsertParams {
            agent_execution_id: None,
            job_run_id: run.run_id.clone(),
            activity_id: "agent_implement".into(),
            agent: "codex".into(),
            provider: None,
            account: None,
            model: Some("gpt-6.1-sol".into()),
            task_ids: vec![done.id],
            trace: InvocationTrace {
                duration_ms: 3_600_000,
                usage: TokenUsage {
                    input: 100,
                    ..Default::default()
                },
                ..Default::default()
            },
        })
        .unwrap();
    let jobs = JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    );
    jobs.mark_job_run_running(&run.run_id, finished, std::process::id())
        .unwrap();
    jobs.finalize_job_run(&run.run_id, JobRunState::Success, finished, Some(3_600_000))
        .unwrap();
}

fn a_pass_submits_one_run_for_several_due_workspaces_and_none_while_it_is_live() {
    let host = Host::new(&["first", "second", "third"], &[]);
    let now = Utc::now();

    host.tick(now);
    let runs = host.runs();
    assert_eq!(runs.len(), 1, "one run for three due workspaces: {runs:?}");
    let (at, run) = runs[0].clone();
    assert_eq!(
        (0..3).map(|at| host.stored_forecasts(at)).sum::<usize>(),
        0,
        "the pass computed a forecast"
    );

    host.tick(now + Duration::minutes(1));
    assert_eq!(host.runs().len(), 1, "a run is still live on the host");

    // The run computes and stores the forecast.
    let runtime = &host.owners[at].1;
    orbit_core::app::run::execute_pipeline_run_worker(runtime, &run.run_id).unwrap();
    assert_eq!(
        orbit_core::app::run::show_job_run(runtime, &run.run_id)
            .unwrap()
            .state,
        JobRunState::Success
    );
    assert_eq!(host.stored_forecasts(at), 1);
    // The store still refuses a second forecast for the same hour.
    let mut second = backlog_forecasts(runtime.stored(), 1).unwrap().remove(0);
    second.forecast_at += Duration::minutes(1);
    assert!(!record_backlog_forecast(runtime.stored(), second, Duration::minutes(60)).unwrap());

    // With the run over, the next due workspace gets its own.
    host.tick(now + Duration::minutes(2));
    let runs = host.runs();
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert_ne!(runs[0].0, runs[1].0, "{runs:?}");
    host.release_workers();
}

fn a_live_run_anywhere_on_the_host_holds_the_next_forecast() {
    let host = Host::new(&["due"], &[]);
    // A live run of a workspace this pass does not open, owned by this
    // process so it cannot read as orphaned.
    let elsewhere = JobRuns::shared(
        host.owners[0].1.stored().sqlite_store().unwrap(),
        "ws-elsewhere",
    );
    let live = elsewhere
        .insert_job_run(JOB, 1, Utc::now(), Some(json!({})), None)
        .unwrap();
    elsewhere
        .mark_job_run_running(&live.run_id, Utc::now(), std::process::id())
        .unwrap();

    host.tick(Utc::now());
    assert!(host.runs().is_empty(), "{:?}", host.runs());

    elsewhere
        .finalize_job_run(&live.run_id, JobRunState::Success, Utc::now(), Some(1))
        .unwrap();
    host.tick(Utc::now());
    assert_eq!(host.runs().len(), 1);
    host.release_workers();
}

fn a_failing_forecast_is_submitted_again_after_an_hour() {
    let host = Host::new(&["failing"], &[]);
    let now = Utc::now();
    host.tick(now);
    assert_eq!(host.runs().len(), 1);
    // The worker exits without storing anything.
    host.release_workers();

    host.tick(now + Duration::minutes(1));
    assert_eq!(host.runs().len(), 1, "retried in the next pass");
    assert_eq!(host.stored_forecasts(0), 0);

    host.tick(now + Duration::minutes(61));
    assert_eq!(host.runs().len(), 2, "not retried after an hour");
    host.release_workers();
}

fn a_follower_and_a_shutdown_hold_submit_none() {
    let follower = Host::new(&[], &["replica"]);
    follower.tick(Utc::now());
    assert!(follower.runs().is_empty(), "{:?}", follower.runs());

    let held = Host::new(&["held"], &[]);
    let now = Utc::now();
    held.tick_under(
        now,
        FixedHostSignals::scheduled(ScheduledShutdown {
            mode: "reboot".into(),
            scheduled_at: now + Duration::minutes(5),
            source: "fixture".into(),
        }),
    );
    assert!(held.runs().is_empty(), "{:?}", held.runs());
}

crate::scenario_table!(
    backlog_forecast_tick_scenarios,
    a_pass_submits_one_run_for_several_due_workspaces_and_none_while_it_is_live,
    a_live_run_anywhere_on_the_host_holds_the_next_forecast,
    a_failing_forecast_is_submitted_again_after_an_hour,
    a_follower_and_a_shutdown_hold_submit_none
);

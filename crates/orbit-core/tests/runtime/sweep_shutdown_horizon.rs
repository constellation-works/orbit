//! A scheduled host shutdown inside the 180-minute horizon holds the sweep
//! pass; one beyond it baselines and then fires routines and auto-tasks.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_core::app::routine::{
    DiscoveredWorkspaces, RoutineMachineIdentity, RoutineWorkspaceProvider, SweepContext,
    SweepOptions, run_sweep_pass,
};
use orbit_core::runtime::Run;
use orbit_core::runtime::host_signal::{FixedHostSignals, ScheduledShutdown};
use orbit_types::workspace::{Workspace, WorkspaceStatus};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

struct OneWorkspace(Run);

impl RoutineWorkspaceProvider for OneWorkspace {
    fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        let workspace = Workspace {
            id: self.0.base().workspace_id().expect("workspace id"),
            name: "horizon".into(),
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

/// Inside the fixed 180-minute horizon the tick skips every routine and
/// mints nothing. Past it, the first observation baselines and the next due
/// minute fires.
#[test]
fn a_shutdown_inside_the_hold_horizon_skips_the_sweep_and_one_beyond_it_fires() {
    if !crate::dispatch_admission::isolated(
        "sweep_shutdown_horizon::a_shutdown_inside_the_hold_horizon_skips_the_sweep_and_one_beyond_it_fires",
    ) {
        return;
    }
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let repo = root.path().join("repo");
    let orbit = repo.join(".orbit");
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(global.join("config.toml"), "").unwrap();
    let init = crate::git_test_support::command()
        .args(["init", "--initial-branch=main", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(init.success(), "git init");
    let runtime = orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::from_roots(&global, &orbit).unwrap(),
        Some("horizon-host".into()),
    );
    let resources = runtime.base().paths().global_dir.join("resources/jobs");
    std::fs::create_dir_all(&resources).unwrap();
    std::fs::write(
        resources.join("fixture_pipeline.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: fixture_pipeline\nspec:\n  state: enabled\n  steps: []\n",
    )
    .unwrap();
    let routines = runtime.base().shared_root().join("routines");
    std::fs::create_dir_all(&routines).unwrap();
    std::fs::write(
        routines.join("every-minute.yaml"),
        "schemaVersion: 1\nname: every-minute\nenabled: true\ntrigger:\n  cron: '* * * * *'\n  \
         missed_run: skip\ntarget: job:fixture_pipeline\npolicy:\n  overlap: allow\n  \
         timeout_minutes: 30\n",
    )
    .unwrap();
    let auto_tasks = runtime.base().paths().local_dir.join("auto_tasks");
    std::fs::create_dir_all(&auto_tasks).unwrap();
    std::fs::write(
        auto_tasks.join("every-minute-duty.yaml"),
        "schemaVersion: 1\nname: every-minute-duty\nenabled: true\nschedule:\n  every_minutes: 1\n\
         dedupe: always\ntemplate:\n  title: Fixture duty\n  description: A recurring fixture \
         duty.\n  acceptance_criteria:\n  - The duty is done.\n",
    )
    .unwrap();
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);

    let now = Utc::now();
    let tick = |shutdown_in: i64, at: DateTime<Utc>| {
        let shutdown = ScheduledShutdown {
            mode: "reboot".into(),
            scheduled_at: now + Duration::minutes(shutdown_in),
            source: "fixture".into(),
        };
        run_sweep_pass(
            orbit_core::composition::store_opener(),
            SweepContext {
                env: runtime.base().env(),
                global_root: &global,
                workspace_provider: &OneWorkspace(runtime.clone()),
                host_signals: Arc::new(FixedHostSignals::scheduled(shutdown)),
                now_utc: at,
            },
            SweepOptions::default(),
            RoutineMachineIdentity {
                machine_id: "horizon-host".into(),
                machine_name: "horizon-host".into(),
            },
        )
        .expect("tick")
    };

    let held = tick(180, now);
    assert!(
        held.reports.iter().any(|report| {
            report.routine == "every-minute"
                && report.action == "skipped"
                && report
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.starts_with("host_shutdown_scheduled"))
        }),
        "{:?}",
        held.reports
    );
    assert!(
        held.auto_task_reports.is_empty(),
        "{:?}",
        held.auto_task_reports
    );
    assert!(held.load_errors.is_empty(), "{:?}", held.load_errors);

    let baselined = tick(182, now);
    assert!(
        baselined
            .reports
            .iter()
            .any(|report| { report.routine == "every-minute" && report.action == "baselined" }),
        "the first observation past the horizon baselines: {:?}",
        baselined.reports
    );
    assert!(
        baselined
            .auto_task_reports
            .iter()
            .any(|report| report.name == "every-minute-duty" && report.action == "baselined"),
        "{:?}",
        baselined.auto_task_reports
    );

    let fired = tick(182, now + Duration::minutes(1));
    assert!(
        fired
            .reports
            .iter()
            .any(|report| { report.routine == "every-minute" && report.action == "fired" }),
        "the next due minute fires: {:?}",
        fired.reports
    );
    assert!(
        fired
            .auto_task_reports
            .iter()
            .any(|report| { report.name == "every-minute-duty" && report.action == "minted" }),
        "{:?}",
        fired.auto_task_reports
    );

    let repo_root = &runtime.base().paths().repo_root;
    let deadline = Instant::now() + std::time::Duration::from_secs(30);
    for (run_id, pid) in orbit_core::test_support::pipeline_workers_spawned(repo_root) {
        while !orbit_core::test_support::pipeline_worker_observer_completed(repo_root, &run_id, pid)
        {
            assert!(
                Instant::now() < deadline,
                "substitute worker for {run_id} was not reaped"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

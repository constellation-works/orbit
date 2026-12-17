//! A workspace that uses up the tick budget cannot renew it for later phases.

use orbit_types::workspace::{Workspace, WorkspaceStatus};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::OrbitError;
use crate::app::routine::RoutineMachineIdentity;
use crate::app::routine::loader::{DiscoveredWorkspaces, RoutineWorkspaceProvider};
use crate::app::routine::sweep::{SweepContext, SweepOptions, run_sweep_pass};
use crate::runtime::Run;

struct BlockedWorkspace(Vec<(Workspace, Run)>);

impl RoutineWorkspaceProvider for BlockedWorkspace {
    fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        unreachable!("tick discovery must receive the shared deadline")
    }

    fn discover_workspaces_until(
        &self,
        _: &Path,
        deadline: Instant,
    ) -> Result<DiscoveredWorkspaces, OrbitError> {
        // Fault injection: the first workspace's synchronous open returns
        // just after its budget, like a busy store yielding at its boundary.
        std::thread::sleep(
            deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(20),
        );
        Ok(DiscoveredWorkspaces {
            entries: self
                .0
                .iter()
                .map(|(workspace, runtime)| (workspace.clone(), runtime.clone()))
                .collect(),
            ..DiscoveredWorkspaces::default()
        })
    }
}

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
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        Ok(DiscoveredWorkspaces {
            entries: vec![(workspace, self.0.clone())],
            ..DiscoveredWorkspaces::default()
        })
    }
}

#[test]
fn blocked_workspace_finishes_then_the_tick_reports_all_deferred_workspaces() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &blocked_workspace_finishes_then_the_tick_reports_all_deferred_workspaces,
    )) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global");
    let mut workspaces = Vec::new();
    for name in ["blocked", "following"] {
        let orbit = root.path().join(name).join(".orbit");
        std::fs::create_dir_all(&orbit).unwrap();
        std::fs::create_dir_all(&global).unwrap();
        let runtime = crate::composition::from_roots(&global, &orbit).unwrap();
        let workspace = Workspace {
            id: runtime.base().workspace_id().unwrap(),
            name: name.into(),
            retired_names: Vec::new(),
            owner_machine_id: None,
            git_remote: None,
            ship_mode: None,
            base_branch: "main".into(),
            status: WorkspaceStatus::Active,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        workspaces.push((workspace, runtime));
    }
    let started = Instant::now();
    let outcome = run_sweep_pass(
        crate::composition::store_opener(),
        SweepContext {
            env: &orbit_common::Env::capture(),
            global_root: &global,
            workspace_provider: &BlockedWorkspace(workspaces),
            host_signals: Arc::new(crate::runtime::host_signal::FixedHostSignals::none()),
            now_utc: chrono::Utc::now(),
        },
        SweepOptions {
            deadline: Some(started + Duration::from_millis(100)),
            ..SweepOptions::default()
        },
        RoutineMachineIdentity {
            machine_id: "fixture".into(),
            machine_name: "fixture".into(),
        },
    )
    .unwrap();
    assert!(
        outcome.deadline_exceeded,
        "an exhausted tick must fail, even if no routine fired"
    );
    assert_eq!(outcome.skipped_workspaces, ["blocked", "following"]);
    assert_eq!(outcome.auto_task_reports.len(), 2);
    assert!(
        outcome
            .auto_task_reports
            .iter()
            .all(|row| row.action == "skipped" && row.reason.as_deref() == Some("tick_deadline"))
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "later work must not start a new deadline"
    );
}

/// Inside the fixed 180-minute horizon the tick skips every routine and
/// mints nothing. Past it, the first observation baselines and the next due
/// minute fires.
#[test]
fn a_shutdown_inside_the_hold_horizon_skips_the_sweep_and_one_beyond_it_fires() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_shutdown_inside_the_hold_horizon_skips_the_sweep_and_one_beyond_it_fires,
    )) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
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
    let runtime = crate::runtime::with_automation_machine_identity(
        crate::composition::from_roots(&global, &orbit).unwrap(),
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
    crate::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);

    let now = chrono::Utc::now();
    let tick = |shutdown_in: i64, at: chrono::DateTime<chrono::Utc>| {
        let shutdown = crate::runtime::host_signal::ScheduledShutdown {
            mode: "reboot".into(),
            scheduled_at: now + chrono::Duration::minutes(shutdown_in),
            source: "fixture".into(),
        };
        run_sweep_pass(
            crate::composition::store_opener(),
            SweepContext {
                env: runtime.base().env(),
                global_root: &global,
                workspace_provider: &OneWorkspace(runtime.clone()),
                host_signals: Arc::new(crate::runtime::host_signal::FixedHostSignals::scheduled(
                    shutdown,
                )),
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

    let fired = tick(182, now + chrono::Duration::minutes(1));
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
}

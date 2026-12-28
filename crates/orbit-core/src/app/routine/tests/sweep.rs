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
use crate::runtime::host_signal::FixedHostSignals;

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
            host_signals: Arc::new(FixedHostSignals::none()),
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

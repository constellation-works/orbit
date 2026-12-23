//! Every pass that ends by itself says where its time went.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::fs::io::create_private_dir_all;
use orbit_core::app::routine::{
    DiscoveredWorkspaces, RoutineMachineIdentity, RoutineWorkspaceProvider, SweepOptions,
    SweepOutcome,
};
use orbit_core::runtime::Run;
use orbit_types::workspace::{Workspace, WorkspaceStatus};
use std::path::Path;
use std::time::{Duration, Instant};

/// Two workspaces whose discovery returns `overrun` after the pass deadline,
/// or at once when there is none.
struct TwoWorkspaces {
    entries: Vec<(Workspace, Run)>,
    overrun: Option<Duration>,
}

impl RoutineWorkspaceProvider for TwoWorkspaces {
    fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        Ok(DiscoveredWorkspaces {
            entries: self.entries.clone(),
            ..DiscoveredWorkspaces::default()
        })
    }

    fn discover_workspaces_until(
        &self,
        global_root: &Path,
        deadline: Instant,
    ) -> Result<DiscoveredWorkspaces, OrbitError> {
        if let Some(overrun) = self.overrun {
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()) + overrun);
        }
        self.discover_workspaces(global_root)
    }
}

fn tick(overrun: Option<Duration>, budget: Duration) -> SweepOutcome {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("create isolated roots");
    let global = root.path().join("global");
    create_private_dir_all(&global).expect("create global root");
    let entries = ["first", "second"]
        .map(|name| {
            let orbit = root.path().join(name).join(".orbit");
            create_private_dir_all(&orbit).expect("create workspace root");
            let runtime =
                orbit_core::composition::from_roots(&global, &orbit).expect("build test runtime");
            let workspace = Workspace {
                id: runtime.base().workspace_id().expect("workspace id"),
                name: name.into(),
                retired_names: Vec::new(),
                owner_machine_id: None,
                git_remote: None,
                ship_mode: None,
                base_branch: "main".into(),
                status: WorkspaceStatus::Active,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            };
            (workspace, runtime)
        })
        .into();

    orbit_core::test_support::run_sweep_at(
        &global,
        SweepOptions {
            deadline: Some(Instant::now() + budget),
            ..SweepOptions::default()
        },
        RoutineMachineIdentity {
            machine_id: "fixture".into(),
            machine_name: "fixture".into(),
        },
        &TwoWorkspaces { entries, overrun },
        Utc::now(),
    )
    .expect("run sweep")
}

#[test]
fn a_pass_with_nothing_due_reports_its_steps_and_slowest_workspace() {
    let outcome = tick(None, Duration::from_secs(120));

    assert!(!outcome.deadline_exceeded);
    let timing = outcome.timing.expect("a finished pass is timed");
    assert_eq!(timing.deferred_workspaces, 0);
    assert!(timing.slowest_workspace.is_some(), "{timing:?}");
    assert!(timing.slowest_step.is_some(), "{timing:?}");
    assert!(!timing.steps.is_empty(), "{timing:?}");
    let line = timing.to_string();
    assert!(line.starts_with("clock tick timing: "), "{line}");
    assert!(line.contains("; 0 deferred; "), "{line}");
}

#[test]
fn a_pass_the_deadline_cuts_counts_the_deferred_workspaces() {
    let outcome = tick(Some(Duration::from_millis(150)), Duration::from_millis(100));

    assert!(outcome.deadline_exceeded);
    let timing = outcome.timing.expect("a cut pass is timed");
    assert_eq!(timing.deferred_workspaces, 2);
    assert!(timing.wall_ms >= 150, "{timing:?}");
    let slowest = timing.slowest_step.as_ref().expect("a slowest step");
    assert_eq!(
        (slowest.step, slowest.workspace.as_deref()),
        ("discovery", None)
    );
    let line = timing.to_string();
    assert!(line.contains("; 2 deferred; "), "{line}");
    assert!(line.contains("steps wall/cpu: discovery "), "{line}");
}

//! A scheduler pass keeps which workspaces it could not load, so a slot missed
//! meanwhile says so once the workspace is back [ORB-40840]. A pass that fails
//! in discovery still counts as one that started [ORB-40966].

use chrono::{DateTime, Duration, TimeZone, Utc};
use orbit_common::OrbitError;
use orbit_core::app::routine::{
    DiscoveredWorkspaces, RoutineLoadError, RoutineMachineIdentity, RoutineStore,
    RoutineWorkspaceProvider, SweepOptions, recent_fires,
};
use orbit_core::runtime::Run;
use orbit_types::workspace::{Workspace, WorkspaceStatus};
use std::cell::Cell;
use std::path::Path;

const CHILD: &str = "ORBIT_TEST_ROUTINE_MISSED_REASON_CHILD";

const NAME: &str = "every-ten";

/// What discovery does on the next pass.
#[derive(Clone, Copy, PartialEq)]
enum Discovery {
    Loads,
    WorkspaceFails,
    Fails,
}

struct SometimesBroken {
    runtime: Run,
    next: Cell<Discovery>,
}

impl RoutineWorkspaceProvider for SometimesBroken {
    fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        if self.next.get() == Discovery::Fails {
            return Err(OrbitError::Io("unreadable workspace registry".into()));
        }
        if self.next.get() == Discovery::WorkspaceFails {
            return Ok(DiscoveredWorkspaces {
                errors: vec![RoutineLoadError {
                    source_workspace: "horizon".into(),
                    path: None,
                    message: "failed to open workspace runtime: fixture".into(),
                }],
                ..DiscoveredWorkspaces::default()
            });
        }
        let workspace = Workspace {
            id: self.runtime.base().workspace_id()?,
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
            entries: vec![(workspace, self.runtime.clone())],
            ..DiscoveredWorkspaces::default()
        })
    }
}

/// A host with one ten-minute routine in one workspace.
struct Host {
    _root: tempfile::TempDir,
    global: std::path::PathBuf,
    provider: SometimesBroken,
}

impl Host {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let global = root.path().join("global");
        let orbit = root.path().join("repo").join(".orbit");
        let jobs = global.join("resources/jobs");
        std::fs::create_dir_all(&jobs).unwrap();
        std::fs::write(
            jobs.join("fixture_pipeline.yaml"),
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: fixture_pipeline\nspec:\n  state: enabled\n  steps: []\n",
        )
        .unwrap();
        std::fs::create_dir_all(orbit.join("routines")).unwrap();
        std::fs::write(
            orbit.join(format!("routines/{NAME}.yaml")),
            format!(
                "schemaVersion: 1\nname: {NAME}\nenabled: true\ntrigger:\n  cron: '*/10 * * * *'\n  \
                 missed_run: skip\ntarget: job:fixture_pipeline\npolicy:\n  overlap: allow\n  \
                 timeout_minutes: 30\n"
            ),
        )
        .unwrap();
        let provider = SometimesBroken {
            runtime: orbit_core::composition::from_roots(&global, &orbit).unwrap(),
            next: Cell::new(Discovery::Loads),
        };
        Self {
            _root: root,
            global,
            provider,
        }
    }

    /// One pass thirty seconds into minute `minute` after `00:00`.
    fn tick(&self, minute: i64) -> Result<(), OrbitError> {
        let start: DateTime<Utc> = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 30).unwrap();
        orbit_core::test_support::run_sweep_at(
            &self.global,
            SweepOptions::default(),
            RoutineMachineIdentity {
                machine_id: "fixture".into(),
                machine_name: "fixture".into(),
            },
            &self.provider,
            start + Duration::minutes(minute),
        )
        .map(|_| ())
    }

    /// Fire details, newest slot first.
    fn details(&self) -> Vec<String> {
        let env = orbit_common::EnvSnapshot::capture();
        let store = RoutineStore {
            env: &env,
            opener: orbit_core::app::workspace::store_opener(),
            global_root: &self.global,
        };
        recent_fires(store, NAME, 16)
            .unwrap()
            .into_iter()
            .map(|fire| fire.detail.unwrap_or_default())
            .collect()
    }
}

/// Whether the caller is the parent, having run `test` in an isolated child.
fn ran_in_child(test: &str) -> bool {
    if std::env::var(CHILD).as_deref() == Ok(test) {
        return false;
    }
    let home = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    orbit_common::test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .args(["--exact", test, "--nocapture"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env_remove("ORBIT_HOME")
        .env("TZ", "UTC")
        .env(CHILD, test)
        .current_dir(home.path());
    let output = orbit_common::test_env::run_child_test(&mut command, test, home.path());
    orbit_common::test_env::assert_child_test_passed(
        test,
        output.status,
        output.stdout,
        output.stderr,
    );
    true
}

#[test]
fn a_slot_missed_while_the_workspace_did_not_load_says_so() {
    if ran_in_child("routine_missed_reason::a_slot_missed_while_the_workspace_did_not_load_says_so")
    {
        return;
    }
    let host = Host::new();
    host.tick(0).expect("sweep pass");
    host.provider.next.set(Discovery::WorkspaceFails);
    (1..35).for_each(|minute| host.tick(minute).expect("sweep pass"));
    host.provider.next.set(Discovery::Loads);
    host.tick(35).expect("sweep pass");

    assert_eq!(
        host.details(),
        ["missed_run: skip (workspace not loaded)"; 3]
    );
}

#[test]
fn passes_that_failed_in_discovery_are_not_no_pass_at_all() {
    if ran_in_child("routine_missed_reason::passes_that_failed_in_discovery_are_not_no_pass_at_all")
    {
        return;
    }
    let host = Host::new();
    host.tick(0).expect("sweep pass");
    host.provider.next.set(Discovery::Fails);
    (1..35).for_each(|minute| {
        host.tick(minute).expect_err("discovery fails");
    });
    host.provider.next.set(Discovery::Loads);
    host.tick(35).expect("sweep pass");
    assert_eq!(host.details(), ["missed_run: skip (reason not known)"; 3]);

    // No pass at all from 00:35 to 01:05.
    host.tick(65).expect("sweep pass");
    let details = host.details();
    assert_eq!(details.len(), 6, "{details:?}");
    assert_eq!(details[..3], ["missed_run: skip (no pass in time)"; 3]);
}

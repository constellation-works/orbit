//! A scheduler pass keeps which workspaces it could not load, so a slot missed
//! meanwhile says so once the workspace is back [ORB-40840].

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

struct SometimesBroken {
    runtime: Run,
    broken: Cell<bool>,
}

impl RoutineWorkspaceProvider for SometimesBroken {
    fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        if self.broken.get() {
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

#[test]
fn a_slot_missed_while_the_workspace_did_not_load_says_so() {
    let test = "routine_missed_reason::a_slot_missed_while_the_workspace_did_not_load_says_so";
    if std::env::var(CHILD).as_deref() != Ok(test) {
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
        return;
    }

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
        broken: Cell::new(false),
    };
    let start: DateTime<Utc> = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 30).unwrap();
    let tick = |minute: i64| {
        orbit_core::test_support::run_sweep_at(
            &global,
            SweepOptions::default(),
            RoutineMachineIdentity {
                machine_id: "fixture".into(),
                machine_name: "fixture".into(),
            },
            &provider,
            start + Duration::minutes(minute),
        )
        .expect("sweep pass");
    };

    tick(0);
    provider.broken.set(true);
    (1..35).for_each(tick);
    provider.broken.set(false);
    tick(35);

    let env = orbit_common::Env::capture();
    let store = RoutineStore {
        env: &env,
        opener: orbit_core::app::workspace::store_opener(),
        global_root: &global,
    };
    let details: Vec<_> = recent_fires(store, NAME, 8)
        .unwrap()
        .into_iter()
        .map(|fire| fire.detail.unwrap_or_default())
        .collect();
    assert_eq!(details, ["missed_run: skip (workspace not loaded)"; 3]);
}

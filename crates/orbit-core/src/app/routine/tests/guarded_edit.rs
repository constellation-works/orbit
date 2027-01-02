//! Regression checks for the advisory lock serializing routine edits and sync.

use orbit_automation::routines::loader::{
    LoadedRoutine, ROUTINES_DIR, RoutineCatalogLookup, RoutineOrigin, RoutineSource,
    collect_routines,
};
use orbit_common::OrbitError;
use orbit_common::fs::io::{
    FileLockOptions, hold_exclusive_file_lock_options, try_with_exclusive_file_lock,
};
use orbit_common::protocol::yaml::parse_routine_yaml;
use orbit_types::workflow::RoutineTrigger;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use crate::app::routine::RoutineSeedIdentity;
use crate::app::routine::edit_contract::RoutineEditOutcome;
use crate::app::routine::guarded_edit::{EditHookGuard, EditHookPoint};
use crate::app::routine::status::set_routine_enabled;
use crate::app::routine::trigger_edit::set_routine_trigger;
use crate::app::workspace::{
    reconcile_workspace_managed_artifacts, seed_absent_workspace_managed_artifacts,
};
use crate::unit::managed_asset::routines_lock_target;

fn write_sample_routine(root: &Path) -> (PathBuf, LoadedRoutine) {
    let orbit_dir = root.join(".orbit");
    let routines_dir = orbit_dir.join(ROUTINES_DIR);
    std::fs::create_dir_all(&routines_dir).expect("create routines dir");
    let path = routines_dir.join("sample.yaml");
    let raw = "\
schemaVersion: 1
name: sample-routine
description: test routine
enabled: false
trigger:
  cron: \"0 1 * * *\"
  missed_run: skip
target: job:sample_job
policy:
  timeout_minutes: 10
  overlap: forbid
";
    std::fs::write(&path, raw).expect("write sample routine");
    let definition = parse_routine_yaml(raw).expect("parse sample routine");
    let loaded = LoadedRoutine {
        definition,
        origin: RoutineOrigin::Workspace,
        source_workspace: "ws".to_string(),
        source_orbit_dir: orbit_dir.clone(),
        path,
    };
    (orbit_dir, loaded)
}

#[test]
fn toggle_and_trigger_edit_serialize_under_lock_and_both_survive() {
    let root = tempfile::tempdir().expect("tempdir");
    let (orbit_dir, loaded) = write_sample_routine(root.path());
    let old_trigger = loaded.definition.trigger.clone();
    let mut new_trigger: RoutineTrigger = old_trigger.clone();
    new_trigger.cron = "0 2 * * *".to_string();

    let (toggle_read_tx, toggle_read_rx) = mpsc::channel();
    let (trigger_contended_tx, trigger_contended_rx) = mpsc::channel();
    let toggle_routine = loaded.clone();
    let trigger_routine = loaded.clone();
    let expected_trigger = new_trigger.clone();
    let probe_orbit_dir = orbit_dir.clone();

    let (toggle_result, trigger_result) = std::thread::scope(|scope| {
        let toggle = scope.spawn(move || {
            let _hook = EditHookGuard::install(move |point| {
                if point == EditHookPoint::AfterRead {
                    toggle_read_tx.send(()).expect("signal after read");
                    trigger_contended_rx
                        .recv_timeout(Duration::from_secs(10))
                        .expect("trigger thread observed lock contention");
                }
            });
            set_routine_enabled(&toggle_routine, false, true)
        });

        let trigger = scope.spawn(move || {
            toggle_read_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("toggle thread read definition under lock");
            let lock_target = routines_lock_target(&probe_orbit_dir);
            let probe =
                try_with_exclusive_file_lock(&lock_target, "routines", || Ok::<_, OrbitError>(()))
                    .expect("probe routines lock");
            assert!(
                probe.is_none(),
                "guarded_routine_edit must hold the routines lock between read and write"
            );
            trigger_contended_tx
                .send(())
                .expect("release toggle thread to finish writing");
            set_routine_trigger(&trigger_routine, &old_trigger, new_trigger)
        });

        (
            toggle.join().expect("toggle thread"),
            trigger.join().expect("trigger thread"),
        )
    });

    assert_eq!(
        toggle_result.expect("toggle io").expect("toggle accepted"),
        RoutineEditOutcome { changed: true }
    );
    assert_eq!(
        trigger_result
            .expect("trigger io")
            .expect("trigger accepted"),
        RoutineEditOutcome { changed: true }
    );

    let final_raw = std::fs::read_to_string(&loaded.path).expect("read final routine");
    let final_def = parse_routine_yaml(&final_raw).expect("parse final routine");
    assert!(final_def.enabled, "toggle change must survive");
    assert_eq!(
        final_def.trigger, expected_trigger,
        "trigger edit must survive"
    );
    assert!(
        orbit_dir.join(".routines.lock").is_file(),
        "lock file sits beside the routines directory"
    );
    assert!(
        !orbit_dir.join(ROUTINES_DIR).join(".routines.lock").exists(),
        "lock file must not live inside the routines directory"
    );

    let collection = collect_routines(
        &[RoutineSource {
            workspace: "ws".to_string(),
            orbit_dir,
        }],
        &|_, _| RoutineCatalogLookup {
            resolves: true,
            error: None,
        },
    );
    assert!(
        collection.errors.is_empty(),
        "lock file must not produce routine load errors: {:?}",
        collection.errors
    );
    assert_eq!(collection.routines.len(), 1);
}

#[test]
fn sync_check_takes_no_lock_and_writing_modes_use_shared_lock() {
    let root = tempfile::tempdir().expect("tempdir");
    let global = root.path().join("global");
    let workspace = root.path().join("workspace");
    let identity = RoutineSeedIdentity::new("ws", "hm_test", "main").expect("build seed identity");
    let lock_file = workspace.join(".routines.lock");

    // Check mode on a fresh workspace must not create the lock file.
    reconcile_workspace_managed_artifacts(&global, &workspace, Some(&identity), "main", true)
        .expect("check mode succeeds");
    assert!(
        !lock_file.exists(),
        "check mode must not create the routines lock file"
    );

    // Check mode must not block when another thread holds the lock.
    let lock_target = routines_lock_target(&workspace);
    let (locked_tx, locked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _lock =
            hold_exclusive_file_lock_options(&lock_target, "routines", FileLockOptions::default())
                .expect("hold routines lock");
        locked_tx.send(()).expect("signal lock held");
        release_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("release lock holder");
    });
    locked_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("holder acquired lock");
    reconcile_workspace_managed_artifacts(&global, &workspace, Some(&identity), "main", true)
        .expect("check mode must not acquire the held routines lock");
    release_tx.send(()).expect("release holder");
    holder.join().expect("holder thread");

    // CreateAbsent mode must acquire the shared lock.
    let created_ws = root.path().join("created-ws");
    seed_absent_workspace_managed_artifacts(&global, &created_ws, &identity, "main")
        .expect("create-absent sync succeeds");
    assert!(
        created_ws.join(".routines.lock").is_file(),
        "create-absent mode must use the shared routines lock"
    );
    assert!(
        !created_ws
            .join(ROUTINES_DIR)
            .join(".routines.lock")
            .exists(),
        "lock file must stay outside the routines directory"
    );

    // Apply mode must acquire the shared lock.
    let apply_ws = root.path().join("apply-ws");
    reconcile_workspace_managed_artifacts(&global, &apply_ws, Some(&identity), "main", false)
        .expect("apply sync succeeds");
    assert!(
        apply_ws.join(".routines.lock").is_file(),
        "apply mode must use the shared routines lock"
    );
    assert!(
        !apply_ws.join(ROUTINES_DIR).join(".routines.lock").exists(),
        "lock file must stay outside the routines directory"
    );
}

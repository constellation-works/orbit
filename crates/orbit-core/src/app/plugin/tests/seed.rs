//! A plugin auto-task whose seeded `<ns>-<name>` equals a shipped default is
//! refused, with or without `--force`; any other name seeds as before.

use orbit_automation::routines::loader::{LoadedRoutine, ROUTINES_DIR, RoutineOrigin};
use orbit_common::OrbitError;
use orbit_common::fs::io::{
    FileLockOptions, hold_exclusive_file_lock_options, try_with_exclusive_file_lock,
};
use orbit_common::protocol::yaml::parse_routine_yaml;
use orbit_tools::plugin::load_plugin_dir;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use super::definition_fixture::DefinitionPlugin;
use crate::app::plugin::seed::{
    PluginSeedAction, SeedHookGuard, SeedHookPoint, seed_plugin_definitions,
};
use crate::app::routine::{RoutineEditOutcome, set_routine_enabled};
use crate::runtime::plugin::definitions::{load_plugin_definitions, shipped_job_names};
use crate::unit::managed_asset::routines_lock_target;

/// `code` + `review` seeds as `code-review`, a shipped default: seeding must
/// refuse it before writing anything, so `--force` cannot overwrite the
/// default and inherit its settings.
#[test]
fn plugin_auto_task_colliding_with_shipped_default_is_refused() {
    if !super::fixture::enter_isolated_child(
        module_path!(),
        "plugin_auto_task_colliding_with_shipped_default_is_refused",
    ) {
        return;
    }

    let fixture = super::fixture::PluginFixture::new();
    let mut colliding = DefinitionPlugin::new("code");
    colliding.auto_task = "review";
    let source = colliding.write(&fixture);
    let plugin = load_plugin_dir(&source).expect("load colliding plugin");
    let definitions =
        load_plugin_definitions(&plugin, &shipped_job_names()).unwrap_or_else(|message| {
            panic!("colliding plugin definitions must load: {message}");
        });

    for force in [false, true] {
        let routines_orbit_dir = tempfile::tempdir().expect("routines orbit dir");
        let auto_tasks_dir = tempfile::tempdir().expect("auto-tasks dir");
        let error = seed_plugin_definitions(
            &plugin,
            &definitions,
            routines_orbit_dir.path(),
            auto_tasks_dir.path(),
            force,
        )
        .expect_err("a plugin auto-task colliding with a shipped default must be refused");
        assert!(
            matches!(error, OrbitError::InvalidInput(_)),
            "a shipped-default collision must be a typed invalid input, got: {error}"
        );
        let message = error.to_string();
        assert!(
            message.contains("code-review"),
            "the refusal must name the colliding seeded name, got: {message}"
        );
        assert!(
            message.contains("shipped default"),
            "the refusal must name the shipped-default collision, got: {message}"
        );
        assert!(
            std::fs::read_dir(routines_orbit_dir.path())
                .expect("read routines orbit dir")
                .next()
                .is_none(),
            "a refused auto-task must not leave a seeded routine behind (force={force})"
        );
        assert!(
            std::fs::read_dir(auto_tasks_dir.path())
                .expect("read auto-tasks dir")
                .next()
                .is_none(),
            "a refused auto-task must not leave a seeded file behind (force={force})"
        );
    }
}

/// A name outside the shipped catalog still seeds, then reports unchanged on
/// a second pass.
#[test]
fn non_colliding_plugin_auto_task_seeds_as_before() {
    if !super::fixture::enter_isolated_child(
        module_path!(),
        "non_colliding_plugin_auto_task_seeds_as_before",
    ) {
        return;
    }

    let fixture = super::fixture::PluginFixture::new();
    let source = DefinitionPlugin::new("graph").write(&fixture);
    let plugin = load_plugin_dir(&source).expect("load plugin");
    let definitions =
        load_plugin_definitions(&plugin, &shipped_job_names()).unwrap_or_else(|message| {
            panic!("plugin definitions must load: {message}");
        });

    let routines_orbit_dir = tempfile::tempdir().expect("routines orbit dir");
    let auto_tasks_dir = tempfile::tempdir().expect("auto-tasks dir");
    let outcomes = seed_plugin_definitions(
        &plugin,
        &definitions,
        routines_orbit_dir.path(),
        auto_tasks_dir.path(),
        false,
    )
    .expect("a non-colliding plugin auto-task must seed");
    assert_eq!(
        outcomes.len(),
        2,
        "the fixture seeds one routine and one auto-task: {outcomes:?}"
    );
    assert!(
        outcomes
            .iter()
            .any(|outcome| outcome.name == "graph-reindex"
                && outcome.action == PluginSeedAction::Created),
        "the non-colliding auto-task must be created: {outcomes:?}"
    );
    assert!(
        auto_tasks_dir.path().join("graph-reindex.yaml").exists(),
        "the seeded auto-task file must exist"
    );

    let reseed = seed_plugin_definitions(
        &plugin,
        &definitions,
        routines_orbit_dir.path(),
        auto_tasks_dir.path(),
        false,
    )
    .expect("reseeding unchanged definitions must succeed");
    assert!(
        reseed
            .iter()
            .all(|outcome| outcome.action == PluginSeedAction::Unchanged),
        "reseeding unchanged definitions must report unchanged: {reseed:?}"
    );
}

/// Plugin routine seeding and routine toggles share the workspace's advisory
/// routines lock, so neither ordering silently replaces a toggle with the
/// plugin's `enabled: false` text.
#[test]
fn plugin_routine_seeding_serializes_with_overlapping_toggle() {
    if !super::fixture::enter_isolated_child(
        module_path!(),
        "plugin_routine_seeding_serializes_with_overlapping_toggle",
    ) {
        return;
    }

    let fixture = super::fixture::PluginFixture::new();
    let load_version = |version: &str| {
        let mut def = DefinitionPlugin::new("graph");
        def.version = version;
        let source = def.write(&fixture);
        let plugin = load_plugin_dir(&source).expect("load plugin");
        let definitions =
            load_plugin_definitions(&plugin, &shipped_job_names()).unwrap_or_else(|message| {
                panic!("plugin definitions must load: {message}");
            });
        (plugin, definitions)
    };

    let root = tempfile::tempdir().expect("tempdir");
    let orbit_dir = root.path().join(".orbit");
    let auto_tasks_dir = root.path().join("auto_tasks");
    std::fs::create_dir_all(&orbit_dir).expect("create orbit dir");

    let (plugin_v1, defs_v1) = load_version("1.0.0");
    let initial = seed_plugin_definitions(&plugin_v1, &defs_v1, &orbit_dir, &auto_tasks_dir, false)
        .expect("seed v1");
    assert!(
        initial.iter().any(|outcome| outcome.name == "graph-refresh"
            && outcome.action == PluginSeedAction::Created),
        "v1 routine must be created: {initial:?}"
    );

    let routine_path = orbit_dir.join(ROUTINES_DIR).join("graph-refresh.yaml");
    let raw_v1 = std::fs::read_to_string(&routine_path).expect("read v1 routine");
    let loaded = LoadedRoutine {
        definition: parse_routine_yaml(&raw_v1).expect("parse v1 routine"),
        origin: RoutineOrigin::Workspace,
        source_workspace: "ws".to_string(),
        source_orbit_dir: orbit_dir.clone(),
        path: routine_path.clone(),
    };

    // Case 1: seeding holds the lock first and pauses right after reading the
    // existing routine. The overlapping toggle must wait until seeding writes
    // v2 and releases the lock, then apply `enabled: true` on top of v2.
    let (plugin_v2, defs_v2) = load_version("2.0.0");
    let (read_tx, read_rx) = mpsc::sync_channel(1);
    let (resume_tx, resume_rx) = mpsc::sync_channel(1);
    let (toggle_done_tx, toggle_done_rx) = mpsc::sync_channel(1);
    let lock_target = routines_lock_target(&orbit_dir);

    let seed_outcomes = std::thread::scope(|scope| {
        let seed_orbit_dir = orbit_dir.clone();
        let seed_auto_tasks_dir = auto_tasks_dir.clone();
        let plugin_v2 = &plugin_v2;
        let defs_v2 = &defs_v2;
        let seed = scope.spawn(move || {
            let _hook = SeedHookGuard::install(move |point| {
                if point == SeedHookPoint::AfterRead {
                    read_tx.send(()).expect("signal after routine read");
                    resume_rx
                        .recv_timeout(Duration::from_secs(10))
                        .expect("release paused seeding");
                }
            });
            seed_plugin_definitions(
                plugin_v2,
                defs_v2,
                &seed_orbit_dir,
                &seed_auto_tasks_dir,
                false,
            )
        });

        read_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("seeding paused after reading routine");
        let probe =
            try_with_exclusive_file_lock(&lock_target, "routines", || Ok::<_, OrbitError>(()))
                .expect("probe routines lock");
        assert!(
            probe.is_none(),
            "plugin seeding must hold the routines lock between reading and writing"
        );

        let toggle_routine = loaded.clone();
        let toggle = scope.spawn(move || {
            let result = set_routine_enabled(&toggle_routine, false, true);
            toggle_done_tx.send(result).expect("toggle result");
        });
        assert!(
            matches!(
                toggle_done_rx.recv_timeout(Duration::from_millis(250)),
                Err(RecvTimeoutError::Timeout)
            ),
            "routine toggle must wait for plugin seeding to release the routines lock"
        );

        resume_tx.send(()).expect("resume seeding");
        let outcomes = seed
            .join()
            .expect("seed thread")
            .expect("v2 seeding succeeds");
        let toggle_result = toggle_done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("toggle completes after seeding releases lock");
        toggle.join().expect("toggle thread");

        assert_eq!(
            toggle_result.expect("toggle io").expect("toggle accepted"),
            RoutineEditOutcome { changed: true }
        );
        outcomes
    });

    assert!(
        seed_outcomes
            .iter()
            .any(|outcome| outcome.name == "graph-refresh"
                && outcome.action == PluginSeedAction::Refreshed),
        "v2 seeding must refresh the unmodified v1 routine: {seed_outcomes:?}"
    );
    let after_case_1 = std::fs::read_to_string(&routine_path).expect("read routine after case 1");
    assert!(
        after_case_1.contains("@2.0.0"),
        "v2 text must be present after refresh: {after_case_1}"
    );
    assert!(
        parse_routine_yaml(&after_case_1)
            .expect("parse routine after case 1")
            .enabled,
        "toggle's enabled=true must survive overlapping v2 seeding"
    );

    // Case 2: toggle holds the lock first (exercising re-entrancy on the
    // lock-holding thread) on a fresh v1 seed. Overlapping v2 seeding must
    // wait, then see the toggled `enabled: true` bytes and preserve them as
    // `Customised`.
    let case2_orbit_dir = root.path().join("case2/.orbit");
    let case2_auto_tasks_dir = root.path().join("case2/auto_tasks");
    std::fs::create_dir_all(&case2_orbit_dir).expect("create case2 orbit dir");
    seed_plugin_definitions(
        &plugin_v1,
        &defs_v1,
        &case2_orbit_dir,
        &case2_auto_tasks_dir,
        false,
    )
    .expect("seed case2 v1");
    let case2_routine_path = case2_orbit_dir
        .join(ROUTINES_DIR)
        .join("graph-refresh.yaml");
    let case2_raw_v1 = std::fs::read_to_string(&case2_routine_path).expect("read case2 v1 routine");
    let case2_loaded = LoadedRoutine {
        definition: parse_routine_yaml(&case2_raw_v1).expect("parse case2 v1 routine"),
        origin: RoutineOrigin::Workspace,
        source_workspace: "ws".to_string(),
        source_orbit_dir: case2_orbit_dir.clone(),
        path: case2_routine_path.clone(),
    };
    let case2_lock_target = routines_lock_target(&case2_orbit_dir);
    let (seed_done_tx, seed_done_rx) = mpsc::sync_channel(1);
    let seed_outcomes = std::thread::scope(|scope| {
        let lock = hold_exclusive_file_lock_options(
            &case2_lock_target,
            "routines",
            FileLockOptions::default(),
        )
        .expect("hold routines lock");
        let seed_orbit_dir = case2_orbit_dir.clone();
        let seed_auto_tasks_dir = case2_auto_tasks_dir.clone();
        let plugin_v2 = &plugin_v2;
        let defs_v2 = &defs_v2;
        let seed = scope.spawn(move || {
            let result = seed_plugin_definitions(
                plugin_v2,
                defs_v2,
                &seed_orbit_dir,
                &seed_auto_tasks_dir,
                false,
            );
            seed_done_tx.send(result).expect("v2 seed result");
        });
        assert!(
            matches!(
                seed_done_rx.recv_timeout(Duration::from_millis(250)),
                Err(RecvTimeoutError::Timeout)
            ),
            "plugin seeding must wait while a routine edit holds the routines lock"
        );

        let toggle_result = set_routine_enabled(&case2_loaded, false, true);
        assert_eq!(
            toggle_result.expect("toggle io").expect("toggle accepted"),
            RoutineEditOutcome { changed: true },
            "toggle must re-enter the held routines lock on the same thread"
        );
        drop(lock);

        let outcomes = seed_done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("v2 seeding completes after lock release")
            .expect("v2 seeding succeeds");
        seed.join().expect("seed thread");
        outcomes
    });

    assert!(
        seed_outcomes
            .iter()
            .any(|outcome| outcome.name == "graph-refresh"
                && outcome.action == PluginSeedAction::Customised),
        "v2 seeding must preserve the toggled routine as customised: {seed_outcomes:?}"
    );
    let after_case_2 =
        std::fs::read_to_string(&case2_routine_path).expect("read routine after case 2");
    assert!(
        after_case_2.contains("@1.0.0") && !after_case_2.contains("@2.0.0"),
        "v2 must not overwrite the toggled v1 routine: {after_case_2}"
    );
    assert!(
        parse_routine_yaml(&after_case_2)
            .expect("parse routine after case 2")
            .enabled,
        "toggle's enabled=true must remain preserved"
    );
    assert!(
        case2_orbit_dir.join(".routines.lock").is_file(),
        "routines lock file sits beside the routines directory"
    );
    assert!(
        !case2_orbit_dir
            .join(ROUTINES_DIR)
            .join(".routines.lock")
            .exists(),
        "routines lock file must stay outside the routines directory"
    );
}

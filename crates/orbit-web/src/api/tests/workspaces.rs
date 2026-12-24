use chrono::Utc;
use orbit_core::Core;
use orbit_core::app::audit::ActorIdentity;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::test_support::{FixtureRuntime, fixture_runtime};
use orbit_types::task::TaskStatus;
use orbit_types::workspace::{Workspace, WorkspaceCheckout, WorkspaceRegistry, WorkspaceStatus};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use super::test_support::{assert_isolated_child, enter_isolated_child};
use crate::state::{DashboardState, RegistrySource};

/// How long either side of the rebind handshake waits for the other before the
/// test fails with a diagnostic instead of parking [STD-03 §R17].
const RACE_DEADLINE: Duration = Duration::from_secs(60);

/// What the racing old-binding build reports to the test thread.
enum RaceEvent {
    /// The build finished and is parked just before publication.
    Parked,
    /// The build ended: its runtime, or why it failed or panicked.
    Finished(Result<Arc<Core>, String>),
}

/// Releases the parked racer when dropped, so a failure on the test thread
/// (a panic while rebinding) frees it instead of leaving the scope to join a
/// thread that waits for a release that never comes.
struct ReleaseRacer(Option<mpsc::SyncSender<()>>);

impl ReleaseRacer {
    fn release(&mut self) {
        if let Some(release) = self.0.take() {
            // The racer may already have given up at its own deadline.
            let _ = release.send(());
        }
    }
}

impl Drop for ReleaseRacer {
    fn drop(&mut self) {
        self.release();
    }
}

/// Create an on-disk workspace under `base/<name>`, seed one in-progress task,
/// and return `(orbit_dir, repo_root)`. The workspace persists after the
/// runtime is dropped, so global mode can reopen it via `from_roots`.
fn seed_workspace(global_root: &Path, base: &Path, name: &str) -> (PathBuf, PathBuf) {
    assert_isolated_child();
    let repo_root = base.join(name);
    let orbit_dir = repo_root.join(".orbit");
    std::fs::create_dir_all(&orbit_dir).expect("create .orbit");
    std::fs::write(orbit_dir.join("config.toml"), "").expect("write config");
    std::fs::write(
        orbit_dir.join("config.yaml"),
        format!("schema_version: 1\nworkspace_id: ws_{name}\n"),
    )
    .expect("write workspace identity");
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(global_root, &orbit_dir).expect("build runtime"),
        ActorIdentity::human("human"),
    );
    task::add_task(
        &runtime,
        TaskAddParams {
            title: format!("{name} task"),
            description: "seed".to_string(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .expect("add task");
    (orbit_dir, repo_root)
}

/// Write a registry file at `<global_root>/workspaces.json` binding each
/// `(id, repo_root)` as an active, owner-role workspace.
fn write_registry(global_root: &Path, workspaces: &[(&str, &Path)]) {
    let workspaces: Vec<_> = workspaces
        .iter()
        .map(|(id, repo_root)| (*id, *repo_root, None))
        .collect();
    write_registry_with_ship_modes(global_root, &workspaces);
}

fn write_registry_with_ship_modes(global_root: &Path, workspaces: &[(&str, &Path, Option<&str>)]) {
    let now = Utc::now();
    let mut registry = WorkspaceRegistry::default();
    for (id, repo_root, ship_mode) in workspaces {
        registry.workspaces.push(Workspace {
            id: (*id).to_string(),
            name: (*id).to_string(),
            retired_names: Vec::new(),
            owner_machine_id: None,
            git_remote: None,
            ship_mode: ship_mode.map(str::to_string),
            base_branch: "main".to_string(),
            status: WorkspaceStatus::Active,
            created_at: now,
            updated_at: now,
        });
        registry.checkouts.push(WorkspaceCheckout::owner(
            (*id).to_string(),
            repo_root.to_path_buf(),
            repo_root.join(".orbit"),
        ));
    }
    orbit_registry::workspace_registry::save_registry_to(
        &registry,
        &global_root.join("workspaces.json"),
    )
    .expect("save registry");
}

/// A registry-backed state reloading from `<global_root>/workspaces.json`.
fn registry_state(global_root: &Path) -> DashboardState {
    assert_isolated_child();
    let source = RegistrySource::new(global_root.join("workspaces.json"), None, None);
    DashboardState::from_registry(
        global_root.to_path_buf(),
        source,
        orbit_common::EnvSnapshot::default(),
    )
    .expect("from_registry")
}

/// Metadata selection used by the aggregate exposes a runtime's binding.
fn runtime_task_titles(runtime: &FixtureRuntime) -> Vec<String> {
    task::task_candidates(
        runtime.stored(),
        &Default::default(),
        orbit_types::task::DEFAULT_TASK_LIST_LIMIT,
    )
    .expect("list candidates")
    .items
    .into_iter()
    .map(|task| task.title)
    .collect()
}

/// Build `id`'s runtime on a racing thread that parks between build and
/// publication, run `while_parked` on the calling thread, then release the
/// racer and return its runtime with `while_parked`'s result.
///
/// Every wait is bounded and failure-aware. A racer that fails or panics before
/// the publication hook, or never reaches it, fails the call at once with the
/// cause; a `while_parked` that panics releases the racer before the panic
/// leaves, and a racer never released gives up at `deadline`. The call returns
/// or unwinds only after the racer thread has ended.
fn race_stale_build<T>(
    state: &DashboardState,
    id: &str,
    deadline: Duration,
    while_parked: impl FnOnce() -> T,
) -> (Arc<Core>, T) {
    let (event_tx, event_rx) = mpsc::sync_channel::<RaceEvent>(4);
    let (release_tx, release_rx) = mpsc::sync_channel::<()>(1);
    let fired = Arc::new(AtomicBool::new(false));
    {
        let event_tx = event_tx.clone();
        let release_rx = Mutex::new(release_rx);
        let fired = fired.clone();
        state.set_pre_publish_hook(Arc::new(move |_id: &str| {
            // Only the first build (the racing old-binding build) pauses; the
            // main thread's later new-binding build passes straight through.
            if !fired.swap(true, Ordering::SeqCst) {
                let _ = event_tx.send(RaceEvent::Parked);
                // `Err` is a timeout or a dropped release: proceed either way,
                // the test thread has already failed or finished.
                let _ = release_rx
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .recv_timeout(deadline);
            }
        }));
    }

    std::thread::scope(|scope| {
        scope.spawn(move || {
            let built = std::panic::catch_unwind(AssertUnwindSafe(|| {
                state.runtime_for(id).map_err(|error| format!("{error:?}"))
            }))
            .unwrap_or_else(|_| Err("the build panicked".to_string()));
            let _ = event_tx.send(RaceEvent::Finished(built));
        });
        let mut release = ReleaseRacer(Some(release_tx));

        match event_rx.recv_timeout(deadline) {
            Ok(RaceEvent::Parked) => {}
            Ok(RaceEvent::Finished(Err(error))) => panic!(
                "the old-binding build of `{id}` failed before the publication hook: {error}"
            ),
            Ok(RaceEvent::Finished(Ok(_))) => {
                panic!("the old-binding build of `{id}` finished without reaching the hook")
            }
            Err(_) => panic!(
                "the old-binding build of `{id}` neither parked nor finished within {deadline:?}"
            ),
        }
        let parked = while_parked();

        release.release();
        match event_rx.recv_timeout(deadline) {
            Ok(RaceEvent::Finished(Ok(old_runtime))) => (old_runtime, parked),
            Ok(RaceEvent::Finished(Err(error))) => {
                panic!("the released old-binding build of `{id}` failed after the hook: {error}")
            }
            Ok(RaceEvent::Parked) | Err(_) => panic!(
                "the released old-binding build of `{id}` did not finish within {deadline:?}"
            ),
        }
    })
}

/// Rebind-during-build: a runtime built against the old binding, paused
/// mid-flight while the registry is rebound and refreshed, must NOT republish
/// as current when it finally reaches the cache. The new-binding runtime stays
/// authoritative, the old build is returned only to its own request, and
/// `open_runtimes` (which every aggregate/health response and `/api/tasks/all`
/// derives from) surfaces exactly the new checkout — never the stale one.
/// Covers finding P1 (stale runtime publication) deterministically.
#[test]
fn stale_build_during_rebind_never_republishes_as_current() {
    if !enter_isolated_child(
        module_path!(),
        "stale_build_during_rebind_never_republishes_as_current",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let global_root = tmp.path().join("global");
    std::fs::create_dir_all(&global_root).expect("create global root");
    let (_alpha_orbit, alpha_repo) = seed_workspace(&global_root, tmp.path(), "alpha");
    write_registry(&global_root, &[("alpha", &alpha_repo)]);
    // The racing thread performs the *first* build, so the cache stays cold.
    let state = registry_state(&global_root);

    let (old_runtime, new_runtime) = race_stale_build(&state, "alpha", RACE_DEADLINE, || {
        // Rebind alpha to a fresh checkout and refresh: a new generation, and
        // the cold cache means nothing is evicted.
        let (_v2_orbit, v2_repo) = seed_workspace(&global_root, tmp.path(), "alpha_v2");
        write_registry(&global_root, &[("alpha", &v2_repo)]);
        state.refresh();

        // Resolve the new binding — builds and publishes the new-generation
        // runtime while the racer is still parked.
        state.runtime_for("alpha").expect("new-binding build")
    });

    assert!(
        !Arc::ptr_eq(&old_runtime, &new_runtime),
        "old build is a distinct runtime, returned only to its own request"
    );
    // The stale build must not have overwritten the new cache entry.
    let current = state.runtime_for("alpha").expect("current");
    assert!(
        Arc::ptr_eq(&current, &new_runtime),
        "stale old-generation build must never republish as current"
    );
    // The old build serves the old checkout; current serves the new one.
    assert!(
        runtime_task_titles(&fixture_runtime(&old_runtime)).contains(&"alpha task".to_string()),
        "old build binds the original checkout"
    );
    assert!(
        runtime_task_titles(&fixture_runtime(&current)).contains(&"alpha_v2 task".to_string()),
        "current binds the rebound checkout"
    );

    // open_runtimes joins by exact binding, so the stale runtime is filtered
    // out entirely: exactly one alpha runtime, and it is the new checkout's.
    let open = state.open_runtimes();
    let alpha_open: Vec<_> = open.iter().filter(|(id, _)| id == "alpha").collect();
    assert_eq!(alpha_open.len(), 1, "one coherent alpha runtime open");
    assert!(
        Arc::ptr_eq(&alpha_open[0].1, &new_runtime),
        "open_runtimes surfaces only the current-binding runtime"
    );
    assert!(
        runtime_task_titles(&fixture_runtime(&alpha_open[0].1))
            .contains(&"alpha_v2 task".to_string()),
        "the open runtime is never tagged as the wrong (old) checkout"
    );
}

/// The panic message of `run`, and how long it took to fail.
fn failure_of(run: impl FnOnce()) -> (String, Duration) {
    let started = Instant::now();
    let payload = std::panic::catch_unwind(AssertUnwindSafe(run))
        .expect_err("the scenario must fail, not pass or park");
    let message = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_string())
        })
        .unwrap_or_default();
    (message, started.elapsed())
}

/// A failure of the old build before the publication hook (here, a broken
/// layered config) fails the test with its cause. It used to leave the test
/// thread at an unconditional barrier no one else would reach.
#[test]
fn rebind_race_reports_an_old_build_failure_before_publication() {
    if !enter_isolated_child(
        module_path!(),
        "rebind_race_reports_an_old_build_failure_before_publication",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let global_root = tmp.path().join("global");
    std::fs::create_dir_all(&global_root).expect("create global root");
    let (alpha_orbit, alpha_repo) = seed_workspace(&global_root, tmp.path(), "alpha");
    write_registry(&global_root, &[("alpha", &alpha_repo)]);
    let state = registry_state(&global_root);
    std::fs::write(alpha_orbit.join("config.toml"), "not = [valid toml").expect("break config");

    let (message, elapsed) = failure_of(|| {
        race_stale_build(&state, "alpha", RACE_DEADLINE, || {
            unreachable!("the racer never parks, so nothing runs while parked")
        });
    });
    assert!(
        message.contains("failed before the publication hook"),
        "diagnostic names the stage and cause: {message}"
    );
    assert!(
        elapsed < RACE_DEADLINE,
        "failed promptly, not at the deadline: {elapsed:?}"
    );
}

/// A failure on the test thread after the racer parked (seeding, registry or
/// new build) releases the racer, so the failure surfaces at once and the scope
/// has no thread left to wait for. [`failure_of`] returning proves the join.
#[test]
fn rebind_race_releases_the_racer_when_the_rebind_fails() {
    if !enter_isolated_child(
        module_path!(),
        "rebind_race_releases_the_racer_when_the_rebind_fails",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let global_root = tmp.path().join("global");
    std::fs::create_dir_all(&global_root).expect("create global root");
    let (_alpha_orbit, alpha_repo) = seed_workspace(&global_root, tmp.path(), "alpha");
    write_registry(&global_root, &[("alpha", &alpha_repo)]);
    let state = registry_state(&global_root);

    let (message, elapsed) = failure_of(|| {
        race_stale_build(&state, "alpha", RACE_DEADLINE, || {
            panic!("rebind failed while the racer was parked")
        });
    });
    assert_eq!(message, "rebind failed while the racer was parked");
    assert!(
        elapsed < RACE_DEADLINE,
        "the racer was released, not timed out: {elapsed:?}"
    );
}

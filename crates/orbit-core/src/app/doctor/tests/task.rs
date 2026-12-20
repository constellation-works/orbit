//! Unit admission: deterministic lock-holder interleaving during stale-lock cleanup.
#![cfg(unix)]

use chrono::Utc;
use fs2::FileExt;
use std::fs;
use std::path::Path;

use crate::app::doctor::WorkspaceDoctorResult;

fn reaped_child_pid() -> u32 {
    let mut child = std::process::Command::new("true")
        .spawn()
        .expect("spawn child");
    let pid = child.id();
    child.wait().expect("reap child");
    pid
}

fn write_holder_lock(path: &Path, pid: u32, label: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create lock dir");
    }
    fs::write(
        path,
        serde_json::to_string(&serde_json::json!({
            "pid": pid,
            "acquired_at": Utc::now().to_rfc3339(),
            "label": label,
        }))
        .expect("serialize holder"),
    )
    .expect("write lock file");
}

// Deterministic interleaving admission: the CLI boundary cannot force an
// opener to queue while doctor owns the lock. Guards the orphaned-inode race.
#[test]
fn stale_lock_cleanup_preserves_mutual_exclusion_for_queued_openers() {
    use std::os::unix::fs::MetadataExt;

    use crate::app::doctor::task::remove_stale_lock_file_after_acquire;

    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &stale_lock_cleanup_preserves_mutual_exclusion_for_queued_openers,
    )) {
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let lock_path = temp.path().join("state/layout.lock");
    write_holder_lock(&lock_path, reaped_child_pid(), "crashed layout upgrade");
    let original = fs::metadata(&lock_path).expect("original lock metadata");
    let mut queued = None;

    assert!(
        remove_stale_lock_file_after_acquire(&lock_path, || {
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&lock_path)
                .expect("open queued descriptor while cleanup holds the lock");
            assert_eq!(
                file.try_lock_exclusive()
                    .expect_err("queued opener must be refused while cleanup holds the lock")
                    .kind(),
                std::io::ErrorKind::WouldBlock
            );
            queued = Some(file);
        })
        .expect("clean stale holder")
    );

    let queued = queued.expect("queued descriptor");
    queued
        .try_lock_exclusive()
        .expect("queued descriptor acquires after cleanup releases");
    let fresh = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .expect("open lock after cleanup");
    assert_eq!(
        fresh
            .try_lock_exclusive()
            .expect_err("ORB-14069: a new opener must not acquire alongside the queued descriptor")
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    let preserved = fresh.metadata().expect("preserved lock metadata");
    assert_eq!(
        (preserved.dev(), preserved.ino()),
        (original.dev(), original.ino())
    );
    assert_eq!(preserved.len(), 0, "cleanup clears only the holder record");
    assert!(orbit_common::fs::io::read_file_lock_holder(&lock_path).is_none());
    drop(queued);
    fresh
        .try_lock_exclusive()
        .expect("new opener acquires after the queued descriptor releases");
}

/// The doctor's blocked-task checks read outside the commit boundary. A task
/// bundle held by another writer is waited for there, not skipped, so the
/// checks answer after the writer releases exactly what they answered with
/// nothing in flight.
#[test]
fn blocked_task_checks_wait_for_a_held_bundle_and_answer_unchanged() {
    use crate::app::doctor::task::{
        doctor_check_blocked_task_recovery, doctor_check_infra_blocked_tasks,
    };
    use crate::app::task::{self, TaskAddParams, TaskUpdateParams};
    use crate::runtime::Run;
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    use orbit_types::task::TaskStatus;
    use std::sync::mpsc;
    use std::time::Duration;

    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &blocked_task_checks_wait_for_a_held_bundle_and_answer_unchanged,
    )) {
        return;
    }

    let root = tempfile::tempdir().expect("tempdir");
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    fs::create_dir_all(&global).expect("global root");
    fs::create_dir_all(&workspace).expect("workspace root");
    fs::write(
        workspace.join("config.toml"),
        r#"
[workflow]
default_crew = "implementer"

[workflow.purpose_crews]
final_recovery = ["implementer"]

[crews.implementer]
model = "implementer-model"
provider = "codex"
backend = "cli"
"#,
    )
    .expect("config");
    let runtime = crate::composition::from_roots(&global, &workspace).expect("runtime");
    let added = task::add_task(
        &runtime,
        TaskAddParams {
            title: "held bundle".to_string(),
            description: "A blocked task another writer holds.".to_string(),
            acceptance_criteria: vec!["Read once released.".to_string()],
            plan: "1) wait".to_string(),
            ..Default::default()
        },
    )
    .expect("add task");
    task::update_task(
        &runtime,
        &added.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    )
    .expect("block task");

    let answer = |runtime: &Run| {
        let shape = |result: WorkspaceDoctorResult| {
            (
                result.check_name,
                result.status,
                result.message,
                result.remediation,
            )
        };
        (
            shape(doctor_check_infra_blocked_tasks(runtime.stored())),
            shape(doctor_check_blocked_task_recovery(runtime.stored())),
        )
    };
    let expected = answer(&runtime);
    // A reader that has never read the bundle: a settled bundle it already
    // remembers is served without taking the bundle's lock.
    let cold = crate::composition::from_roots(&global, &workspace).expect("second runtime");

    let bundle = TaskRegistryStore::open(&task_registry_path(&runtime.base().global_root()))
        .expect("registry")
        .canonical_task_bundle_path(
            &runtime.base().workspace_id().expect("workspace"),
            &added.id,
        )
        .expect("bundle");
    let (held_tx, held) = mpsc::sync_channel(1);
    let (release_tx, release) = mpsc::sync_channel::<()>(1);
    let observed = std::thread::scope(|scope| {
        let lock_target = bundle.with_extension("bundle");
        let holder = scope.spawn(move || {
            orbit_common::fs::io::with_exclusive_file_lock(
                &lock_target,
                "held bundle fixture",
                || -> Result<(), std::io::Error> {
                    held_tx.send(()).expect("signal held");
                    release
                        .recv_timeout(Duration::from_secs(60))
                        .expect("release the bundle");
                    Ok(())
                },
            )
            .expect("hold the bundle");
        });
        held.recv_timeout(Duration::from_secs(60))
            .expect("the bundle is held");
        let reader = scope.spawn(|| answer(&cold));
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            !reader.is_finished(),
            "the doctor checks wait for the held bundle, not skip it"
        );
        release_tx.send(()).expect("release");
        holder.join().expect("holder thread");
        reader.join().expect("reader thread")
    });

    assert_eq!(
        observed, expected,
        "the checks answer what they did at rest"
    );
}

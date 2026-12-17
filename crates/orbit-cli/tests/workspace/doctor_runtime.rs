//! Workspace doctor checks and repairs through the doctor app's exported
//! repair functions and [`doctor_report_probes`], against a runtime opened
//! on temporary roots.

use orbit_core::app::doctor::{
    WorkspaceDoctorResult, WorkspaceDoctorStatus, doctor_report_probes, remove_retired_graph_state,
    remove_stale_lock_files,
};
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_types::task::{TaskRelation, TaskRelationType};
use std::fs;

const FOREIGN_TARGET: &str = "ZZZ-00001";

const ADR_TARGET: &str = "ADR-0001";

fn workspace_runtime(temp: &tempfile::TempDir) -> Run {
    let global_root = temp.path().join("global");
    let workspace_root = temp.path().join("repo").join(".orbit");
    fs::create_dir_all(&global_root).expect("create global root");
    fs::create_dir_all(&workspace_root).expect("create workspace root");
    orbit_core::composition::from_roots(&global_root, &workspace_root).expect("build runtime")
}

fn relation(relation_type: TaskRelationType, target: &str) -> TaskRelation {
    TaskRelation {
        relation_type,
        target: target.to_string(),
        regression: None,
    }
}

fn allowed_relations() -> Vec<TaskRelation> {
    vec![
        relation(TaskRelationType::RelatedTo, FOREIGN_TARGET),
        relation(TaskRelationType::Produces, ADR_TARGET),
    ]
}

fn add_task(runtime: &Run, title: &str, relations: Vec<TaskRelation>) -> String {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.to_string(),
            description: "Relation audit fixture.".to_string(),
            acceptance_criteria: vec!["Doctor reports unresolved edges.".to_string()],
            plan: "Audit canonical relations.".to_string(),
            relations,
            ..Default::default()
        },
    )
    .expect("add task")
    .id
}

fn audit(runtime: &Run, workspace_id: &str) -> Vec<(String, String, String, bool)> {
    orbit_core::migrate::task_bundle::audit_dangling_relations(runtime.base(), Some(workspace_id))
        .expect("audit relations")
        .dangling
        .into_iter()
        .map(|edge| {
            (
                edge.source_task_id,
                edge.relation_type,
                edge.target_task_id,
                edge.indexed,
            )
        })
        .collect()
}

fn task_relations_row(runtime: &Run) -> WorkspaceDoctorResult {
    let mut rows = doctor_report_probes()
        .find(|probe| probe.name == "task-relations")
        .expect("task-relations probe")
        .run(
            runtime,
            &orbit_common::Env::default(),
            false,
            orbit_cmd::doctor_host().as_ref(),
        );
    assert_eq!(rows.len(), 1, "{rows:?}");
    rows.remove(0)
}

/// ORB-14181: the live edge whose generated relation row was gone made the
/// index-only audit report `task-relations` healthy while every rebuild
/// failed on it. The canonical bundle is the authority.
fn task_relations_reports_a_canonical_dangling_edge_the_index_lost() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = workspace_runtime(&temp);
    let target = add_task(&runtime, "Retired provenance", Vec::new());
    let mut relations = allowed_relations();
    relations.push(relation(TaskRelationType::SpawnedFrom, &target));
    let source = add_task(&runtime, "Spawned", relations);
    task::delete_task(runtime.stored(), &target).expect("delete target");
    let workspace_id = runtime.base().workspace_id().expect("workspace id");

    // Deleting the target drops the generated rows that named it, so the
    // edge survives only in the source's canonical bundle.
    assert_eq!(
        audit(&runtime, &workspace_id),
        vec![(
            source.clone(),
            "spawned_from".to_string(),
            target.clone(),
            false
        )],
        "an edge missing from the generated index is still reported, and marked"
    );

    let row = task_relations_row(&runtime);
    assert_eq!(
        row.status,
        WorkspaceDoctorStatus::Warning,
        "{}",
        row.message
    );
    for named in [&source, &target, "spawned_from"] {
        assert!(row.message.contains(named), "{named}: {}", row.message);
    }
    for allowed in [FOREIGN_TARGET, ADR_TARGET] {
        assert!(!row.message.contains(allowed), "{allowed}: {}", row.message);
    }
    assert!(row.remediation.is_some());

    task::update_task_as_human(
        &runtime,
        &source,
        TaskUpdateParams {
            relations: Some(allowed_relations()),
            ..Default::default()
        },
        "operator".to_string(),
    )
    .expect("drop the dangling edge");
    assert!(audit(&runtime, &workspace_id).is_empty());
    assert_eq!(
        task_relations_row(&runtime).status,
        WorkspaceDoctorStatus::Ok
    );
}

/// A writer paused between its envelope rewrite and `pending.finish()` holds
/// the only bundle with a dangling edge. The audit cannot read it, so the row
/// must warn that the audit is incomplete (and still name an edge it did
/// find) rather than report an empty result as healthy, and it must leave
/// the writer's journal alone.
fn task_relations_probe_warns_when_a_pending_writer_hides_the_dangling_source() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = workspace_runtime(&temp);
    let target = add_task(&runtime, "Retired provenance", Vec::new());
    let mut relations = allowed_relations();
    relations.push(relation(TaskRelationType::SpawnedFrom, &target));
    let source = add_task(&runtime, "Spawned", relations);
    task::delete_task(runtime.stored(), &target).expect("delete target");
    let workspace_id = runtime.base().workspace_id().expect("workspace id");
    let bundle = orbit_cmd::task_store_partition_path(&temp.path().join("global"), &workspace_id)
        .join(&source);
    let pending = bundle.join(".pending-write.yaml");

    let (paused_tx, paused_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let timeout = std::time::Duration::from_secs(10);
    std::thread::scope(|scope| {
        let runtime = &runtime;
        let source = &source;
        let bundle = bundle.clone();
        let writer = scope.spawn(move || {
            orbit_core::test_support::fixture_store::test_support::pause_next_pending_write_finish(
                bundle,
                move || {
                    paused_tx.send(()).expect("signal the paused writer");
                    release_rx
                        .recv_timeout(timeout)
                        .expect("release pending.finish()");
                },
            );
            task::update_task_as_human(
                runtime,
                source,
                TaskUpdateParams {
                    status: Some(orbit_types::task::TaskStatus::InProgress),
                    comment: Some("Paused write.".to_string()),
                    ..Default::default()
                },
                "operator".to_string(),
            )
            .expect("history write");
        });
        paused_rx
            .recv_timeout(timeout)
            .expect("writer paused after rewriting the envelope");
        assert!(pending.is_file(), "the writer's journal is still pending");

        let row = task_relations_row(runtime);
        assert_eq!(
            row.status,
            WorkspaceDoctorStatus::Warning,
            "{}",
            row.message
        );
        assert!(
            row.message.contains("audit incomplete") && row.message.contains(source.as_str()),
            "{}",
            row.message
        );
        assert!(row.remediation.is_some(), "{row:?}");
        assert!(pending.is_file(), "the probe must not settle the journal");

        release_tx.send(()).expect("allow pending.finish()");
        writer.join().expect("join writer");
    });
    assert!(!pending.exists());

    let row = task_relations_row(&runtime);
    assert_eq!(row.status, WorkspaceDoctorStatus::Warning, "{row:?}");
    assert!(
        row.message.contains(&source) && row.message.contains("spawned_from"),
        "{}",
        row.message
    );
    assert!(!row.message.contains("audit incomplete"), "{}", row.message);
}

/// STD-01 §R31: the relation audit observes the registry. One that is gone
/// is reported with its setup step, never recreated by the report.
fn task_relations_probe_reports_a_missing_registry_without_creating_it() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = workspace_runtime(&temp);
    let tasks = temp.path().join("global").join("tasks");
    let registry = tasks.join("index.sqlite");
    assert!(
        registry.is_file(),
        "opening the runtime creates the registry"
    );
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(tasks.join(format!("index.sqlite{suffix}")));
    }
    let row = task_relations_row(&runtime);
    assert_eq!(
        row.status,
        WorkspaceDoctorStatus::Warning,
        "{}",
        row.message
    );
    assert!(
        row.message.contains("cannot audit task relations"),
        "{}",
        row.message
    );
    assert!(row.remediation.is_some(), "{row:?}");
    assert!(!registry.exists(), "the audit must not create the registry");
}

fn task_relations_probe_reports_corrupt_bundle_without_registry_setup_advice() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = workspace_runtime(&temp);
    let task = add_task(&runtime, "Corrupt bundle", Vec::new());
    let workspace_id = runtime.base().workspace_id().expect("workspace id");
    let envelope = orbit_cmd::task_store_partition_path(&temp.path().join("global"), &workspace_id)
        .join(task)
        .join("task.yaml");
    fs::write(&envelope, "schemaVersion: [\n").expect("corrupt envelope");

    let row = task_relations_row(&runtime);
    assert_eq!(row.status, WorkspaceDoctorStatus::Warning, "{row:?}");
    assert!(row.message.contains("task.yaml"), "{row:?}");
    assert!(
        !row.remediation
            .as_deref()
            .unwrap_or_default()
            .contains("orbit task list"),
        "{row:?}"
    );
}

#[cfg(unix)]
fn retired_graph_cleanup_unlinks_boundaries_without_following_them() {
    let temp = tempfile::tempdir().expect("tempdir");
    let global_root = temp.path().join("global");
    let shared_root = temp.path().join("main").join(".orbit");
    let local_root = temp.path().join("worktree").join(".orbit");
    for root in [&global_root, &shared_root, &local_root] {
        fs::create_dir_all(root).expect("create runtime root");
    }
    let runtime = orbit_core::composition::from_resolved_roots(
        &orbit_common::Env::capture(),
        &global_root,
        &shared_root,
        &local_root,
    )
    .expect("build split-root runtime");
    let outside = temp.path().join("outside");
    fs::create_dir_all(&outside).expect("create outside");
    let outside_marker = outside.join("keep.db");
    fs::write(&outside_marker, b"keep").expect("write outside marker");
    let local_graph = runtime.base().local_root().join("graph");
    let shared_graph = runtime.base().shared_root().join("knowledge/graph");
    fs::create_dir_all(shared_graph.parent().expect("knowledge parent"))
        .expect("create knowledge parent");
    std::os::unix::fs::symlink(&outside, &local_graph).expect("link local graph");
    std::os::unix::fs::symlink(&outside, &shared_graph).expect("link shared graph");

    assert_eq!(
        remove_retired_graph_state(&runtime.base().local_root(), &runtime.base().shared_root())
            .expect("remove graph links"),
        2
    );
    assert!(
        outside_marker.exists(),
        "cleanup must not follow graph symlinks"
    );
    assert!(fs::symlink_metadata(local_graph).is_err());
    assert!(fs::symlink_metadata(shared_graph).is_err());
}

#[cfg(unix)]
fn cleanup_preserves_a_lock_held_by_a_live_process() {
    use std::os::unix::io::AsRawFd;

    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = workspace_runtime(&temp);
    let lock_path = runtime.base().paths().state_dir.join(".held-op.lock");
    fs::create_dir_all(lock_path.parent().expect("lock dir")).expect("create lock dir");
    // The recorded holder has exited, so only the held lock keeps the file.
    let mut holder = std::process::Command::new("true")
        .spawn()
        .expect("spawn child");
    let pid = holder.id();
    holder.wait().expect("reap child");
    fs::write(
        &lock_path,
        serde_json::json!({
            "pid": pid,
            "acquired_at": chrono::Utc::now().to_rfc3339(),
            "label": "stale metadata",
        })
        .to_string(),
    )
    .expect("write lock file");

    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .expect("open lock file");
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(rc, 0, "hold lock: {}", std::io::Error::last_os_error());

    assert_eq!(
        remove_stale_lock_files(runtime.base().paths()).expect("clean stale locks"),
        0
    );
    assert!(lock_path.exists(), "a held lock file must remain");
    drop(file);
}

/// A host without a verified browser kit must not leave its `ui` backlog
/// waiting unexplained: doctor warns, naming the waiting task and the install
/// command. A topical tag such as `dashboard` waits for nothing.
fn browser_kit_backlog_warns_while_ui_tasks_wait_for_this_hosts_kit() {
    let temp = tempfile::tempdir().expect("tempdir");
    let kit_home = temp.path().join("kit-home");
    fs::create_dir_all(&kit_home).expect("create kit home");
    let runtime = orbit_core::runtime::with_browser_kit_home(workspace_runtime(&temp), &kit_home);
    let backlog = |title: &str, tag: &str| {
        let file = format!("{title}.txt");
        fs::write(runtime.base().paths().repo_root.join(&file), "fixture\n").expect("context file");
        task::add_task(
            &runtime,
            TaskAddParams {
                title: title.to_string(),
                description: "Browser-kit routing fixture.".to_string(),
                acceptance_criteria: vec!["Doctor names the wait.".to_string()],
                plan: "Render the change.".to_string(),
                tags: vec![tag.to_string()],
                complexity: orbit_types::task::TaskComplexity::Medium,
                context_files: vec![format!("file:{file}")],
                status: Some(orbit_types::task::TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .expect("add task")
        .id
    };
    let ui = backlog("ui", "ui");
    let topical = backlog("topical", "dashboard");

    let rows = doctor_report_probes()
        .find(|probe| probe.name == "browser-kit")
        .expect("browser-kit probe")
        .run(
            &runtime,
            &orbit_common::Env::capture(),
            false,
            orbit_cmd::doctor_host().as_ref(),
        );
    let warning = rows
        .iter()
        .find(|row| row.check_name == "browser-kit-backlog")
        .unwrap_or_else(|| panic!("no backlog row: {rows:?}"));
    assert_eq!(
        warning.status,
        WorkspaceDoctorStatus::Warning,
        "{warning:?}"
    );
    assert!(warning.message.contains(&ui), "{warning:?}");
    assert!(!warning.message.contains(&topical), "{warning:?}");
    assert!(
        warning
            .remediation
            .as_deref()
            .is_some_and(|fix| fix.contains("`orbit config browser-kit install`")),
        "{warning:?}"
    );
}

fn standing_drain_probe_row(runtime: &Run) -> WorkspaceDoctorResult {
    let mut rows = doctor_report_probes()
        .find(|probe| probe.name == "standing-drain")
        .expect("standing-drain probe")
        .run(
            runtime,
            &orbit_common::Env::default(),
            false,
            orbit_cmd::doctor_host().as_ref(),
        );
    assert_eq!(rows.len(), 1, "{rows:?}");
    rows.remove(0)
}

/// ORB-26041: a `drain_intents` row this binary cannot read (an intent token
/// a newer binary wrote) made `standing-drain` report `ok`. An unreadable
/// intent is a warning, never a healthy row.
fn standing_drain_warns_when_the_drain_intent_row_is_unreadable() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = workspace_runtime(&temp);
    let workspace_id = runtime.base().workspace_id().expect("workspace id");
    // No Orbit surface can record an unknown token, so the row is written
    // directly, the way a newer binary would have written it.
    let store = rusqlite::Connection::open(runtime.base().global_root().join("orbit.db"))
        .expect("open host store");
    store
        .execute(
            "INSERT INTO drain_intents (workspace_id, intent, actor, source, reason, updated_at) \
             VALUES (?1, 'hibernate', 'operator', 'cli', NULL, '2026-11-19T00:00:00Z')",
            rusqlite::params![workspace_id],
        )
        .expect("write an intent token this binary does not know");
    drop(store);

    let row = standing_drain_probe_row(&runtime);
    assert_eq!(
        row.status,
        WorkspaceDoctorStatus::Warning,
        "{}",
        row.message
    );
}

#[test]
fn doctor_runtime_contracts() {
    if crate::isolated_test::run_in_child("doctor_runtime::doctor_runtime_contracts") {
        return;
    }
    for (name, check) in [
        (
            "task_relations_reports_a_canonical_dangling_edge_the_index_lost",
            task_relations_reports_a_canonical_dangling_edge_the_index_lost as fn(),
        ),
        (
            "task_relations_probe_warns_when_a_pending_writer_hides_the_dangling_source",
            task_relations_probe_warns_when_a_pending_writer_hides_the_dangling_source as fn(),
        ),
        (
            "task_relations_probe_reports_a_missing_registry_without_creating_it",
            task_relations_probe_reports_a_missing_registry_without_creating_it as fn(),
        ),
        (
            "task_relations_probe_reports_corrupt_bundle_without_registry_setup_advice",
            task_relations_probe_reports_corrupt_bundle_without_registry_setup_advice as fn(),
        ),
        (
            "browser_kit_backlog_warns_while_ui_tasks_wait_for_this_hosts_kit",
            browser_kit_backlog_warns_while_ui_tasks_wait_for_this_hosts_kit as fn(),
        ),
        (
            "standing_drain_warns_when_the_drain_intent_row_is_unreadable",
            standing_drain_warns_when_the_drain_intent_row_is_unreadable as fn(),
        ),
        #[cfg(unix)]
        (
            "retired_graph_cleanup_unlinks_boundaries_without_following_them",
            retired_graph_cleanup_unlinks_boundaries_without_following_them as fn(),
        ),
        #[cfg(unix)]
        (
            "cleanup_preserves_a_lock_held_by_a_live_process",
            cleanup_preserves_a_lock_held_by_a_live_process as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}

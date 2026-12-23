//! Friction stats is an observational read. A commit publishes the decided
//! envelope before it updates the task index, and holds the task's bundle
//! lock until that apply finishes. The operational metadata read waits on
//! that lock; stats must return the decided completion count without waiting.

use orbit_common::fs::io::{FileLockProbe, probe_file_lock, with_exclusive_file_lock};
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_store::maintenance::task_registry::task_workspaces_dir;
use orbit_types::task::TaskStatus;
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

const CONFIG: &str =
    "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n";

fn runtime() -> (Run, tempfile::TempDir) {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let orbit = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &orbit).unwrap();
    (runtime, root)
}

fn bundle_dir(runtime: &Run, task_id: &str) -> PathBuf {
    let root = task_workspaces_dir(&runtime.base().global_root());
    let workspace_id = runtime.base().workspace_id().unwrap();
    let direct = root.join(&workspace_id).join(task_id);
    if direct.join("task.yaml").is_file() {
        return direct;
    }
    for entry in std::fs::read_dir(&root).unwrap() {
        let candidate = entry.unwrap().path().join(task_id);
        if candidate.join("task.yaml").is_file() {
            return candidate;
        }
    }
    panic!("no bundle for {task_id} under {}", root.display());
}

/// The sibling lock file `with_exclusive_file_lock` takes for `target`.
fn lock_file(target: &std::path::Path) -> PathBuf {
    let file_name = target.file_name().unwrap().to_str().unwrap();
    let lock_path = target.with_file_name(format!(".{file_name}.lock"));
    match lock_path.parent().map(std::fs::canonicalize) {
        Some(Ok(parent)) => parent.join(format!(".{file_name}.lock")),
        _ => lock_path,
    }
}

fn tasks_done(stats: &serde_json::Value, family: &str) -> u64 {
    stats["by_family"][family]["tasks_done"]
        .as_u64()
        .unwrap_or(0)
}

fn friction_stats_reads_a_decided_commit_without_waiting_for_its_bundle_writer() {
    let (runtime, _root) = runtime();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Friction stats observation fixture".into(),
            description: "Fixture task.".into(),
            acceptance_criteria: vec!["Fixture task is observable.".into()],
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    // Attribute the backlog task, so only its status keeps it out of the count.
    task::update_task_with_identity(
        &runtime,
        &task.id,
        TaskUpdateParams {
            implemented_by: Some(Some("grok".into())),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    let before =
        orbit_core::adapter::tool_execution::run_tool(&runtime, "orbit.friction.stats", json!({}))
            .expect("settled stats");
    assert_eq!(
        tasks_done(&before, "grok"),
        0,
        "a backlog task is not a completion: {before}"
    );
    let settled = task::list_task_metadata(runtime.stored()).unwrap();
    let observed = task::observe_task_metadata(runtime.stored()).unwrap();
    let projection = |tasks: &[orbit_types::task::Task]| {
        tasks
            .iter()
            .map(|task| (task.id.clone(), task.status, task.implemented_by.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        projection(&settled),
        projection(&observed),
        "a settled store's observational metadata matches the operational read"
    );

    let bundle_dir = bundle_dir(&runtime, &task.id);
    let envelope_path = bundle_dir.join("task.yaml");
    let lock_target = bundle_dir.with_extension("bundle");
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let writer = std::thread::spawn(move || {
        with_exclusive_file_lock(
            &lock_target,
            "friction stats fixture",
            || -> Result<(), std::io::Error> {
                assert_eq!(
                    probe_file_lock(&lock_file(&lock_target)).ok(),
                    Some(FileLockProbe::Held),
                    "the fixture must hold the bundle lock the freshness scan probes"
                );
                let mut yaml = std::fs::read_to_string(&envelope_path).unwrap();
                assert!(
                    yaml.contains("status: backlog\n"),
                    "envelope status line was not found: {yaml}"
                );
                yaml = yaml.replacen("status: backlog\n", "status: done\n", 1);
                if let Some(start) = yaml.find("implemented_by:") {
                    let end = yaml[start..]
                        .find('\n')
                        .map(|offset| start + offset)
                        .unwrap_or(yaml.len());
                    yaml.replace_range(start..end, "implemented_by: grok");
                } else {
                    yaml =
                        yaml.replacen("status: done\n", "status: done\nimplemented_by: grok\n", 1);
                }
                std::fs::write(&envelope_path, yaml).unwrap();
                ready_tx.send(()).unwrap();
                release_rx
                    .recv_timeout(Duration::from_secs(60))
                    .expect("friction stats blocked on the in-flight bundle writer");
                Ok(())
            },
        )
        .unwrap();
    });

    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("writer publishes the decided envelope");
    let during =
        orbit_core::adapter::tool_execution::run_tool(&runtime, "orbit.friction.stats", json!({}))
            .expect("stats during apply");
    let released = release_tx.send(());
    writer
        .join()
        .expect("writer thread: friction stats blocked on the in-flight bundle writer");
    released.expect("release the bundle writer");

    assert_eq!(
        tasks_done(&during, "grok"),
        1,
        "stats must count the decided completion without waiting out the bundle writer: {during}"
    );
    assert_eq!(
        before["open"], during["open"],
        "friction counts are unchanged by the task commit: before {before} during {during}"
    );
}

fn date_filtered_friction_stats_uses_settled_done_transitions_and_excludes_others() {
    let (runtime, _root) = runtime();
    let done_task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Done in period".into(),
            description: "Counts in period.".into(),
            acceptance_criteria: vec!["Done transition recorded.".into()],
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    task::force_update_task_with_identity(
        &runtime,
        &done_task.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Done),
            implemented_by: Some(Some("grok".into())),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    // Archiving a completed task still preserves its Done transition.
    let done_then_archived = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Done then archived in period".into(),
            description: "Counts from Done transition.".into(),
            acceptance_criteria: vec!["Done transition precedes archive.".into()],
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    task::force_update_task_with_identity(
        &runtime,
        &done_then_archived.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Done),
            implemented_by: Some(Some("grok".into())),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    task::force_update_task_with_identity(
        &runtime,
        &done_then_archived.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Archived),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();

    // Archived directly without any Done transition must be excluded.
    let archived_without_done = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Archived without Done".into(),
            description: "Excluded from period Done count.".into(),
            acceptance_criteria: vec!["No Done transition.".into()],
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    task::force_update_task_with_identity(
        &runtime,
        &archived_without_done.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Archived),
            implemented_by: Some(Some("grok".into())),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();

    orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.friction.add",
        json!({"body": "Period filter parity", "model": "grok"}),
    )
    .unwrap();

    let month = chrono::Utc::now().format("%Y-%m").to_string();
    let in_period = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.friction.stats",
        json!({"month": month}),
    )
    .expect("in-period stats");
    assert!(in_period.get("notes").is_none(), "{in_period}");
    assert_eq!(
        in_period["by_family"]["grok"],
        json!({"frictions": 1, "tasks_done": 2, "frictions_per_10_tasks": 5.0}),
        "{in_period}"
    );
    let completed = &in_period["coverage"]["tasks_done"];
    assert_eq!(completed["population"], 3, "{completed}");
    assert_eq!(completed["counted"], 2, "{completed}");
    assert_eq!(
        completed["excluded"],
        json!({"no_completion_date": 1, "no_implementer": 0}),
        "the archived task records no completion to date it by"
    );

    let future_from = (chrono::Utc::now() + chrono::Duration::hours(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let after_period = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.friction.stats",
        json!({"from": future_from}),
    )
    .expect("after-period stats");
    assert!(after_period.get("notes").is_none(), "{after_period}");
    assert_eq!(
        after_period["by_family"]["grok"],
        json!({"frictions": 0, "tasks_done": 0, "frictions_per_10_tasks": "n/a"}),
        "{after_period}"
    );
}

fn date_filtered_friction_stats_leaves_pending_commit_untouched_and_surfaces_incomplete_coverage() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tracing_subscriber::layer::Context;
    use tracing_subscriber::prelude::*;

    struct InterruptOnHistoryRead<F> {
        interrupted: AtomicBool,
        interrupt: F,
    }

    impl<S, F> tracing_subscriber::Layer<S> for InterruptOnHistoryRead<F>
    where
        S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
        F: Fn() + Send + Sync + 'static,
    {
        fn on_enter(&self, id: &tracing::Id, context: Context<'_, S>) {
            if context
                .span(id)
                .is_some_and(|span| span.name() == "task_history_read")
                && !self.interrupted.swap(true, Ordering::Relaxed)
            {
                (self.interrupt)();
            }
        }
    }

    let (runtime, _root) = runtime();
    let done_task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Pending history stats fixture".into(),
            description: "Fixture task.".into(),
            acceptance_criteria: vec!["Fixture task is observable.".into()],
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    task::force_update_task_with_identity(
        &runtime,
        &done_task.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Done),
            implemented_by: Some(Some("grok".into())),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.friction.add",
        json!({"body": "Pending commit report", "model": "grok"}),
    )
    .unwrap();

    let bundle = bundle_dir(&runtime, &done_task.id);
    let events_before = std::fs::read(bundle.join("events.jsonl")).unwrap();
    let envelope_before = std::fs::read(bundle.join("task.yaml")).unwrap();
    let lease = bundle
        .parent()
        .unwrap()
        .join(".task-commit-applying")
        .join(&done_task.id);
    let workspace_id = runtime.base().workspace_id().unwrap();
    let database = runtime.base().global_root().join("orbit.db");
    let journal_id = "friction-stats-pending-1";
    let month = chrono::Utc::now().format("%Y-%m").to_string();

    let interrupt = {
        let lease = lease.clone();
        let database = database.clone();
        let workspace_id = workspace_id.clone();
        let task_id = done_task.id.clone();
        move || {
            std::fs::create_dir_all(lease.parent().unwrap()).unwrap();
            std::fs::File::create(&lease).unwrap();
            rusqlite::Connection::open(&database)
                .unwrap()
                .execute(
                    "INSERT INTO task_commit_journal \
                     (journal_id, workspace_id, task_id, state, intent_json, created_at) \
                     VALUES (?1, ?2, ?3, 'prepared', '{}', ?4)",
                    rusqlite::params![
                        journal_id,
                        workspace_id,
                        task_id,
                        chrono::Utc::now().to_rfc3339()
                    ],
                )
                .unwrap();
        }
    };
    let subscriber = tracing_subscriber::registry().with(InterruptOnHistoryRead {
        interrupted: AtomicBool::new(false),
        interrupt,
    });

    let pending_stats = tracing::subscriber::with_default(subscriber, || {
        orbit_core::adapter::tool_execution::run_tool(
            &runtime,
            "orbit.friction.stats",
            json!({"month": month}),
        )
        .expect("date-filtered stats must surface incomplete coverage rather than fail")
    });
    assert!(lease.exists(), "dead commit lease must remain untouched");
    assert_eq!(
        std::fs::read(bundle.join("events.jsonl")).unwrap(),
        events_before,
        "task events log must remain unchanged"
    );
    assert_eq!(
        std::fs::read(bundle.join("task.yaml")).unwrap(),
        envelope_before,
        "task envelope must remain unchanged"
    );
    let journal_state = || -> Option<String> {
        rusqlite::Connection::open(&database)
            .unwrap()
            .query_row(
                "SELECT state FROM task_commit_journal WHERE journal_id = ?1",
                [journal_id],
                |row| row.get(0),
            )
            .ok()
    };
    assert_eq!(
        journal_state().as_deref(),
        Some("prepared"),
        "task commit journal must remain unchanged: {pending_stats}"
    );
    assert_eq!(
        pending_stats["by_family"]["grok"],
        json!({"frictions": 1}),
        "unavailable denominator must omit tasks_done and rate: {pending_stats}"
    );
    assert!(
        pending_stats["notes"]
            .as_array()
            .is_some_and(|notes| notes.iter().any(|note| {
                note.as_str()
                    .is_some_and(|text| text.contains("incomplete period coverage"))
            })),
        "incomplete period coverage must be surfaced explicitly: {pending_stats}"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&database, std::fs::Permissions::from_mode(0o400)).unwrap();
        let ro_stats = orbit_core::adapter::tool_execution::run_tool(
            &runtime,
            "orbit.friction.stats",
            json!({"month": month}),
        )
        .expect("read-only date-filtered stats must succeed with incomplete coverage");
        std::fs::set_permissions(&database, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            ro_stats["by_family"]["grok"],
            json!({"frictions": 1}),
            "{ro_stats}"
        );
        assert!(
            ro_stats["notes"]
                .as_array()
                .is_some_and(|notes| notes.iter().any(|note| {
                    note.as_str()
                        .is_some_and(|text| text.contains("incomplete period coverage"))
                })),
            "{ro_stats}"
        );
    }

    // Ordinary coordinated task reads continue to recover where permitted.
    task::get_task_history(runtime.stored(), &done_task.id).unwrap();
    assert_eq!(journal_state().as_deref(), Some("aborted"));
    assert!(!lease.exists());
    let settled_stats = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.friction.stats",
        json!({"month": month}),
    )
    .expect("settled stats after ordinary recovery");
    assert!(settled_stats.get("notes").is_none(), "{settled_stats}");
    assert_eq!(
        settled_stats["by_family"]["grok"],
        json!({"frictions": 1, "tasks_done": 1, "frictions_per_10_tasks": 10.0}),
        "{settled_stats}"
    );
}

crate::scenario_table!(
    friction_stats_observation,
    friction_stats_reads_a_decided_commit_without_waiting_for_its_bundle_writer,
    date_filtered_friction_stats_uses_settled_done_transitions_and_excludes_others,
    date_filtered_friction_stats_leaves_pending_commit_untouched_and_surfaces_incomplete_coverage,
);

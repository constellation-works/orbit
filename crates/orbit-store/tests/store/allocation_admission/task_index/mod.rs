//! Generated-index observation and publication through composed task backends.

use orbit_store::WorkspaceTaskBackends;
use orbit_store::contract::{TaskDocumentUpdateParams, TaskListFilter, TaskListHydration};
use serde_json::Value;
use std::sync::Mutex;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::{Layer, Registry};

use super::*;

/// Complete one supported write after the reader captured its index rows,
/// before it probes the envelope. This forces the production interleaving
/// without sleeps or exposing private store methods.
struct WriteAtSnapshot(Mutex<Option<Box<dyn FnOnce() + Send>>>);

impl<S: tracing::Subscriber> Layer<S> for WriteAtSnapshot {
    fn on_event(&self, event: &tracing::Event<'_>, _context: Context<'_, S>) {
        if event.metadata().target() == "orbit.store.task_query"
            && event.metadata().fields().field("indexed_tasks").is_some()
        {
            let write = self.0.lock().unwrap().take();
            if let Some(write) = write {
                write();
            }
        }
    }
}

/// Counts `task.yaml` parses: the store opens one span per envelope read.
struct EnvelopeReads(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl<S: tracing::Subscriber> Layer<S> for EnvelopeReads {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _: &tracing::span::Id,
        _: Context<'_, S>,
    ) {
        if attrs.metadata().name() == "task_envelope_read" {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

fn observer(root: &Path) -> WorkspaceTaskBackends {
    orbit_store::CoordinatedWorkspaceBackends::workspace_observational_backends(
        TaskRegistryStore::open_read_only(&task_registry_path(root)).unwrap(),
        PARTITION_ID.into(),
        Store::open_read_only(&root.join("state.sqlite")).unwrap(),
    )
    .unwrap()
    .task
}

fn events(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// A read-only open cannot migrate, so a registry each older ledger version left
/// is read as it stands.
#[test]
fn an_older_ledgered_registry_lists_and_projects_read_only() {
    if !allocation_admission_isolated(
        "task_index::an_older_ledgered_registry_lists_and_projects_read_only",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let task = owner.create_task("Feature work");
    drop(owner);
    let path = task_registry_path(root.path());
    for (left_at, rewind) in [
        (3, "DROP TABLE audit_steps;"),
        (
            2,
            "DROP TABLE task_decision_request_owners; DROP TABLE task_decision_snapshots;",
        ),
        (
            1,
            "DROP INDEX idx_task_bundle_index_workspace_type_created;
             ALTER TABLE task_bundle_index DROP COLUMN task_type;",
        ),
    ] {
        let sql = rusqlite::Connection::open(&path).unwrap();
        sql.execute_batch(&format!(
            "{rewind} DELETE FROM schema_meta WHERE key = 'migration.v000{}';",
            left_at + 1
        ))
        .unwrap();
        drop(sql);

        let read_only = observer(root.path());
        let listed = read_only.task.list_tasks().unwrap();
        assert_eq!(
            listed.iter().map(|task| &task.id).collect::<Vec<_>>(),
            [&task.id],
            "ledger version {left_at}"
        );
        assert!(
            read_only.task.task_defect_filings(None).unwrap().is_empty(),
            "ledger version {left_at}"
        );
        assert!(
            TaskRegistryStore::open_read_only(&path)
                .unwrap()
                .owes_migration(),
            "ledger version {left_at}"
        );
    }
}

/// A pre-ledger v5 registry with action keys predates the index `task_type`
/// column (registry migration 2). Read-only listing and defect projection
/// must work without it: no type is invented and nothing is adopted.
#[test]
fn pre_ledger_v5_registry_without_task_type_lists_and_projects_read_only() {
    if !allocation_admission_isolated(
        "task_index::pre_ledger_v5_registry_without_task_type_lists_and_projects_read_only",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let feature = owner.create_task("Feature work");
    let bug = owner
        .task_store()
        .create_task(TaskCreateParams {
            task_type: orbit_types::task::TaskType::Bug,
            ..task_params("Defect work", &["src/lib.rs"])
        })
        .unwrap();
    drop(owner);

    let path = task_registry_path(root.path());
    let sql = rusqlite::Connection::open(&path).unwrap();
    sql.execute_batch(
        "DROP TABLE task_decision_request_owners; DROP TABLE task_decision_snapshots;
         DROP TABLE schema_meta; DROP TABLE task_envelope_stamps;
         DROP INDEX idx_task_bundle_index_workspace_type_created;
         ALTER TABLE task_bundle_index DROP COLUMN task_type;
         PRAGMA user_version = 5;",
    )
    .unwrap();
    drop(sql);

    let read_only = observer(root.path());
    let mut ordinary = read_only.task.list_tasks().unwrap();
    ordinary.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(
        ordinary.iter().map(|task| &task.id).collect::<Vec<_>>(),
        [&feature.id, &bug.id]
    );
    let bounded = read_only
        .task
        .task_candidates(&TaskListFilter::default(), 1)
        .unwrap();
    assert_eq!(bounded.items.len(), 1);
    assert!(
        read_only.task.task_defect_filings(None).unwrap().is_empty(),
        "an index that never recorded types names no defects"
    );
    drop(read_only);

    let sql = rusqlite::Connection::open(&path).unwrap();
    let columns: Vec<String> = sql
        .prepare("PRAGMA table_info(task_bundle_index)")
        .unwrap()
        .query_map([], |row| row.get(1))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!columns.iter().any(|column| column == "task_type"));
    let ledger: i64 = sql
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'schema_meta'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(ledger, 0, "observation adopts nothing");
}

#[test]
fn read_only_fallback_does_not_suppress_the_next_writer_repair() {
    if !allocation_admission_isolated(
        "task_index::read_only_fallback_does_not_suppress_the_next_writer_repair",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let created = owner.create_task("Index observation");
    let sql = rusqlite::Connection::open(task_registry_path(root.path())).unwrap();
    sql.execute("UPDATE task_bundle_index SET updated_at = 'stale'", [])
        .unwrap();
    let read_only = observer(root.path());
    let log = root.path().join("index.jsonl");
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(Mutex::new(std::fs::File::create(&log).unwrap()))
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);

    for _ in 0..2 {
        let tasks = read_only.task.list_tasks().unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id, created.id);
    }
    assert_eq!(
        sql.query_row("SELECT updated_at FROM task_bundle_index", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap(),
        "stale",
        "observation must leave the generated index untouched"
    );
    let reads = events(&log);
    let scans: Vec<_> = reads
        .iter()
        .filter(|event| event["fields"]["path"] == "bundle_scan")
        .collect();
    assert_eq!(scans.len(), 2, "both stale reads must use bundle fallback");
    assert!(
        scans
            .iter()
            .all(|event| event["fields"]["repair_admitted"] == false)
    );
    assert!(reads.iter().all(|event| event["level"] != "WARN"));

    // Same process, registry and workspace: a read-only gate failure would
    // suppress this repair over the unchanged envelopes (ORB-14851).
    assert_eq!(owner.backends.task.task.list_tasks().unwrap().len(), 1);
    assert_eq!(
        owner
            .registry
            .indexed_task_versions_for_workspace(PARTITION_ID)
            .unwrap()[&created.id],
        created.updated_at.to_rfc3339()
    );
    assert_eq!(read_only.task.list_tasks().unwrap().len(), 1);
    let repaired = events(&log);
    assert_eq!(
        repaired
            .iter()
            .filter(|event| event["fields"]["repair_admitted"] == true)
            .count(),
        1,
        "a writer must still receive its first repair ticket"
    );
    assert_eq!(repaired.last().unwrap()["fields"]["path"], "index");
    assert!(repaired.iter().all(|event| event["level"] != "WARN"));
}

#[test]
fn completed_write_during_freshness_probe_keeps_selection_indexed() {
    if !allocation_admission_isolated(
        "task_index::completed_write_during_freshness_probe_keeps_selection_indexed",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let created = owner.create_task("Concurrent index publication");
    let read_only = observer(root.path());
    let log = root.path().join("index.jsonl");
    let document = owner.backends.task.document.clone();
    let id = created.id.clone();
    let subscriber = Registry::default()
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_writer(Mutex::new(std::fs::File::create(&log).unwrap())),
        )
        .with(WriteAtSnapshot(Mutex::new(Some(Box::new(move || {
            document
                .update_task_document(
                    &id,
                    TaskDocumentUpdateParams {
                        actor: "codex".into(),
                        priority: Some(TaskPriority::Low),
                        tags: Some(vec!["published".into(), "fresh".into()]),
                        ..Default::default()
                    },
                )
                .unwrap();
        })))));
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let tasks = read_only
        .task
        .list_tasks_by_tags(&["published".into(), "fresh".into()])
        .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].id, created.id);
    assert_eq!(tasks[0].priority, TaskPriority::Low);
    let reads = events(&log);
    assert_eq!(
        reads
            .iter()
            .filter(|event| event["fields"]["indexed_tasks"].is_number())
            .count(),
        2
    );
    assert!(reads.iter().any(|event| event["fields"]["path"] == "index"));
    assert!(
        reads
            .iter()
            .all(|event| event["fields"]["path"] != "bundle_scan")
    );
    assert!(reads.iter().all(|event| event["level"] != "WARN"));
}

/// Envelope stamps the registry holds for `PARTITION_ID`. The registry
/// baseline creates the table, so it exists before the first record.
fn recorded_stamps(sql: &rusqlite::Connection) -> i64 {
    sql.query_row(
        "SELECT COUNT(*) FROM task_envelope_stamps WHERE workspace_id = ?1",
        [PARTITION_ID],
        |row| row.get(0),
    )
    .unwrap()
}

/// ORB-15534: a listing's freshness scan recorded its envelope stamps from
/// inside the task boundary, waiting out the registry's busy timeout behind
/// drain writers while every admission queued behind the read. The stamps
/// are a cache: a held write lock skips them, and the next scan records them.
#[test]
fn a_listing_skips_envelope_stamps_while_another_writer_holds_the_registry() {
    if !allocation_admission_isolated(
        "task_index::a_listing_skips_envelope_stamps_while_another_writer_holds_the_registry",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let created = owner.create_task("Stamped while contended");
    let mut sql = rusqlite::Connection::open(task_registry_path(root.path())).unwrap();

    let writer = sql
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let started = Instant::now();
    let tasks = owner.backends.task.task.list_tasks().unwrap();
    let elapsed = started.elapsed();
    writer.rollback().unwrap();

    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].id, created.id);
    let busy_timeout =
        Duration::from_millis(orbit_common::storage::sqlite::DEFAULT_BUSY_TIMEOUT_MS.into());
    assert!(
        elapsed < busy_timeout / 2,
        "the listing must not wait for the registry write lock: took {elapsed:?}"
    );
    assert_eq!(
        recorded_stamps(&sql),
        0,
        "a held write lock skips the stamps"
    );

    assert_eq!(owner.backends.task.task.list_tasks().unwrap().len(), 1);
    assert_eq!(
        recorded_stamps(&sql),
        1,
        "the next scan records the stamp the contended one skipped"
    );
}

/// One selection on a fresh store handle, as a new process makes it: the
/// envelope reads it paid for and how long it took.
fn cold_selection(root: &Path, filter: &TaskListFilter) -> (usize, usize, Duration) {
    let owner = Coordinated::open(root);
    let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let subscriber = Registry::default().with(EnvelopeReads(std::sync::Arc::clone(&reads)));
    let (selected, elapsed) = tracing::subscriber::with_default(subscriber, || {
        let started = Instant::now();
        let selected = owner
            .backends
            .task
            .task
            .task_candidates(filter, usize::MAX)
            .unwrap()
            .items
            .len();
        (selected, started.elapsed())
    });
    (
        selected,
        reads.load(std::sync::atomic::Ordering::Relaxed),
        elapsed,
    )
}

/// Readiness and the backlog snapshot select every open task. On a
/// workspace whose history is mostly closed work, that selection must cost
/// reads of the open tasks, not of the whole history: the generated index
/// answers the status predicate, and the freshness scan accepts recorded
/// envelope stamps without parsing.
#[test]
fn open_task_selection_reads_only_open_envelopes() {
    // OPEN + CLOSED must stay above the 256-row floor of the concurrent stamp
    // scan and CLOSED well above the 100-read bound.
    const CLOSED: usize = 400;
    const OPEN: usize = 20;
    const CHILDREN: usize = 5;
    if !allocation_admission_isolated("task_index::open_task_selection_reads_only_open_envelopes") {
        return;
    }
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let owner = Coordinated::open(root.path());
    let open = (0..OPEN)
        .map(|index| {
            owner.create_task_with_status(
                &format!("Open {index}"),
                &["src/lib.rs"],
                TaskStatus::Backlog,
                None,
            )
        })
        .collect::<Vec<_>>();
    for index in 0..CLOSED {
        // A few closed tasks are children of an open one: the subtree an
        // epic root's inheritance check walks.
        let parent = (index < CHILDREN).then(|| open[0].id.clone());
        owner.create_task_with_status(
            &format!("Closed {index}"),
            &["src/lib.rs"],
            TaskStatus::Done,
            parent,
        );
    }
    // One listing in any process records the envelope stamps every later
    // process accepts without parsing.
    assert_eq!(
        owner.backends.task.task.list_tasks().unwrap().len(),
        OPEN + CLOSED
    );
    drop(owner);

    let open_filter = TaskListFilter {
        statuses: Some(
            TaskStatus::ALL
                .into_iter()
                .filter(|status| !status.is_terminal())
                .collect(),
        ),
        ..TaskListFilter::default()
    };
    let (selected, reads, _) = cold_selection(root.path(), &open_filter);
    assert_eq!(selected, OPEN);
    assert!(
        (OPEN..=100).contains(&reads),
        "the open selection must read the open envelopes and at most 100: read {reads}"
    );
    let (children, child_reads, _) = cold_selection(
        root.path(),
        &TaskListFilter {
            parent_id: Some(open[0].id.clone()),
            ..TaskListFilter::default()
        },
    );
    assert_eq!(children, CHILDREN);
    assert!(
        child_reads <= CHILDREN,
        "a parent's children are selected from the relation index: read {child_reads}"
    );
    // The unfiltered listing readiness used to make reads every envelope:
    // a control that the counter sees each parse.
    let (all, baseline_reads, _) = cold_selection(root.path(), &TaskListFilter::default());
    assert_eq!(all, OPEN + CLOSED);
    assert!(baseline_reads >= OPEN + CLOSED, "read {baseline_reads}");

    // A partition this large stamps its envelopes concurrently. The scan still
    // covers every row, so one out-of-band envelope change is found (ORB-22421).
    let owner = Coordinated::open(root.path());
    let path = owner
        .registry
        .canonical_task_bundle_path(PARTITION_ID, &open[OPEN - 1].id)
        .unwrap()
        .join(TASK_ENVELOPE_FILE_NAME);
    let mut envelope: orbit_types::task::TaskEnvelopeV2 =
        serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    envelope.status = TaskStatus::Done;
    let restored = path.with_extension("restored");
    std::fs::write(&restored, serde_yaml::to_string(&envelope).unwrap()).unwrap();
    std::fs::rename(restored, path).unwrap();
    drop(owner);
    let refused = Coordinated::open(root.path())
        .backends
        .task
        .task
        .task_candidates(&open_filter, usize::MAX);
    assert!(
        matches!(
            &refused,
            Err(orbit_common::OrbitError::TaskBundleCorrupt { task_id, .. })
                if task_id == &open[OPEN - 1].id
        ),
        "the freshness scan must reach the envelope changed behind the index: {:?}",
        refused.map(|page| page.items.len())
    );
}

/// One index row that disagrees with an envelope no writer holds must not
/// send an observational selection to a scan of every bundle: observational
/// reads never repair the index, so on a large workspace each dashboard
/// lock or backlog read paid a whole-workspace scan until an operational
/// read ran (ORB-23727). The stale task is still selected by its envelope.
#[test]
fn observation_reads_a_stale_row_from_its_bundle_without_scanning_the_workspace() {
    const CLOSED: usize = 200;
    const OPEN: usize = 5;
    if !allocation_admission_isolated(
        "task_index::observation_reads_a_stale_row_from_its_bundle_without_scanning_the_workspace",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let open = (0..OPEN)
        .map(|index| {
            owner.create_task_with_status(
                &format!("Open {index}"),
                &["src/lib.rs"],
                TaskStatus::Backlog,
                None,
            )
        })
        .collect::<Vec<_>>();
    for index in 0..CLOSED {
        owner.create_task_with_status(
            &format!("Closed {index}"),
            &["src/lib.rs"],
            TaskStatus::Done,
            None,
        );
    }
    assert_eq!(
        owner.backends.task.task.list_tasks().unwrap().len(),
        OPEN + CLOSED
    );
    drop(owner);
    // The index now claims an open task is done; its envelope says backlog.
    let stale = &open[OPEN / 2].id;
    let sql = rusqlite::Connection::open(task_registry_path(root.path())).unwrap();
    sql.execute(
        "UPDATE task_bundle_index SET status = 'done' WHERE task_id = ?1",
        [stale],
    )
    .unwrap();

    let open_filter = TaskListFilter {
        statuses: Some(vec![TaskStatus::Backlog]),
        ..TaskListFilter::default()
    };
    let read_only = observer(root.path());
    let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let subscriber = Registry::default().with(EnvelopeReads(std::sync::Arc::clone(&reads)));
    let selected = tracing::subscriber::with_default(subscriber, || {
        read_only
            .task
            .observe_task_candidates(&open_filter, usize::MAX)
            .unwrap()
    });
    let mut expected = open.iter().collect::<Vec<_>>();
    expected.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    let expected = expected
        .into_iter()
        .map(|task| task.id.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        selected
            .items
            .iter()
            .map(|task| task.id.clone())
            .collect::<Vec<_>>(),
        expected,
        "the stale task is selected by its envelope, in listing order"
    );
    assert_eq!(selected.total, OPEN);
    let reads = reads.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        reads <= 4 * OPEN,
        "a stale row must cost its own bundle, not a scan of all {} tasks: read {reads}",
        OPEN + CLOSED
    );
    assert_eq!(
        sql.query_row(
            "SELECT status FROM task_bundle_index WHERE task_id = ?1",
            [stale],
            |row| row.get::<_, String>(0)
        )
        .unwrap(),
        "done",
        "observation must leave the generated index untouched"
    );
}

/// ORB-31415: when one task's index row disagrees with its envelope, a
/// coordinated listing (`orbit task list` / `orbit.task.list`) must return the
/// same rows, order and totals as a clean index while reading at most the
/// disagreeing bundle rather than scanning the whole workspace.
#[test]
fn coordinated_listing_reads_a_stale_row_from_its_bundle_without_scanning_the_workspace() {
    const CLOSED: usize = 200;
    const OPEN: usize = 5;
    if !allocation_admission_isolated(
        "task_index::coordinated_listing_reads_a_stale_row_from_its_bundle_without_scanning_the_workspace",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let open = (0..OPEN)
        .map(|index| {
            owner.create_task_with_status(
                &format!("Open {index}"),
                &["src/lib.rs"],
                TaskStatus::Backlog,
                None,
            )
        })
        .collect::<Vec<_>>();
    for index in 0..CLOSED {
        owner.create_task_with_status(
            &format!("Closed {index}"),
            &["src/lib.rs"],
            TaskStatus::Done,
            None,
        );
    }
    let default_filter = TaskListFilter {
        terminal_last: true,
        ..TaskListFilter::default()
    };
    let backlog_filter = TaskListFilter {
        statuses: Some(vec![TaskStatus::Backlog]),
        ..TaskListFilter::default()
    };
    let tasks = &owner.backends.task.task;
    let clean_default = tasks
        .query_task_rows(&default_filter, 50, None, TaskListHydration::EnvelopeOnly)
        .unwrap();
    let clean_backlog = tasks
        .query_task_rows(&backlog_filter, 50, None, TaskListHydration::EnvelopeOnly)
        .unwrap();
    let clean_full = tasks
        .query_task_rows(&default_filter, 10, None, TaskListHydration::Full)
        .unwrap();

    let ids_of = |page: &orbit_store::contract::TaskPage| {
        page.items
            .iter()
            .map(|row| row.task.id.clone())
            .collect::<Vec<_>>()
    };

    let stale = &open[OPEN / 2].id;
    let sql = rusqlite::Connection::open(task_registry_path(root.path())).unwrap();
    let bundle_reads = |op: &dyn Fn() -> orbit_store::contract::TaskPage| {
        let before = orbit_store::test_support::listing_bundle_reads();
        let page = op();
        (
            page,
            orbit_store::test_support::listing_bundle_reads() - before,
        )
    };

    // 1. Default listing (`terminal_last: true`, compact): reads only the 1 stale bundle.
    sql.execute(
        "UPDATE task_bundle_index SET status = 'done' WHERE task_id = ?1",
        [stale],
    )
    .unwrap();
    let (page, reads) = bundle_reads(&|| {
        tasks
            .query_task_rows(&default_filter, 50, None, TaskListHydration::EnvelopeOnly)
            .unwrap()
    });
    assert_eq!(
        reads,
        1,
        "default listing must read only the 1 stale bundle, not all {} tasks",
        OPEN + CLOSED
    );
    assert_eq!(ids_of(&page), ids_of(&clean_default));
    assert_eq!(page.total, clean_default.total);
    assert_eq!(
        page.total_without_cursor,
        clean_default.total_without_cursor
    );

    // 2. `--status backlog` listing: reads only the 1 stale bundle after making it stale again.
    sql.execute(
        "UPDATE task_bundle_index SET status = 'done' WHERE task_id = ?1",
        [stale],
    )
    .unwrap();
    let (page, reads) = bundle_reads(&|| {
        tasks
            .query_task_rows(&backlog_filter, 50, None, TaskListHydration::EnvelopeOnly)
            .unwrap()
    });
    assert_eq!(
        reads,
        1,
        "status-filtered listing must read only the 1 stale bundle, not all {} tasks",
        OPEN + CLOSED
    );
    assert_eq!(ids_of(&page), ids_of(&clean_backlog));
    assert_eq!(page.total, clean_backlog.total);
    assert_eq!(
        page.total_without_cursor,
        clean_backlog.total_without_cursor
    );

    // 3. Full hydration (`orbit task list` CLI shape, limit 10): reads 1 stale
    // bundle + at most 10 page rows.
    sql.execute(
        "UPDATE task_bundle_index SET status = 'done' WHERE task_id = ?1",
        [stale],
    )
    .unwrap();
    let (page, reads) = bundle_reads(&|| {
        tasks
            .query_task_rows(&default_filter, 10, None, TaskListHydration::Full)
            .unwrap()
    });
    assert!(
        reads <= 1 + 10,
        "full-hydrated listing must read at most the stale bundle plus the 10 page rows, got {reads}"
    );
    assert_eq!(ids_of(&page), ids_of(&clean_full));
    assert_eq!(page.total, clean_full.total);
    assert_eq!(
        sql.query_row(
            "SELECT status FROM task_bundle_index WHERE task_id = ?1",
            [stale],
            |row| row.get::<_, String>(0)
        )
        .unwrap(),
        "backlog",
        "partial repair restored the stale index row"
    );
}

/// ORB-31855: when dependency targets have unrepaired stale bundle envelopes
/// (observational listings or read-only registries that cannot repair SQLite),
/// `query_task_rows`, `query_task_row_pages`, and `observe_task_rows` overlay
/// those stale envelope statuses onto `page.status_by_id` before evaluating
/// `--ready` predicates and still apply `satisfy_completed_archived_dependencies`
/// when an override status is `archived`.
#[test]
fn listing_overlays_unrepaired_stale_dependency_statuses_including_archived_satisfaction() {
    const CLOSED: usize = 200;
    if !allocation_admission_isolated(
        "task_index::listing_overlays_unrepaired_stale_dependency_statuses_including_archived_satisfaction",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    for index in 0..CLOSED {
        owner.create_task_with_status(
            &format!("Closed {index}"),
            &["src/lib.rs"],
            TaskStatus::Done,
            None,
        );
    }

    let create_dep_task = |title: &str, deps: Vec<String>| {
        owner
            .task_store()
            .create_task(TaskCreateParams {
                dependencies: deps,
                status: TaskStatus::Backlog,
                ..task_params(title, &["src/dep.rs"])
            })
            .expect("create task")
    };
    let commit_status = |task_id: &str, from: TaskStatus, to: TaskStatus| {
        owner
            .backends
            .commit_boundary
            .commit_task_transition(&orbit_store::contract::TaskCoordinationCommitParams {
                task_id: task_id.to_string(),
                actor: "codex".into(),
                expected_status: vec![from],
                status: Some(to),
                ..orbit_store::contract::TaskCoordinationCommitParams::default()
            })
            .expect("commit transition");
    };

    // 1. Stale `done` target whose SQLite row still says `in-progress`.
    let b_done = create_dep_task("B done", Vec::new());
    commit_status(&b_done.id, TaskStatus::Backlog, TaskStatus::InProgress);
    commit_status(&b_done.id, TaskStatus::InProgress, TaskStatus::Done);
    let a_done = create_dep_task("A blocked by B done", vec![b_done.id.clone()]);

    // 2. Stale `archived` target that completed `done` before archiving,
    //    whose SQLite row still says `in-progress`.
    let b_arch_done = create_dep_task("B archived after done", Vec::new());
    commit_status(&b_arch_done.id, TaskStatus::Backlog, TaskStatus::InProgress);
    commit_status(&b_arch_done.id, TaskStatus::InProgress, TaskStatus::Done);
    commit_status(&b_arch_done.id, TaskStatus::Done, TaskStatus::Archived);
    let a_arch_done = create_dep_task(
        "A blocked by B archived after done",
        vec![b_arch_done.id.clone()],
    );

    // 3. Stale `archived` target that never reached `done`, whose SQLite row
    //    falsely says `done`.
    let b_arch_backlog = create_dep_task("B archived from backlog", Vec::new());
    commit_status(
        &b_arch_backlog.id,
        TaskStatus::Backlog,
        TaskStatus::Archived,
    );
    let a_arch_backlog = create_dep_task(
        "A blocked by B archived from backlog",
        vec![b_arch_backlog.id.clone()],
    );

    let backlog_filter = TaskListFilter {
        statuses: Some(vec![TaskStatus::Backlog]),
        ..TaskListFilter::default()
    };
    let read_only = observer(root.path());
    // Warm index stamps before tampering SQLite.
    read_only
        .task
        .observe_task_rows(&backlog_filter, 50, None, TaskListHydration::EnvelopeOnly)
        .unwrap();

    let sql = rusqlite::Connection::open(task_registry_path(root.path())).unwrap();
    sql.execute(
        "UPDATE task_bundle_index SET status = 'in-progress' WHERE task_id = ?1",
        [&b_done.id],
    )
    .unwrap();
    sql.execute(
        "UPDATE task_bundle_index SET status = 'in-progress' WHERE task_id = ?1",
        [&b_arch_done.id],
    )
    .unwrap();
    sql.execute(
        "UPDATE task_bundle_index SET status = 'done' WHERE task_id = ?1",
        [&b_arch_backlog.id],
    )
    .unwrap();

    let ready_residual =
        |task: &orbit_types::task::Task,
         statuses: &std::collections::BTreeMap<String, TaskStatus>| {
            let reference_index =
                orbit_types::task::TaskReferenceIndex::from_status_index(statuses);
            orbit_types::task::task_dependencies_ready_with_index(task, statuses, &reference_index)
        };
    let bundle_reads = |op: &dyn Fn() -> orbit_store::contract::TaskPage| {
        let before = orbit_store::test_support::listing_bundle_reads();
        let page = op();
        (
            page,
            orbit_store::test_support::listing_bundle_reads() - before,
        )
    };

    for hydration in [TaskListHydration::EnvelopeOnly, TaskListHydration::Full] {
        // 3 stale bundles + at most 3 backlog bundles when Full, never all 200+ tasks.
        let max_reads = match hydration {
            TaskListHydration::EnvelopeOnly => 3,
            TaskListHydration::Full => 6,
        };
        let pages = [
            bundle_reads(&|| {
                read_only
                    .task
                    .observe_task_rows(&backlog_filter, 50, Some(&ready_residual), hydration)
                    .unwrap()
            }),
            bundle_reads(&|| {
                read_only
                    .task
                    .query_task_rows(&backlog_filter, 50, Some(&ready_residual), hydration)
                    .unwrap()
            }),
            bundle_reads(&|| {
                read_only
                    .task
                    .query_task_row_pages(
                        &[(backlog_filter.clone(), 50)],
                        Some(&ready_residual),
                        hydration,
                    )
                    .unwrap()
                    .pop()
                    .unwrap()
            }),
        ];
        for (page, reads) in pages {
            assert!(
                reads <= max_reads,
                "stale overlay must not scan all {} tasks (got {reads} reads)",
                CLOSED + 6
            );
            assert_eq!(page.status_by_id.get(&b_done.id), Some(&TaskStatus::Done));
            assert_eq!(
                page.status_by_id.get(&b_arch_done.id),
                Some(&TaskStatus::Done),
                "archived override that completed `done` first must satisfy dependencies"
            );
            assert_eq!(
                page.status_by_id.get(&b_arch_backlog.id),
                Some(&TaskStatus::Archived),
                "archived override that never completed `done` must stay archived"
            );
            let ready_ids = page
                .items
                .iter()
                .map(|row| row.task.id.as_str())
                .collect::<Vec<_>>();
            assert!(ready_ids.contains(&a_done.id.as_str()));
            assert!(ready_ids.contains(&a_arch_done.id.as_str()));
            assert!(!ready_ids.contains(&a_arch_backlog.id.as_str()));
            assert_eq!(page.total, 2);
        }
    }

    // Read-only paths left SQLite untouched.
    assert_eq!(
        sql.query_row(
            "SELECT status FROM task_bundle_index WHERE task_id = ?1",
            [&b_done.id],
            |row| row.get::<_, String>(0)
        )
        .unwrap(),
        "in-progress"
    );

    // Incomplete index (usable == None) on read-only paths also overlays
    // scanned bundle envelopes onto status_by_id without SQLite repair.
    sql.execute(
        "DELETE FROM task_bundle_index WHERE task_id = ?1",
        [&b_done.id],
    )
    .unwrap();
    for page in [
        read_only
            .task
            .observe_task_rows(
                &backlog_filter,
                50,
                Some(&ready_residual),
                TaskListHydration::EnvelopeOnly,
            )
            .unwrap(),
        read_only
            .task
            .query_task_rows(
                &backlog_filter,
                50,
                Some(&ready_residual),
                TaskListHydration::EnvelopeOnly,
            )
            .unwrap(),
        read_only
            .task
            .query_task_row_pages(
                &[(backlog_filter.clone(), 50)],
                Some(&ready_residual),
                TaskListHydration::EnvelopeOnly,
            )
            .unwrap()
            .pop()
            .unwrap(),
    ] {
        assert_eq!(page.status_by_id.get(&b_done.id), Some(&TaskStatus::Done));
        assert_eq!(
            page.status_by_id.get(&b_arch_done.id),
            Some(&TaskStatus::Done)
        );
        assert_eq!(
            page.status_by_id.get(&b_arch_backlog.id),
            Some(&TaskStatus::Archived)
        );
        let ready_ids = page
            .items
            .iter()
            .map(|row| row.task.id.as_str())
            .collect::<Vec<_>>();
        assert!(ready_ids.contains(&a_done.id.as_str()));
        assert!(ready_ids.contains(&a_arch_done.id.as_str()));
        assert!(!ready_ids.contains(&a_arch_backlog.id.as_str()));
    }
}

/// A restored envelope can move a child without changing scalar metadata.
/// Both observation and repair must find it before narrowing by parent.
#[test]
fn parent_selection_detects_relation_only_envelope_changes() {
    if !allocation_admission_isolated(
        "task_index::parent_selection_detects_relation_only_envelope_changes",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let first = owner.create_task("Original parent");
    let second = owner.create_task("Restored parent");
    let child = owner.create_task_with_status(
        "Restored child",
        &["src/child.rs"],
        TaskStatus::Done,
        Some(first.id.clone()),
    );
    owner.backends.task.task.list_tasks().unwrap();
    let path = owner
        .registry
        .canonical_task_bundle_path(PARTITION_ID, &child.id)
        .unwrap()
        .join(TASK_ENVELOPE_FILE_NAME);
    let mut envelope: orbit_types::task::TaskEnvelopeV2 =
        serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let old_row = owner
        .registry
        .indexed_task_rows_for_workspace(PARTITION_ID)
        .unwrap()[&child.id]
        .clone();
    for relation in &mut envelope.relations {
        if relation.relation_type == orbit_types::task::TaskRelationType::ChildOf {
            relation.target = second.id.clone();
        }
    }
    assert_eq!(envelope.updated_at, child.updated_at);
    let restored = path.with_extension("restored");
    std::fs::write(&restored, serde_yaml::to_string(&envelope).unwrap()).unwrap();
    std::fs::rename(restored, path).unwrap();
    assert!(!old_row.matches(&envelope));

    let filter = TaskListFilter {
        parent_id: Some(second.id.clone()),
        ..Default::default()
    };
    let read_only = observer(root.path());
    for _ in 0..2 {
        let selected = read_only.task.task_candidates(&filter, 1).unwrap();
        assert_eq!(selected.total, 1);
        assert_eq!(selected.items[0].id, child.id);
    }
    assert_eq!(
        owner
            .registry
            .indexed_task_rows_for_workspace(PARTITION_ID)
            .unwrap()[&child.id],
        old_row,
        "observation leaves the stale projection untouched"
    );
    let selected = owner
        .backends
        .task
        .task
        .task_candidates(&filter, 1)
        .unwrap();
    assert_eq!(selected.items[0].id, child.id);
    let repaired = owner
        .registry
        .indexed_task_rows_for_workspace(PARTITION_ID)
        .unwrap();
    assert!(repaired[&child.id].matches(&envelope));
    assert_ne!(repaired[&child.id].fingerprint(), old_row.fingerprint());
    assert_eq!(
        read_only
            .task
            .task_candidates(
                &TaskListFilter {
                    parent_id: Some(first.id),
                    ..Default::default()
                },
                1
            )
            .unwrap()
            .total,
        0
    );
}

/// Proofs from before parent validation must cost a new envelope parse,
/// even when the file and scalar index row have not changed.
#[test]
fn older_envelope_proofs_are_reparsed_before_parent_selection() {
    if !allocation_admission_isolated(
        "task_index::older_envelope_proofs_are_reparsed_before_parent_selection",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let parent = owner.create_task("Parent");
    let child = owner.create_task_with_status(
        "Child",
        &["src/child.rs"],
        TaskStatus::Done,
        Some(parent.id.clone()),
    );
    owner.backends.task.task.list_tasks().unwrap();
    let rows = owner
        .registry
        .indexed_task_rows_for_workspace(PARTITION_ID)
        .unwrap();
    let sql = rusqlite::Connection::open(task_registry_path(root.path())).unwrap();
    for (id, row) in rows {
        // The legacy proof covered exactly these six fields, never parents.
        let tags = row.tags.iter().cloned().collect::<Vec<_>>().join("\u{1f}");
        let legacy = [
            row.status.as_str(),
            row.priority.as_str(),
            row.job_run_id.as_deref().unwrap_or(""),
            row.created_at.as_str(),
            row.updated_at.as_str(),
            tags.as_str(),
        ]
        .join("\u{1e}");
        assert_eq!(
            sql.execute(
                "UPDATE task_envelope_stamps SET fingerprint = ?1 WHERE task_id = ?2",
                rusqlite::params![legacy, id],
            )
            .unwrap(),
            1
        );
    }
    drop(owner);
    let (selected, reads, _) = cold_selection(
        root.path(),
        &TaskListFilter {
            parent_id: Some(parent.id),
            ..Default::default()
        },
    );
    assert_eq!(selected, 1);
    assert!(
        reads >= 2,
        "legacy proofs must reparse both envelopes: read {reads}"
    );
    let owner = Coordinated::open(root.path());
    let proofs = owner
        .registry
        .envelope_stamps_for_workspace(PARTITION_ID)
        .unwrap();
    let rows = owner
        .registry
        .indexed_task_rows_for_workspace(PARTITION_ID)
        .unwrap();
    assert_eq!(proofs[&child.id].fingerprint, rows[&child.id].fingerprint());
}

/// ORB-20861: a host crash can lose a commit lease's unsynced name while
/// its committed journal decision survives and its history is unapplied.
/// Observation must never expose the old sidecars as settled: a read-only
/// composition refuses recovery-required state, a writable observation
/// replays the decision, and a normal coordinated reopen is the control.
#[test]
fn observation_fences_a_committed_decision_whose_lease_was_lost() {
    if !allocation_admission_isolated(
        "task_index::observation_fences_a_committed_decision_whose_lease_was_lost",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let created = owner.create_task("Lost lease observation");
    let task_id = created.id.clone();
    let bundle = owner.bundle_path(&task_id);
    let events_path = bundle.join(TASK_EVENTS_FILE_NAME);
    let events_before = std::fs::read(&events_path).unwrap();
    let history_before = owner
        .backends
        .task
        .history
        .get_task_history(&task_id)
        .unwrap()
        .unwrap()
        .len();

    // A real coordinated transition, fully applied.
    owner
        .backends
        .commit_boundary
        .commit_task_transition(&orbit_store::contract::TaskCoordinationCommitParams {
            task_id: task_id.clone(),
            actor: "test".into(),
            append_history: vec![orbit_types::task::TaskHistoryEntry {
                actor: None,
                at: Utc::now(),
                by: "test".into(),
                event: "lost_lease_observation_probe".into(),
                note: Some("committed before its apply was lost".into()),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: None,
                surface: None,
                caller: None,
            }],
            ..Default::default()
        })
        .unwrap();
    let expected = owner
        .backends
        .task
        .history
        .get_task_history(&task_id)
        .unwrap()
        .unwrap();
    assert_eq!(expected.len(), history_before + 1);

    // Reconstruct exactly the persisted post-Decide/pre-Apply state: the
    // original events, the real intent marked committed again, no lease.
    std::fs::write(&events_path, &events_before).unwrap();
    let sql = rusqlite::Connection::open(root.path().join("state.sqlite")).unwrap();
    assert_eq!(
        sql.execute(
            "UPDATE task_commit_journal SET state = 'committed', applied_at = NULL \
             WHERE task_id = ?1 AND state = 'applied'",
            [&task_id],
        )
        .unwrap(),
        1,
        "the applied decision is marked committed again"
    );
    let lease_dir = bundle.parent().unwrap().join(".task-commit-applying");
    if lease_dir.exists() {
        assert_eq!(
            std::fs::read_dir(&lease_dir).unwrap().count(),
            0,
            "no lease name survives"
        );
    }
    drop(sql);
    drop(owner);

    // A genuinely read-only observer refuses, and leaves the state untouched.
    let refused = orbit_store::CoordinatedWorkspaceBackends::workspace_observational_backends(
        TaskRegistryStore::open_read_only(&task_registry_path(root.path())).unwrap(),
        PARTITION_ID.into(),
        Store::open_read_only(&root.path().join("state.sqlite")).unwrap(),
    );
    let error = match refused {
        Ok(_) => panic!("read-only observation must refuse recovery-required state"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("awaiting recovery"),
        "the refusal names the owed recovery: {error}"
    );
    assert_eq!(
        std::fs::read(&events_path).unwrap(),
        events_before,
        "the refusal does not apply the decision itself"
    );

    // A writable observation replays the decision before exposing history.
    let writable = orbit_store::CoordinatedWorkspaceBackends::workspace_observational_backends(
        registry_at(root.path()),
        PARTITION_ID.into(),
        Store::open(&root.path().join("state.sqlite")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        writable
            .task
            .history
            .get_task_history(&task_id)
            .unwrap()
            .unwrap(),
        expected,
        "writable observation exposes the replayed history, not the old sidecar"
    );
    drop(writable);

    // Positive control: a normal writable reopen sees the same history and
    // the journal is settled.
    let reopened = Coordinated::open(root.path());
    assert_eq!(
        reopened
            .backends
            .task
            .history
            .get_task_history(&task_id)
            .unwrap()
            .unwrap(),
        expected
    );
    let sql = rusqlite::Connection::open(root.path().join("state.sqlite")).unwrap();
    assert_eq!(
        sql.query_row(
            "SELECT COUNT(*) FROM task_commit_journal \
             WHERE task_id = ?1 AND state IN ('prepared', 'committed')",
            [&task_id],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0,
        "the replay settles the journal"
    );
}

#[test]
fn residual_continuation_counts_before_cursor_on_index_and_scan() {
    if !allocation_admission_isolated(
        "task_index::residual_continuation_counts_before_cursor_on_index_and_scan",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    for title in ["keep one", "drop", "keep two"] {
        owner.create_task(title);
    }
    let backend = &owner.backends.task.task;
    for selective in [false, true] {
        let predicate =
            |task: &orbit_types::task::Task, _: &std::collections::BTreeMap<String, TaskStatus>| {
                !selective || task.title.starts_with("keep")
            };
        let first = backend
            .query_task_rows(
                &TaskListFilter::default(),
                1,
                Some(&predicate),
                TaskListHydration::Full,
            )
            .unwrap();
        let row = &first.items[0].task;
        let filter = TaskListFilter {
            scan_before: Some((row.created_at, row.id.clone())),
            ..Default::default()
        };
        let indexed = backend
            .query_task_rows(&filter, 10, Some(&predicate), TaskListHydration::Full)
            .unwrap();
        assert_eq!(indexed.total_without_cursor, if selective { 2 } else { 3 });
        assert_eq!(indexed.total, indexed.total_without_cursor - 1);
        let sql = rusqlite::Connection::open(task_registry_path(root.path())).unwrap();
        sql.execute("UPDATE task_bundle_index SET updated_at = 'stale'", [])
            .unwrap();
        let scan = observer(root.path())
            .task
            .query_task_rows(&filter, 10, Some(&predicate), TaskListHydration::Full)
            .unwrap();
        assert_eq!(
            (scan.total, scan.total_without_cursor),
            (indexed.total, indexed.total_without_cursor)
        );
        assert_eq!(
            scan.items.iter().map(|r| &r.task.id).collect::<Vec<_>>(),
            indexed.items.iter().map(|r| &r.task.id).collect::<Vec<_>>()
        );
    }
}

#[test]
fn batched_pages_fall_back_per_page_when_the_index_is_incomplete() {
    if !allocation_admission_isolated(
        "task_index::batched_pages_fall_back_per_page_when_the_index_is_incomplete",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let mut backlog = Vec::new();
    for index in 0..3 {
        backlog.push(owner.create_task_with_status(
            &format!("Backlog {index}"),
            &["src/lib.rs"],
            TaskStatus::Backlog,
            None,
        ));
    }
    let proposed =
        owner.create_task_with_status("Proposed", &["src/lib.rs"], TaskStatus::Proposed, None);
    let backend = &owner.backends.task.task;
    let pages = [TaskStatus::Proposed, TaskStatus::Done, TaskStatus::Backlog]
        .map(|status| {
            (
                TaskListFilter {
                    statuses: Some(vec![status]),
                    ..TaskListFilter::default()
                },
                2,
            )
        })
        .to_vec();
    let answer = |pages: Vec<orbit_store::contract::TaskPage>| {
        pages
            .into_iter()
            .map(|page| {
                (
                    page.items
                        .into_iter()
                        .map(|row| row.task.id)
                        .collect::<Vec<_>>(),
                    page.total,
                    page.total_without_cursor,
                )
            })
            .collect::<Vec<_>>()
    };
    let unbatched = answer(
        pages
            .iter()
            .map(|(filter, limit)| {
                backend
                    .query_task_rows(filter, *limit, None, TaskListHydration::Full)
                    .unwrap()
            })
            .collect(),
    );
    assert_eq!(
        unbatched,
        vec![
            (vec![proposed.id.clone()], 1, 1),
            (vec![], 0, 0),
            (vec![backlog[2].id.clone(), backlog[1].id.clone()], 3, 3),
        ]
    );
    // An index missing a registered task's row cannot serve the batch.
    let sql = rusqlite::Connection::open(task_registry_path(root.path())).unwrap();
    sql.execute(
        "DELETE FROM task_bundle_index WHERE task_id = ?1",
        [&backlog[1].id],
    )
    .unwrap();
    let batched = backend
        .query_task_row_pages(&pages, None, TaskListHydration::Full)
        .unwrap();
    assert_eq!(
        answer(batched),
        unbatched,
        "the fallback answers every page"
    );
    let indexed: i64 = sql
        .query_row(
            "SELECT COUNT(*) FROM task_bundle_index WHERE task_id = ?1",
            [&backlog[1].id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(indexed, 1, "the fallback repaired the index");
    let batched = backend
        .query_task_row_pages(&pages, None, TaskListHydration::Full)
        .unwrap();
    assert_eq!(
        answer(batched),
        unbatched,
        "the repaired index serves the batch"
    );
}

#[test]
fn partial_stale_repair_holds_bundle_lock_across_index_update() {
    if !allocation_admission_isolated(
        "task_index::partial_stale_repair_holds_bundle_lock_across_index_update",
    ) {
        return;
    }
    use orbit_common::fs::io::try_with_exclusive_file_lock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Barrier, mpsc};

    struct PauseBetweenBundleReadAndRepair {
        armed: AtomicBool,
        entered: Mutex<Option<mpsc::Sender<()>>>,
        proceed: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl<S> Layer<S> for PauseBetweenBundleReadAndRepair
    where
        S: tracing::Subscriber + for<'lookup> tracing_subscriber::registry::LookupSpan<'lookup>,
    {
        fn on_close(&self, id: tracing::span::Id, ctx: Context<'_, S>) {
            let Some(span) = ctx.span(&id) else {
                return;
            };
            if span.name() != "task_bundle_lightweight_read"
                || !self.armed.swap(false, Ordering::SeqCst)
            {
                return;
            }
            if let Some(tx) = self.entered.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = self.proceed.lock().unwrap().take() {
                let _ = rx.recv();
            }
        }
    }

    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let stale =
        owner.create_task_with_status("Stale target", &["src/lib.rs"], TaskStatus::Backlog, None);
    owner.create_task_with_status("Control", &["src/lib.rs"], TaskStatus::Done, None);
    owner
        .task_store()
        .query_task_rows(
            &TaskListFilter::default(),
            50,
            None,
            TaskListHydration::EnvelopeOnly,
        )
        .unwrap();

    // Make `stale` disagree with SQLite while keeping the row count intact so
    // the listing routes through `resolve_override_envelopes` partial repair.
    let sql = rusqlite::Connection::open(task_registry_path(root.path())).unwrap();
    sql.execute(
        "UPDATE task_bundle_index SET status = 'done' WHERE task_id = ?1",
        [&stale.id],
    )
    .unwrap();

    let lock_target = orbit_store::test_support::bundle_lock_target(&owner.bundle_path(&stale.id));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (proceed_tx, proceed_rx) = mpsc::channel();
    let layer = PauseBetweenBundleReadAndRepair {
        armed: AtomicBool::new(true),
        entered: Mutex::new(Some(entered_tx)),
        proceed: Mutex::new(Some(proceed_rx)),
    };
    let dispatch = tracing::Dispatch::new(Registry::default().with(layer));

    let writer_owner = Coordinated::open(root.path());
    let writer_ready = Barrier::new(2);

    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            tracing::dispatcher::with_default(&dispatch, || {
                owner
                    .task_store()
                    .query_task_rows(
                        &TaskListFilter::default(),
                        50,
                        None,
                        TaskListHydration::EnvelopeOnly,
                    )
                    .unwrap()
            })
        });

        entered_rx.recv().unwrap();

        // The listing thread must still hold the shared bundle lock across the
        // window between reading the bundle and updating SQLite, so no
        // `with_task_lock` writer can acquire the exclusive lock in between.
        let probe =
            try_with_exclusive_file_lock(&lock_target, "probe lock", || Ok::<_, OrbitError>(()))
                .unwrap();

        let writer = scope.spawn(|| {
            writer_ready.wait();
            writer_owner
                .backends
                .task
                .document
                .update_task_document(
                    &stale.id,
                    TaskDocumentUpdateParams {
                        actor: "operator".to_string(),
                        priority: Some(TaskPriority::Low),
                        tags: Some(vec!["updated".to_string()]),
                        ..Default::default()
                    },
                )
                .unwrap()
        });

        writer_ready.wait();
        proceed_tx.send(()).unwrap();

        reader.join().unwrap();
        writer.join().unwrap();
        assert!(
            probe.is_none(),
            "shared bundle lock must remain held between bundle read and SQLite index update"
        );
    });

    let (status, priority): (String, String) = sql
        .query_row(
            "SELECT status, priority FROM task_bundle_index WHERE task_id = ?1",
            [&stale.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(status, "backlog");
    assert_eq!(
        priority, "low",
        "partial stale repair must not clobber the newer concurrent write"
    );

    let updated = owner
        .task_store()
        .list_tasks_by_tags(&["updated".to_string()])
        .unwrap();
    assert_eq!(
        updated.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        vec![stale.id.as_str()]
    );
    let stale_tagged = owner
        .task_store()
        .list_tasks_by_tags(&["task-artifacts".to_string()])
        .unwrap();
    assert!(!stale_tagged.iter().any(|t| t.id == stale.id));
}

#[test]
fn stale_unrepairable_row_isolates_healthy_siblings_and_suppresses_retries() {
    if !allocation_admission_isolated(
        "task_index::stale_unrepairable_row_isolates_healthy_siblings_and_suppresses_retries",
    ) {
        return;
    }
    use orbit_types::task::{TaskRelation, TaskRelationType};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct CountStoreWarnings(Arc<AtomicU64>);
    impl<S: tracing::Subscriber> Layer<S> for CountStoreWarnings {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            let metadata = event.metadata();
            if *metadata.level() == tracing::Level::WARN
                && metadata.target() == "orbit.store.task_v2"
            {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    let store_warnings = |op: &dyn Fn() -> orbit_store::contract::TaskPage| {
        let count = Arc::new(AtomicU64::new(0));
        let dispatch = tracing::Dispatch::new(
            Registry::default().with(CountStoreWarnings(Arc::clone(&count))),
        );
        let value = tracing::dispatcher::with_default(&dispatch, op);
        (value, count.load(Ordering::SeqCst))
    };

    const PEER_PARTITION: &str = "orbit-peer-123456";
    let child_of = |target: &str| TaskRelation {
        relation_type: TaskRelationType::ChildOf,
        target: target.to_string(),
        regression: None,
    };
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let other = Coordinated::open_bound(root.path(), PEER_PARTITION, None);

    let healthy_before = owner
        .create_task_with_status("Healthy before", &["src/lib.rs"], TaskStatus::Backlog, None)
        .id;
    let source = owner
        .create_task_with_status("Cyclic", &["src/lib.rs"], TaskStatus::Done, None)
        .id;
    let healthy_after = owner
        .create_task_with_status("Healthy after", &["src/lib.rs"], TaskStatus::Backlog, None)
        .id;
    let in_progress = owner
        .create_task_with_status("Active", &["src/lib.rs"], TaskStatus::InProgress, None)
        .id;

    // No write admits a relation cycle, so the source's closing edge goes into
    // its envelope directly.
    let peer = other
        .task_store()
        .create_task(TaskCreateParams {
            relations: vec![child_of(&source)],
            ..task_params("Cyclic peer", &["src/lib.rs"])
        })
        .unwrap()
        .id;
    let envelope_path = owner
        .registry
        .find_task_binding(&source)
        .unwrap()
        .unwrap()
        .canonical_path
        .join(TASK_ENVELOPE_FILE_NAME);
    let write_relations = |relations: Vec<TaskRelation>| {
        let mut envelope: TaskEnvelopeV2 =
            serde_yaml::from_slice(&std::fs::read(&envelope_path).unwrap()).unwrap();
        envelope.relations = relations;
        std::fs::write(&envelope_path, serde_yaml::to_string(&envelope).unwrap()).unwrap();
    };
    write_relations(vec![child_of(&peer)]);

    // Keep all rows in `task_bundle_index` so `validate_index_tolerating_stale`
    // routes all three stale rows through `usable.stale`, with `source`
    // flanked by two healthy stale siblings.
    let sql = rusqlite::Connection::open(task_registry_path(root.path())).unwrap();
    for id in [&healthy_before, &source, &healthy_after] {
        sql.execute(
            "UPDATE task_bundle_index SET status = 'proposed' WHERE task_id = ?1",
            [id],
        )
        .unwrap();
    }

    let count = Arc::new(AtomicU64::new(0));
    let dispatch =
        tracing::Dispatch::new(Registry::default().with(CountStoreWarnings(Arc::clone(&count))));
    let pages = tracing::dispatcher::with_default(&dispatch, || {
        owner
            .task_store()
            .query_task_row_pages(
                &[
                    (
                        TaskListFilter {
                            statuses: Some(vec![TaskStatus::Backlog]),
                            ..Default::default()
                        },
                        50,
                    ),
                    (
                        TaskListFilter {
                            statuses: Some(vec![TaskStatus::Done]),
                            ..Default::default()
                        },
                        50,
                    ),
                    (
                        TaskListFilter {
                            statuses: Some(vec![TaskStatus::InProgress]),
                            ..Default::default()
                        },
                        50,
                    ),
                ],
                None,
                TaskListHydration::EnvelopeOnly,
            )
            .unwrap()
    });
    assert_eq!(
        pages[0]
            .items
            .iter()
            .map(|r| r.task.id.as_str())
            .collect::<Vec<_>>(),
        vec![healthy_after.as_str(), healthy_before.as_str()]
    );
    assert_eq!(
        pages[1]
            .items
            .iter()
            .map(|r| r.task.id.as_str())
            .collect::<Vec<_>>(),
        vec![source.as_str()]
    );
    assert_eq!(
        pages[2]
            .items
            .iter()
            .map(|r| r.task.id.as_str())
            .collect::<Vec<_>>(),
        vec![in_progress.as_str()]
    );
    assert_eq!(
        count.load(Ordering::SeqCst),
        1,
        "one warning for the unrepairable stale row"
    );

    let indexed_status = |id: &str| {
        sql.query_row(
            "SELECT status FROM task_bundle_index WHERE task_id = ?1",
            [id],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
    };
    assert_eq!(
        indexed_status(&healthy_before),
        "backlog",
        "healthy stale sibling before the failing row must be repaired"
    );
    assert_eq!(
        indexed_status(&healthy_after),
        "backlog",
        "healthy stale sibling after the failing row must be repaired"
    );
    assert_eq!(
        indexed_status(&source),
        "proposed",
        "unrepairable stale row keeps its old index row without blocking siblings"
    );

    // Subsequent coordinated listings suppress retries and warnings for `source`
    // while reading only the 1 remaining stale bundle.
    let reopened = owner.reopen();
    let bundle_reads = |op: &dyn Fn() -> orbit_store::contract::TaskPage| {
        let before = orbit_store::test_support::listing_bundle_reads();
        let page = op();
        (
            page,
            orbit_store::test_support::listing_bundle_reads() - before,
        )
    };
    for _ in 0..3 {
        let (page, warnings) = store_warnings(&|| {
            let (page, reads) = bundle_reads(&|| {
                reopened
                    .task_store()
                    .query_task_rows(
                        &TaskListFilter {
                            statuses: Some(vec![TaskStatus::Done]),
                            ..Default::default()
                        },
                        50,
                        None,
                        TaskListHydration::EnvelopeOnly,
                    )
                    .unwrap()
            });
            assert_eq!(reads, 1, "only the remaining stale row is read");
            page
        });
        assert_eq!(
            page.items
                .iter()
                .map(|r| r.task.id.as_str())
                .collect::<Vec<_>>(),
            vec![source.as_str()]
        );
        assert_eq!(warnings, 0, "suppressed stale retries emit no warnings");
    }

    // An envelope without the edge re-admits `source` and completes the repair.
    write_relations(Vec::new());
    let (page, reads) = bundle_reads(&|| {
        owner
            .task_store()
            .query_task_rows(
                &TaskListFilter {
                    statuses: Some(vec![TaskStatus::Done]),
                    ..Default::default()
                },
                50,
                None,
                TaskListHydration::EnvelopeOnly,
            )
            .unwrap()
    });
    assert_eq!(
        page.items
            .iter()
            .map(|r| r.task.id.as_str())
            .collect::<Vec<_>>(),
        vec![source.as_str()]
    );
    assert_eq!(reads, 1);
    assert_eq!(indexed_status(&source), "done");

    let (_, reads) = bundle_reads(&|| {
        owner
            .task_store()
            .query_task_rows(
                &TaskListFilter {
                    statuses: Some(vec![TaskStatus::Done]),
                    ..Default::default()
                },
                50,
                None,
                TaskListHydration::EnvelopeOnly,
            )
            .unwrap()
    });
    assert_eq!(reads, 0, "repaired index serves compact listing directly");
}

#[test]
fn read_triggered_index_rebuild_preserves_concurrent_writer_row() {
    if !allocation_admission_isolated(
        "task_index::read_triggered_index_rebuild_preserves_concurrent_writer_row",
    ) {
        return;
    }
    use orbit_store::contract::TaskHistoryUpdateParams;
    use orbit_types::task::{TaskRelation, TaskRelationType};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    struct PauseAfterWorkspaceScan {
        remaining: AtomicUsize,
        entered: Mutex<Option<mpsc::Sender<()>>>,
        proceed: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl<S> Layer<S> for PauseAfterWorkspaceScan
    where
        S: tracing::Subscriber + for<'lookup> tracing_subscriber::registry::LookupSpan<'lookup>,
    {
        fn on_close(&self, id: tracing::span::Id, ctx: Context<'_, S>) {
            let Some(span) = ctx.span(&id) else {
                return;
            };
            if span.name() != "task_bundle_lightweight_read" {
                return;
            }
            if self.remaining.fetch_sub(1, Ordering::SeqCst) != 1 {
                return;
            }
            if let Some(tx) = self.entered.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = self.proceed.lock().unwrap().take() {
                let _ = rx.recv();
            }
        }
    }

    enum RebuildPath {
        ScanAndRepairIndex,
        EnsureTaskTypeIndexed,
        EnsureComplexityIndexed,
    }

    for path in [
        RebuildPath::ScanAndRepairIndex,
        RebuildPath::EnsureTaskTypeIndexed,
        RebuildPath::EnsureComplexityIndexed,
    ] {
        let label = match path {
            RebuildPath::ScanAndRepairIndex => "scan_and_repair_index",
            RebuildPath::EnsureTaskTypeIndexed => "ensure_task_type_indexed",
            RebuildPath::EnsureComplexityIndexed => "ensure_complexity_indexed",
        };
        let root = TempDir::new().unwrap();
        let owner = Coordinated::open(root.path());
        let dep_old =
            owner.create_task_with_status("Old dep", &["src/a.rs"], TaskStatus::Done, None);
        let dep_new =
            owner.create_task_with_status("New dep", &["src/b.rs"], TaskStatus::Done, None);
        let untouched = owner.create_task_with_status(
            "Untouched stale",
            &["src/c.rs"],
            TaskStatus::Backlog,
            None,
        );
        let raced = owner
            .task_store()
            .create_task(TaskCreateParams {
                status: TaskStatus::Backlog,
                tags: vec!["before-tag".to_string()],
                relations: vec![TaskRelation {
                    relation_type: TaskRelationType::BlockedBy,
                    target: dep_old.id.clone(),
                    regression: None,
                }],
                ..task_params("Raced task", &["src/d.rs"])
            })
            .unwrap();

        let sql = rusqlite::Connection::open(task_registry_path(root.path())).unwrap();
        match path {
            RebuildPath::ScanAndRepairIndex | RebuildPath::EnsureTaskTypeIndexed => {
                sql.execute(
                    "DELETE FROM task_bundle_index WHERE task_id = ?1",
                    [&untouched.id],
                )
                .unwrap();
            }
            RebuildPath::EnsureComplexityIndexed => {
                sql.execute(
                    "UPDATE task_bundle_index SET complexity = NULL WHERE task_id = ?1",
                    [&untouched.id],
                )
                .unwrap();
            }
        }

        let registered = owner
            .registry
            .tasks_for_workspace(PARTITION_ID)
            .unwrap()
            .len();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (proceed_tx, proceed_rx) = mpsc::channel();
        let layer = PauseAfterWorkspaceScan {
            remaining: AtomicUsize::new(registered),
            entered: Mutex::new(Some(entered_tx)),
            proceed: Mutex::new(Some(proceed_rx)),
        };
        let dispatch = tracing::Dispatch::new(Registry::default().with(layer));
        let writer_owner = Coordinated::open(root.path());

        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                tracing::dispatcher::with_default(&dispatch, || match path {
                    RebuildPath::ScanAndRepairIndex => {
                        let _ = owner.task_store().list_tasks().unwrap();
                    }
                    RebuildPath::EnsureTaskTypeIndexed => {
                        let _ = owner.task_store().task_defect_filings(None).unwrap();
                    }
                    RebuildPath::EnsureComplexityIndexed => {
                        let _ = owner.task_store().task_completion_by_complexity().unwrap();
                    }
                });
            });

            // Wait until the rebuild has finished scanning every bundle and is
            // about to write the workspace index.
            entered_rx.recv().unwrap();

            // Commit a concurrent writer's status, tag and relation updates
            // while the rebuild is paused between its bundle read and index write.
            writer_owner
                .backends
                .task
                .document
                .update_task_document(
                    &raced.id,
                    TaskDocumentUpdateParams {
                        actor: "operator".to_string(),
                        tags: Some(vec!["writer-tag".to_string()]),
                        relations: Some(vec![TaskRelation {
                            relation_type: TaskRelationType::BlockedBy,
                            target: dep_new.id.clone(),
                            regression: None,
                        }]),
                        ..Default::default()
                    },
                )
                .unwrap();
            writer_owner
                .backends
                .task
                .history
                .update_task_history(
                    &raced.id,
                    TaskHistoryUpdateParams {
                        actor: "operator".to_string(),
                        status: Some(TaskStatus::InProgress),
                        ..Default::default()
                    },
                )
                .unwrap();

            proceed_tx.send(()).unwrap();
            reader.join().unwrap();
        });

        let (raced_status, raced_complexity): (String, Option<String>) = sql
            .query_row(
                "SELECT status, complexity FROM task_bundle_index WHERE task_id = ?1",
                [&raced.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            raced_status, "in-progress",
            "{label}: rebuild must not overwrite concurrent writer's status"
        );
        assert!(
            raced_complexity.is_some(),
            "{label}: concurrent writer's row keeps non-null complexity"
        );

        let raced_tags: Vec<String> = sql
            .prepare("SELECT tag FROM task_bundle_tags WHERE task_id = ?1 ORDER BY tag")
            .unwrap()
            .query_map([&raced.id], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            raced_tags,
            vec!["writer-tag".to_string()],
            "{label}: rebuild must not overwrite concurrent writer's tags"
        );

        let raced_relations: Vec<(String, String)> = sql
            .prepare(
                "SELECT relation_type, target_task_id FROM task_bundle_relations
                 WHERE source_task_id = ?1 ORDER BY relation_type, target_task_id",
            )
            .unwrap()
            .query_map([&raced.id], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            raced_relations,
            vec![("blocked_by".to_string(), dep_new.id.clone())],
            "{label}: rebuild must not overwrite concurrent writer's relations"
        );

        let (untouched_status, untouched_complexity): (String, Option<String>) = sql
            .query_row(
                "SELECT status, complexity FROM task_bundle_index WHERE task_id = ?1",
                [&untouched.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            untouched_status, "backlog",
            "{label}: untouched stale row must still be repaired"
        );
        assert!(
            untouched_complexity.is_some(),
            "{label}: untouched row must have complexity populated"
        );
    }
}

/// A rebuild of many stale rows used to hold the registry's write lock for one
/// transaction over the whole workspace, so task writes in other processes gave
/// up waiting for it. Splitting it must not refuse a relation whose direction
/// was reversed just because the old edge is replaced in a later transaction.
#[test]
fn read_triggered_index_rebuild_splits_its_write_transaction() {
    if !allocation_admission_isolated(
        "task_index::read_triggered_index_rebuild_splits_its_write_transaction",
    ) {
        return;
    }
    use orbit_types::task::{TaskRelation, TaskRelationType};

    const TASKS: usize = 130;
    const CALL: &str = "exec-index-rebuild";
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let ids = (0..TASKS)
        .map(|index| owner.create_task(&format!("Stale {index}")).id)
        .collect::<Vec<_>>();
    let (first, last) = (&ids[0], &ids[TASKS - 1]);
    owner
        .backends
        .task
        .document
        .update_task_document(
            first,
            TaskDocumentUpdateParams {
                actor: "operator".to_string(),
                relations: Some(vec![TaskRelation {
                    relation_type: TaskRelationType::BlockedBy,
                    target: last.clone(),
                    regression: None,
                }]),
                ..Default::default()
            },
        )
        .unwrap();
    let sql = rusqlite::Connection::open(task_registry_path(root.path())).unwrap();
    sql.execute_batch(&format!(
        "UPDATE task_bundle_index SET status = 'rejected';
         UPDATE task_bundle_relations
            SET source_task_id = '{last}', target_task_id = '{first}';"
    ))
    .unwrap();

    {
        let _call = orbit_store::AuditStepScope::record_for(CALL);
        assert_eq!(owner.task_store().list_tasks().unwrap().len(), TASKS);
    }

    let stale: i64 = sql
        .query_row(
            "SELECT COUNT(*) FROM task_bundle_index WHERE status = 'rejected'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stale, 0, "one read repairs every stale row");
    let relations = sql
        .prepare("SELECT source_task_id, target_task_id FROM task_bundle_relations")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<Vec<(String, String)>, _>>()
        .unwrap();
    assert_eq!(relations, vec![(first.clone(), last.clone())]);
    let transactions = owner.registry.audit_steps(CALL).unwrap().len();
    assert!(
        transactions > 1,
        "the rebuild must release the write lock between batches: {transactions} transaction"
    );
}

#[test]
fn read_triggered_index_rebuild_repairs_without_envelope_probes_in_write_tx() {
    if !allocation_admission_isolated(
        "task_index::read_triggered_index_rebuild_repairs_without_envelope_probes_in_write_tx",
    ) {
        return;
    }
    use orbit_store::contract::TaskHistoryUpdateParams;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    struct PauseAfterWorkspaceScan {
        remaining: AtomicUsize,
        entered: Mutex<Option<mpsc::Sender<()>>>,
        proceed: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl<S> Layer<S> for PauseAfterWorkspaceScan
    where
        S: tracing::Subscriber + for<'lookup> tracing_subscriber::registry::LookupSpan<'lookup>,
    {
        fn on_close(&self, id: tracing::span::Id, ctx: Context<'_, S>) {
            let Some(span) = ctx.span(&id) else {
                return;
            };
            if span.name() != "task_bundle_lightweight_read" {
                return;
            }
            if self.remaining.fetch_sub(1, Ordering::SeqCst) != 1 {
                return;
            }
            if let Some(tx) = self.entered.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = self.proceed.lock().unwrap().take() {
                let _ = rx.recv();
            }
        }
    }

    struct RestoreEnvelopeOnDrop {
        aside: PathBuf,
        original: PathBuf,
    }

    impl Drop for RestoreEnvelopeOnDrop {
        fn drop(&mut self) {
            if self.aside.exists() {
                let _ = std::fs::rename(&self.aside, &self.original);
            }
        }
    }

    enum RebuildPath {
        ScanAndRepairIndex,
        EnsureTaskTypeIndexed,
        EnsureComplexityIndexed,
    }

    for path in [
        RebuildPath::ScanAndRepairIndex,
        RebuildPath::EnsureTaskTypeIndexed,
        RebuildPath::EnsureComplexityIndexed,
    ] {
        let label = match path {
            RebuildPath::ScanAndRepairIndex => "scan_and_repair_index",
            RebuildPath::EnsureTaskTypeIndexed => "ensure_task_type_indexed",
            RebuildPath::EnsureComplexityIndexed => "ensure_complexity_indexed",
        };
        let root = TempDir::new().unwrap();
        let owner = Coordinated::open(root.path());
        let untouched = owner.create_task_with_status(
            "Untouched stale",
            &["src/a.rs"],
            TaskStatus::Backlog,
            None,
        );
        let raced_stale =
            owner.create_task_with_status("Raced stale", &["src/b.rs"], TaskStatus::Backlog, None);

        let sql = rusqlite::Connection::open(task_registry_path(root.path())).unwrap();
        match path {
            RebuildPath::ScanAndRepairIndex | RebuildPath::EnsureTaskTypeIndexed => {
                for id in [&untouched.id, &raced_stale.id] {
                    sql.execute("DELETE FROM task_bundle_index WHERE task_id = ?1", [id])
                        .unwrap();
                }
            }
            RebuildPath::EnsureComplexityIndexed => {
                for id in [&untouched.id, &raced_stale.id] {
                    sql.execute(
                        "UPDATE task_bundle_index SET complexity = NULL WHERE task_id = ?1",
                        [id],
                    )
                    .unwrap();
                }
            }
        }

        let registered = owner
            .registry
            .tasks_for_workspace(PARTITION_ID)
            .unwrap()
            .len();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (proceed_tx, proceed_rx) = mpsc::channel();
        let layer = PauseAfterWorkspaceScan {
            remaining: AtomicUsize::new(registered),
            entered: Mutex::new(Some(entered_tx)),
            proceed: Mutex::new(Some(proceed_rx)),
        };
        let dispatch = tracing::Dispatch::new(Registry::default().with(layer));
        let writer_owner = Coordinated::open(root.path());
        let untouched_envelope = owner
            .bundle_path(&untouched.id)
            .join(TASK_ENVELOPE_FILE_NAME);
        let aside_envelope = untouched_envelope.with_extension("aside");

        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                tracing::dispatcher::with_default(&dispatch, || match path {
                    RebuildPath::ScanAndRepairIndex => {
                        let _ = owner.task_store().list_tasks().unwrap();
                    }
                    RebuildPath::EnsureTaskTypeIndexed => {
                        let _ = owner.task_store().task_defect_filings(None).unwrap();
                    }
                    RebuildPath::EnsureComplexityIndexed => {
                        let _ = owner.task_store().task_completion_by_complexity().unwrap();
                    }
                });
            });

            entered_rx.recv().unwrap();

            // Move `untouched`'s envelope aside after the bundle scan finishes
            // and before the index write transaction begins. Any per-task
            // filesystem probe inside the write transaction would see ENOENT
            // and fail to repair `untouched`.
            std::fs::rename(&untouched_envelope, &aside_envelope).unwrap();
            let _restore = RestoreEnvelopeOnDrop {
                aside: aside_envelope.clone(),
                original: untouched_envelope.clone(),
            };

            // A concurrent writer commits a row for `raced_stale` whose pre-scan
            // row was missing or lacked complexity.
            writer_owner
                .backends
                .task
                .history
                .update_task_history(
                    &raced_stale.id,
                    TaskHistoryUpdateParams {
                        actor: "operator".to_string(),
                        status: Some(TaskStatus::InProgress),
                        ..Default::default()
                    },
                )
                .unwrap();

            proceed_tx.send(()).unwrap();
            reader.join().unwrap();
        });

        let (untouched_status, untouched_complexity): (String, Option<String>) = sql
            .query_row(
                "SELECT status, complexity FROM task_bundle_index WHERE task_id = ?1",
                [&untouched.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            untouched_status, "backlog",
            "{label}: untouched row must repair without probing task.yaml inside the write tx"
        );
        assert!(
            untouched_complexity.is_some(),
            "{label}: untouched row must populate complexity without probing task.yaml"
        );

        let (raced_status, raced_complexity): (String, Option<String>) = sql
            .query_row(
                "SELECT status, complexity FROM task_bundle_index WHERE task_id = ?1",
                [&raced_stale.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            raced_status, "in-progress",
            "{label}: concurrent writer's row starting from missing/null state must survive"
        );
        assert!(
            raced_complexity.is_some(),
            "{label}: concurrent writer's row keeps non-null complexity"
        );
    }
}

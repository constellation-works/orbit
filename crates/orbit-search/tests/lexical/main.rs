//! Query ranking and token semantics through the public SQLite index API.
#![allow(clippy::expect_used, clippy::unwrap_used)]

mod legacy_schema;

use orbit_search::{LexicalIndex, TaskSidecarSearchText, bm25_or_page, bm25_page};
use orbit_types::task::{Task, TaskPriority, TaskStatus, TaskType};

fn task(id: &str, title: &str) -> Task {
    let at = "2026-09-21T00:00:00Z".parse().expect("timestamp");
    Task {
        granted_tools: Vec::new(),
        requires_labels: Vec::new(),
        id: id.into(),
        title: title.into(),
        description: String::new(),
        acceptance_criteria: vec![],
        tags: vec![],
        required_tools: vec![],
        plan: String::new(),
        execution_summary: String::new(),
        context_files: vec![],
        created_by: None,
        planned_by: None,
        implemented_by: None,
        status: TaskStatus::Backlog,
        priority: TaskPriority::Medium,
        complexity: None,
        task_type: TaskType::Chore,
        pr_status: None,
        external_refs: vec![],
        relations: vec![],
        job_run_id: None,
        job_run_machine: None,
        crew: None,
        crew_source: None,
        orchestrator: None,
        orchestrator_model: None,
        orchestrator_model_source: None,
        created_by_model: None,
        origin: None,
        rule_fingerprint: None,
        created_at: at,
        updated_at: at,
        context_creation_sealed_at: None,
        hold: None,
        not_before: None,
    }
}

#[test]
fn any_term_pages_rank_coverage_then_bm25_with_fts_token_counts() {
    let dir = tempfile::tempdir().unwrap();
    let index = LexicalIndex::open(&dir.path().join("search.db")).unwrap();
    let store = index.store().unwrap();
    // Equal coverage: the shorter chunk wins BM25 even though it was inserted
    // later. A substring false positive never enters the OR ranking.
    for (id, title) in [
        (
            "long",
            "generation participant mcp unrelated words pad this chunk",
        ),
        ("short", "generation participant mcp"),
        ("most", "generation participant mcp serve pinned"),
        ("one", "deployed participantish generationless deploy"),
        ("none", "generationless participantish"),
    ] {
        store.index_task(&task(id, title)).unwrap();
    }
    let query = "generation participant mcp serve pinned deploy";
    assert!(
        bm25_page(store, query, Some("task"), None, 0, 10)
            .unwrap()
            .is_empty()
    );
    let page = bm25_or_page(store, query, Some("task"), None, 0, 10).unwrap();
    assert_eq!(
        page.iter()
            .map(|hit| (hit.source_id.as_str(), hit.matched_terms))
            .collect::<Vec<_>>(),
        vec![("most", 5), ("short", 3), ("long", 3), ("one", 1)]
    );
    let first = bm25_or_page(store, query, Some("task"), None, 0, 2).unwrap();
    let second = bm25_or_page(store, query, Some("task"), None, 2, 2).unwrap();
    assert_eq!(
        [first, second].concat(),
        page,
        "coverage and BM25 order is stable across pages"
    );

    store
        .index_task(&task("normalized", "Café MCP-SERVE"))
        .unwrap();
    let page = bm25_or_page(store, "cafe mcp-serve missing", Some("task"), None, 0, 10).unwrap();
    assert_eq!(
        (page[0].source_id.as_str(), page[0].matched_terms),
        ("normalized", 2),
        "counts use FTS diacritic normalization and quoted phrase semantics"
    );
    assert!(
        bm25_or_page(store, query, Some("friction"), None, 0, 10)
            .unwrap()
            .is_empty()
    );
    assert!(
        bm25_or_page(store, query, Some("task"), Some("plan"), 0, 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn substring_supplement_preserves_unicode_and_raw_whitespace() {
    let dir = tempfile::tempdir().unwrap();
    let index = LexicalIndex::open(&dir.path().join("search.db")).unwrap();
    let store = index.store().unwrap();
    store.index_task(&task("unicode", "CAFÉNOIR")).unwrap();
    let mut raw = task("raw", "unrelated");
    raw.description = "prefixalpha\tbetasuffix".into();
    store.index_task(&raw).unwrap();

    for phase in ["indexed", "reindexed"] {
        if phase == "reindexed" {
            store
                .reindex_tasks_with_sidecar_text(&[
                    (task("unicode", "CAFÉNOIR"), None),
                    (raw.clone(), None),
                ])
                .unwrap();
        }
        assert!(
            store.substring_task_ids("ÉN").unwrap().contains("unicode"),
            "{phase}: short Unicode needle must match with Unicode case folding"
        );
        assert!(
            store
                .substring_task_ids("alpha\tbeta")
                .unwrap()
                .contains("raw"),
            "{phase}: raw tab substring must match the raw field text"
        );
        assert!(
            !store
                .substring_task_ids("alpha beta")
                .unwrap()
                .contains("raw"),
            "{phase}: a space must not be conflated with a raw tab"
        );
    }
}

#[test]
fn writes_updates_deletes_and_rebuilds_fts_synchronously() {
    let dir = tempfile::tempdir().expect("fixture directory");
    let index = LexicalIndex::open(&dir.path().join("search.db")).expect("open");
    let store = index.store().expect("store");
    let mut record = task("task-a", "cobalt routing observatory");
    store.index_task(&record).expect("index");
    let hits = bm25_page(store, "cobalt observatory", Some("task"), None, 0, 10).expect("query");
    assert_eq!(hits[0].source_id, record.id);
    record.title = "quartz routing telescope".into();
    store.index_task(&record).expect("update");
    assert!(
        bm25_page(store, "cobalt", None, None, 0, 10)
            .expect("query")
            .is_empty()
    );
    assert_eq!(
        bm25_page(store, "quartz telescope", None, None, 0, 10)
            .expect("query")
            .len(),
        1
    );
    store.delete_source("task", &record.id).expect("delete");
    assert!(
        bm25_page(store, "quartz", None, None, 0, 10)
            .expect("query")
            .is_empty()
    );
    store
        .index_task(&task("stale", "stale source"))
        .expect("stale");
    let report = store
        .reindex_tasks_with_sidecar_text(&[(record, None)])
        .expect("rebuild");
    assert_eq!((report.tasks, report.chunks), (1, 1));
    assert!(
        bm25_page(store, "stale", None, None, 0, 10)
            .expect("query")
            .is_empty()
    );
}

/// [ORB-24077] The write-free/observational open stays read-only all the way
/// to the composed handle, so task writes through such a runtime cannot
/// reach the index; an ordinary open of the same database stays writable.
#[test]
fn read_only_open_reports_itself_read_only_and_rejects_index_writes() {
    let dir = tempfile::tempdir().expect("fixture directory");
    let path = dir.path().join("search.db");
    let writable = LexicalIndex::open(&path).expect("open writable");
    assert!(!writable.is_read_only(), "ordinary open is writable");
    writable
        .store()
        .expect("store")
        .index_task(&task("task-a", "cobalt routing observatory"))
        .expect("index through the writable open");
    drop(writable);

    let read_only = LexicalIndex::open_read_only(&path).expect("open read-only");
    assert!(read_only.is_read_only(), "observational open is read-only");
    let store = read_only.store().expect("store");
    assert!(store.is_read_only());
    assert!(
        store
            .index_task(&task("task-b", "quartz routing telescope"))
            .is_err(),
        "a read-only store must not accept an index write"
    );
    assert_eq!(
        bm25_page(store, "cobalt observatory", Some("task"), None, 0, 10).expect("query")[0]
            .source_id,
        "task-a",
        "reads still serve the previously indexed corpus"
    );
}

#[test]
fn first_open_migrates_legacy_vectors_and_preserves_search() {
    let dir = tempfile::tempdir().expect("fixture directory");
    let path = dir.path().join("semantic.db");
    let conn = rusqlite::Connection::open(&path).expect("fixture database");
    conn.execute_batch("CREATE TABLE embeddings (source_id TEXT, embedding BLOB);
        CREATE INDEX embeddings_by_source ON embeddings(source_id);
        INSERT INTO embeddings VALUES ('task-a', zeroblob(1048576));
        CREATE TABLE id_allocations (id INTEGER);
        CREATE VIRTUAL TABLE corpus_fts USING fts5(source_kind UNINDEXED, source_id UNINDEXED, field UNINDEXED, content);
        INSERT INTO corpus_fts VALUES ('task', 'task-a', 'title', 'cobalt routing observatory');")
        .expect("legacy schema");
    let before = std::fs::metadata(&path).expect("metadata").len();
    drop(conn);
    let index = LexicalIndex::open(&path).expect("migrate");
    assert_eq!(
        bm25_page(
            index.store().expect("store"),
            "cobalt observatory",
            None,
            None,
            0,
            5
        )
        .expect("search")[0]
            .source_id,
        "task-a"
    );
    drop(index);
    let conn = rusqlite::Connection::open(&path).expect("migrated database");
    for table in ["embeddings", "id_allocations"] {
        let exists: i64 = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [table],
                |row| row.get(0),
            )
            .expect("table");
        assert_eq!(exists, 0);
    }
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .expect("checkpoint");
    assert!(std::fs::metadata(&path).expect("metadata").len() < before);
    drop(conn);
    let reopened = LexicalIndex::open(&path).expect("idempotent reopen");
    assert_eq!(
        reopened
            .store()
            .expect("store")
            .stats()
            .expect("stats")
            .tasks,
        1
    );
}

/// Chunk equality does not imply coverage equality: a task with no comments
/// or artifacts indexes identical chunks task-only and with empty sidecars,
/// so each write must still record its own coverage. A task-only write drops
/// sidecar coverage, so a later comment is not answered from the index alone,
/// and an empty-sidecar write claims coverage again without a chunk change.
#[test]
fn coverage_transitions_follow_each_write_when_chunks_are_unchanged() {
    let dir = tempfile::tempdir().expect("fixture directory");
    let index = LexicalIndex::open(&dir.path().join("search.db")).expect("open");
    let store = index.store().expect("store");
    let record = task("task-a", "cobalt routing observatory");
    let no_sidecars = TaskSidecarSearchText::default();

    store
        .index_task_with_sidecar_text(&record, &no_sidecars)
        .expect("sidecar-covered index");
    assert!(
        store
            .sidecar_indexed_task_ids()
            .expect("coverage")
            .contains("task-a"),
        "a sidecar write covers the task"
    );

    store
        .index_task(&record)
        .expect("task-only rewrite with unchanged chunks");
    assert!(
        !store
            .sidecar_indexed_task_ids()
            .expect("coverage")
            .contains("task-a"),
        "a task-only write over unchanged chunks must drop sidecar coverage"
    );

    store
        .index_task_with_sidecar_text(&record, &no_sidecars)
        .expect("empty-sidecar rewrite with unchanged chunks");
    assert!(
        store
            .sidecar_indexed_task_ids()
            .expect("coverage")
            .contains("task-a"),
        "an empty-sidecar write must claim coverage without a chunk change"
    );
}

/// A re-index that changes neither chunks nor coverage writes nothing, so it
/// does not wait for another writer of the index.
#[test]
fn unchanged_reindex_succeeds_while_another_connection_holds_the_write_lock() {
    let dir = tempfile::tempdir().expect("fixture directory");
    let path = dir.path().join("search.db");
    let index = LexicalIndex::open(&path).expect("open");
    let store = index.store().expect("store");
    let record = task("task-a", "cobalt routing observatory");
    let no_sidecars = TaskSidecarSearchText::default();
    store
        .index_task_with_sidecar_text(&record, &no_sidecars)
        .expect("first index");

    let writer = rusqlite::Connection::open(&path).expect("second connection");
    writer.execute_batch("BEGIN IMMEDIATE").expect("write lock");
    store
        .index_task_with_sidecar_text(&record, &no_sidecars)
        .expect("an unchanged, covered task needs no write lock");
}

/// An index last written with the inline `corpus_fts` layout has no `chunks`
/// table. Only a writable open can migrate it, so an observational open
/// reports it unavailable instead of failing on its first query.
#[test]
fn read_only_open_of_an_unmigrated_index_is_unavailable() {
    let dir = tempfile::tempdir().expect("fixture directory");
    let path = dir.path().join("semantic.db");
    let conn = rusqlite::Connection::open(&path).expect("fixture database");
    conn.execute_batch(
        "CREATE VIRTUAL TABLE corpus_fts USING fts5(source_kind UNINDEXED, source_id UNINDEXED, field UNINDEXED, content);
         INSERT INTO corpus_fts VALUES ('task', 'task-a', 'title', 'cobalt routing observatory');",
    )
    .expect("legacy schema");
    drop(conn);

    let index = LexicalIndex::open_read_only(&path).expect("observational open");
    assert!(
        index.store().is_err(),
        "an unmigrated index must be unavailable"
    );
}

/// The any-term pass binds one SQL variable per word, so it refuses a query
/// past its limit by name instead of surfacing SQLite's error.
#[test]
fn any_term_pass_names_its_word_limit() {
    let dir = tempfile::tempdir().expect("fixture directory");
    let index = LexicalIndex::open(&dir.path().join("search.db")).expect("open");
    let store = index.store().expect("store");

    let error = bm25_or_page(store, &"absent ".repeat(32_001), None, None, 0, 10)
        .expect_err("query past the limit");
    let orbit_common::OrbitError::InvalidInput(message) = &error else {
        panic!("expected invalid input: {error}");
    };
    assert!(message.contains("32000"), "{message}");
}

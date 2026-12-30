use orbit_store::contract::{TaskDocumentUpdateParams, TaskListFilter, TaskListHydration};
use orbit_store::migrate::task::reindex_workspace;
use orbit_types::task::{TaskRelation, TaskRelationType};
use std::sync::atomic::{AtomicUsize, Ordering};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::{Layer, Registry};

use super::*;

const WORKSPACE: &str = "orbit-test-123456";

const RETIRED_WORKSPACE: &str = "orbit-test-654321";

const FOREIGN_TARGET: &str = "ZZZ-00001";

const HEALTHY_TASKS: usize = 5;

struct Fixture {
    _temp: TempDir,
    registry: TaskRegistryStore,
    store: WorkspaceTaskBackends,
    source: String,
    target: String,
}

impl Fixture {
    fn sql(&self, statement: &str) {
        rusqlite::Connection::open(task_registry_path(&std::env::current_dir().unwrap()))
            .unwrap()
            .execute_batch(statement)
            .unwrap();
    }
}

/// Counts reads that fell back from the index to every bundle.
struct BundleScans(Arc<AtomicUsize>);

impl<S: tracing::Subscriber> Layer<S> for BundleScans {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        let metadata = event.metadata();
        // Only the fallback event carries `repair_admitted`.
        if metadata.target() == "orbit.store.task_query"
            && metadata.fields().field("repair_admitted").is_some()
        {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
}

pub(super) fn bound_store(
    registry: &TaskRegistryStore,
    temp: &TempDir,
    partition_id: &str,
    checkout: &str,
) -> WorkspaceTaskBackends {
    bound_store_at(registry, temp.path(), partition_id, checkout)
}

/// [`bound_store`] with the checkout under an explicit `root`, for fixtures
/// that need a root other than a temp directory's own path.
pub(super) fn bound_store_at(
    registry: &TaskRegistryStore,
    root: &std::path::Path,
    partition_id: &str,
    checkout: &str,
) -> WorkspaceTaskBackends {
    let repo_dir = root.join(checkout);
    let orbit_dir = repo_dir.join(".orbit");
    std::fs::create_dir_all(&orbit_dir).expect("create orbit dir");
    let binding = registry
        .bind_workspace(BindWorkspaceParams {
            partition_id: Some(partition_id.to_string()),
            slug: format!("Orbit Test {checkout}"),
            repo_root: repo_dir.clone(),
            workspace_path: repo_dir.clone(),
            orbit_dir: orbit_dir.clone(),
            repo_fingerprint: None,
        })
        .expect("bind workspace");
    let store = Store::open(&root.join("orbit.db")).expect("open store");
    orbit_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
        registry.clone(),
        binding.partition_id,
        store,
    )
    .expect("compose coordinated backends")
    .task
}

/// The live ORB-14171 shape: a done task in this workspace keeps
/// `spawned_from` to a task whose workspace was retired, its generated
/// relation rows are gone, and the index is stale. A foreign-prefix edge and
/// an ADR `produces` edge stay allowed to dangle.
fn degraded_fixture() -> Fixture {
    let temp = TempDir::new().expect("tempdir");
    let registry = TaskRegistryStore::open(&task_registry_path(&std::env::current_dir().unwrap()))
        .expect("open registry");
    let store = bound_store(&registry, &temp, WORKSPACE, "repo");
    let retired = bound_store(&registry, &temp, RETIRED_WORKSPACE, "bridge");

    let target = retired
        .task
        .create_task(create_params("Retired provenance", TaskStatus::Done))
        .expect("create target")
        .id;
    for index in 0..HEALTHY_TASKS {
        store
            .task
            .create_task(create_params(
                &format!("Healthy {index}"),
                TaskStatus::Backlog,
            ))
            .expect("create healthy task");
    }
    let _in_progress = store
        .task
        .create_task(create_params("Active", TaskStatus::InProgress))
        .expect("create active task")
        .id;
    let mut source = create_params("Spawned", TaskStatus::Done);
    source.relations = vec![
        TaskRelation {
            relation_type: TaskRelationType::SpawnedFrom,
            target: target.clone(),
            regression: None,
        },
        TaskRelation {
            relation_type: TaskRelationType::RelatedTo,
            target: FOREIGN_TARGET.to_string(),
            regression: None,
        },
        TaskRelation {
            relation_type: TaskRelationType::Produces,
            target: "ADR-0001".to_string(),
            regression: None,
        },
    ];
    let source = store.task.create_task(source).expect("create source").id;

    let _target_dir = registry
        .find_task_binding(&target)
        .expect("lookup target")
        .expect("target bound")
        .canonical_path;
    assert!(
        registry
            .unregister_task_bundle(&target, RETIRED_WORKSPACE)
            .expect("retire target"),
        "fixture must drop the target's binding"
    );
    let fixture = Fixture {
        _temp: temp,
        registry,
        store,
        source,
        target,
    };
    fixture.sql(&format!(
        "DELETE FROM task_bundle_relations WHERE source_task_id = '{source}';
         DELETE FROM task_bundle_index WHERE task_id = '{source}';",
        source = fixture.source
    ));
    fixture
}

/// List every task through a store of its own, as a new pass does, and return
/// how many tasks it saw and how many bundle scans that took.
fn listing_pass(fixture: &Fixture) -> (usize, usize) {
    let scans = Arc::new(AtomicUsize::new(0));
    let subscriber = Registry::default().with(BundleScans(Arc::clone(&scans)));
    let store = bound_store(&fixture.registry, &fixture._temp, WORKSPACE, "repo");
    let page = tracing::subscriber::with_default(subscriber, || {
        store
            .task
            .query_task_rows(
                &TaskListFilter::default(),
                50,
                None,
                TaskListHydration::Full,
            )
            .expect("list tasks")
    });
    (page.items.len(), scans.load(Ordering::SeqCst))
}

fn envelopes(fixture: &Fixture) -> Vec<TaskEnvelopeV2> {
    fixture
        .registry
        .tasks_for_workspace(WORKSPACE)
        .unwrap()
        .iter()
        .map(|binding| snapshot(&binding.task_id).envelope)
        .collect()
}

/// `(target, indexed)` for each missing target the audit reports.
fn missing_targets(fixture: &Fixture) -> Vec<(String, bool)> {
    fixture
        .registry
        .unresolved_relation_targets(WORKSPACE, &envelopes(fixture))
        .expect("audit")
        .into_iter()
        .map(|edge| {
            assert_eq!(edge.source_task_id, fixture.source);
            assert_eq!(edge.relation_type, "spawned_from");
            (edge.target_task_id, edge.indexed)
        })
        .collect()
}

fn indexed_versions(fixture: &Fixture) -> BTreeMap<String, String> {
    fixture
        .registry
        .indexed_task_versions_for_workspace(WORKSPACE)
        .unwrap()
}

/// One relation to a missing task used to refuse the rebuild for the whole
/// workspace, so every process scanned every bundle on every read.
#[test]
fn missing_relation_target_is_indexed_once_and_later_passes_read_the_index() {
    if !support::isolated(
        "repair_gate::missing_relation_target_is_indexed_once_and_later_passes_read_the_index",
    ) {
        return;
    }
    let fixture = degraded_fixture();
    let registered = envelopes(&fixture).len();
    assert_eq!(
        missing_targets(&fixture),
        vec![(fixture.target.clone(), false)],
        "only the locally known task edge is unresolved, and the index lacks it"
    );

    assert_eq!(
        listing_pass(&fixture),
        (registered, 1),
        "the first pass scans the bundles once to rebuild the incomplete index"
    );
    assert_eq!(
        indexed_versions(&fixture).len(),
        registered,
        "the rebuilt index holds every task"
    );
    assert_eq!(
        missing_targets(&fixture),
        vec![(fixture.target.clone(), true)],
        "the relation is indexed as written and still reported"
    );

    assert_eq!(
        listing_pass(&fixture),
        (registered, 0),
        "a second pass reads the index and rebuilds nothing"
    );

    fixture
        .registry
        .replace_workspace_task_indexes(WORKSPACE, &envelopes(&fixture))
        .expect("an explicit whole-workspace rebuild accepts the relation");
    reindex_workspace(&fixture.registry, WORKSPACE).expect("reindex accepts the relation");
}

#[test]
fn editing_another_field_with_a_missing_target_updates_the_index_row() {
    if !support::isolated(
        "repair_gate::editing_another_field_with_a_missing_target_updates_the_index_row",
    ) {
        return;
    }
    let fixture = degraded_fixture();
    let edit = |params: TaskDocumentUpdateParams| {
        fixture
            .store
            .document
            .update_task_document(&fixture.source, params)
    };

    edit(TaskDocumentUpdateParams {
        actor: "operator".into(),
        title: Some("Renamed".into()),
        ..Default::default()
    })
    .expect("an edit that leaves the relations alone");
    let envelope = snapshot(&fixture.source).envelope;
    assert_eq!(envelope.title, "Renamed");
    assert_eq!(
        indexed_versions(&fixture).get(&fixture.source),
        Some(&envelope.updated_at.to_rfc3339()),
        "the edit writes the index row"
    );

    // Writing the relation itself stays refused.
    let error = edit(TaskDocumentUpdateParams {
        actor: "operator".into(),
        relations: Some(envelope.relations.clone()),
        ..Default::default()
    })
    .expect_err("a write of a relation to a missing task");
    assert!(
        matches!(&error, OrbitError::NotFound { id, .. } if *id == fixture.target),
        "{error}"
    );
    let mut params = create_params("New", TaskStatus::Backlog);
    params.relations = envelope.relations;
    let error = fixture
        .store
        .task
        .create_task(params)
        .expect_err("a new task with a relation to a missing task");
    assert!(
        matches!(&error, OrbitError::NotFound { id, .. } if *id == fixture.target),
        "{error}"
    );
}

#[test]
fn reindex_reaps_verified_residue_and_retains_lock_bearing_bundles() {
    if !support::isolated(
        "repair_gate::reindex_reaps_verified_residue_and_retains_lock_bearing_bundles",
    ) {
        return;
    }
    let temp = TempDir::new().expect("tempdir");
    let registry = TaskRegistryStore::open(&task_registry_path(&std::env::current_dir().unwrap()))
        .expect("open registry");
    let store = bound_store(&registry, &temp, WORKSPACE, "repo");
    let create = |title: &str| {
        store
            .task
            .create_task(create_params(title, TaskStatus::Backlog))
            .expect("create task")
            .id
    };
    let healthy = create("Healthy neighbor");
    let empty = create("Empty residue");
    let zero_lock = create("Zero-byte lock residue");
    let data_lock = create("Data-bearing lock residue");
    let directory_lock = create("Directory lock residue");

    let bundle_of = |id: &str| {
        registry
            .find_task_binding(id)
            .expect("lookup binding")
            .expect("binding present")
            .canonical_path
    };
    let (empty_dir, zero_dir, data_dir, directory_dir) = (
        bundle_of(&empty),
        bundle_of(&zero_lock),
        bundle_of(&data_lock),
        bundle_of(&directory_lock),
    );
    // Reduce each partial bundle to exactly the residue under test, so the
    // lock entry alone decides whether reindex may reap it.
    for dir in [&empty_dir, &zero_dir, &data_dir, &directory_dir] {
        std::fs::remove_dir_all(dir).expect("clear bundle");
        std::fs::create_dir(dir).expect("recreate bundle directory");
    }
    let lock = ".task.yaml.lock";
    std::fs::write(zero_dir.join(lock), b"").expect("zero-byte lock");
    std::fs::write(data_dir.join(lock), b"holder 4242\n").expect("data-bearing lock");
    std::fs::create_dir(directory_dir.join(lock)).expect("directory named as lock");

    let error = reindex_workspace(&registry, WORKSPACE)
        .expect_err("retained residue keeps the reindex incomplete");
    let message = error.to_string();
    for id in [&data_lock, &directory_lock] {
        assert!(
            message.contains(id.as_str()),
            "retained bundle {id} must be reported: {message}"
        );
    }

    assert!(!empty_dir.exists(), "an empty bundle is reaped");
    assert!(!zero_dir.exists(), "a zero-byte lock bundle is reaped");
    for id in [&empty, &zero_lock] {
        assert!(
            registry.find_task_binding(id).expect("lookup").is_none(),
            "reaped bundle {id} is unregistered"
        );
    }
    assert_eq!(
        std::fs::read(data_dir.join(lock)).expect("data-bearing lock survives"),
        b"holder 4242\n",
        "nonempty lock bytes are retained"
    );
    assert!(
        directory_dir.join(lock).is_dir(),
        "a directory named as the lock is retained"
    );
    for id in [&data_lock, &directory_lock] {
        assert!(
            registry.find_task_binding(id).expect("lookup").is_some(),
            "retained bundle {id} keeps its binding"
        );
    }

    let connection =
        rusqlite::Connection::open(task_registry_path(&std::env::current_dir().unwrap()))
            .expect("open index");
    let healthy_rows: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM task_bundle_index WHERE task_id = ?1",
            [&healthy],
            |row| row.get(0),
        )
        .expect("count healthy index rows");
    assert_eq!(healthy_rows, 1, "the healthy neighbor stays indexed");
}

fn minimal_envelope(id: &str) -> orbit_types::task::TaskEnvelopeV2 {
    let now = chrono::Utc::now();
    orbit_types::task::TaskEnvelopeV2 {
        schema_version: orbit_types::task::TASK_ARTIFACT_SCHEMA_VERSION,
        id: id.to_string(),
        title: "t".to_string(),
        status: orbit_types::task::TaskStatus::Backlog,
        task_type: orbit_types::task::TaskType::Bug,
        priority: orbit_types::task::TaskPriority::Medium,
        complexity: None,
        pr_status: None,
        job_run_id: None,
        job_run_machine: None,
        crew: None,
        crew_source: None,
        orchestrator: None,
        orchestrator_model: None,
        orchestrator_model_source: None,
        origin: None,
        rule_fingerprint: None,
        relations: Vec::new(),
        tags: Vec::new(),
        required_tools: Vec::new(),
        granted_tools: Vec::new(),
        requires_labels: Vec::new(),
        not_before: None,
        context_files: Vec::new(),
        external_refs: Vec::new(),
        created_by: Some("test".to_string()),
        created_by_model: None,
        planned_by: None,
        implemented_by: None,
        created_at: now,
        updated_at: now,
        context_creation_sealed_at: None,
    }
}

fn seed_bindings(root: &std::path::Path, ids: &[String]) {
    let mut connection =
        rusqlite::Connection::open(task_registry_path(&std::env::current_dir().unwrap()))
            .expect("open registry");
    let tx = connection.transaction().expect("begin tx");
    let mut insert = tx
        .prepare(
            "INSERT INTO task_bundle_bindings
             (task_id, workspace_id, canonical_path, created_at, updated_at)
             VALUES (?1, ?2, ?3, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .expect("prepare insert");
    for id in ids {
        let path = root.join(id).to_string_lossy().into_owned();
        insert
            .execute(rusqlite::params![id, WORKSPACE, path])
            .expect("insert binding");
    }
    drop(insert);
    tx.commit().expect("commit bindings");
}

#[test]
fn replace_workspace_task_indexes_with_40000_registered_and_three_missing_stays_under_2kb() {
    if !support::isolated(
        "repair_gate::replace_workspace_task_indexes_with_40000_registered_and_three_missing_stays_under_2kb",
    ) {
        return;
    }
    let temp = TempDir::new().expect("tempdir");
    let registry = TaskRegistryStore::open(&task_registry_path(&std::env::current_dir().unwrap()))
        .expect("open registry");
    let _store = bound_store(&registry, &temp, WORKSPACE, "repo");

    let registered: Vec<String> = (0..40_000).map(|i| format!("ORB-{i:05}")).collect();
    seed_bindings(temp.path(), &registered);
    let missing = ["ORB-00007", "ORB-12345", "ORB-39999"];
    let template = minimal_envelope("ORB-00000");
    let envelopes: Vec<_> = registered
        .iter()
        .filter(|id| !missing.contains(&id.as_str()))
        .map(|id| {
            let mut env = template.clone();
            env.id = id.clone();
            env
        })
        .collect();

    let message = registry
        .replace_workspace_task_indexes(WORKSPACE, &envelopes)
        .expect_err("missing ids must fail rebuild")
        .to_string();
    assert!(
        message.len() < 2048,
        "error must stay under 2 KB, got {} bytes: {message}",
        message.len()
    );
    assert!(
        message.contains("expected 40000 registered, got 39997"),
        "{message}"
    );
    assert!(message.contains("missing 3 ["), "{message}");
    assert!(message.contains("unexpected 0 [none]"), "{message}");
    for id in missing {
        assert!(message.contains(id), "missing {id} in {message}");
    }
    assert!(
        !message.contains("ORB-00000"),
        "must not dump matching IDs: {message}"
    );
}

#[test]
fn replace_workspace_task_indexes_caps_missing_and_unexpected_at_ten() {
    if !support::isolated(
        "repair_gate::replace_workspace_task_indexes_caps_missing_and_unexpected_at_ten",
    ) {
        return;
    }
    let temp = TempDir::new().expect("tempdir");
    let registry = TaskRegistryStore::open(&task_registry_path(&std::env::current_dir().unwrap()))
        .expect("open registry");
    let _store = bound_store(&registry, &temp, WORKSPACE, "repo");

    let mut registered: Vec<String> = (0..15).map(|i| format!("MISS-{i:02}")).collect();
    registered.push("KEEP-00".to_string());
    seed_bindings(temp.path(), &registered);

    let mut envelopes: Vec<_> = (0..12)
        .map(|i| minimal_envelope(&format!("EXTRA-{i:02}")))
        .collect();
    envelopes.push(minimal_envelope("KEEP-00"));

    let message = registry
        .replace_workspace_task_indexes(WORKSPACE, &envelopes)
        .expect_err("mismatched ids must fail rebuild")
        .to_string();
    assert!(
        message.len() < 2048,
        "len={} message={message}",
        message.len()
    );
    assert!(
        message.contains("expected 16 registered, got 13"),
        "{message}"
    );
    assert!(message.contains("missing 15 ["), "{message}");
    assert!(message.contains("(+5 more)"), "{message}");
    assert!(message.contains("unexpected 12 ["), "{message}");
    assert!(message.contains("(+2 more)"), "{message}");
    for i in 0..10 {
        assert!(message.contains(&format!("MISS-{i:02}")), "{message}");
        assert!(message.contains(&format!("EXTRA-{i:02}")), "{message}");
    }
    assert!(!message.contains("MISS-10"), "{message}");
    assert!(!message.contains("MISS-14"), "{message}");
    assert!(!message.contains("EXTRA-10"), "{message}");
    assert!(!message.contains("EXTRA-11"), "{message}");
    assert!(!message.contains("KEEP-00"), "{message}");
}

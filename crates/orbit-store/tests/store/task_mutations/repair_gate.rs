use orbit_store::migrate::task::reindex_workspace;
use orbit_types::task::{TaskRelation, TaskRelationType};

use super::*;

const WORKSPACE: &str = "orbit-test-123456";

const RETIRED_WORKSPACE: &str = "orbit-test-654321";

const FOREIGN_TARGET: &str = "ZZZ-00001";

const HEALTHY_TASKS: usize = 5;

struct Fixture {
    _temp: TempDir,
    registry: TaskRegistryStore,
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

#[test]
fn rebuild_refusal_names_the_canonical_source_edge() {
    if !support::isolated("repair_gate::rebuild_refusal_names_the_canonical_source_edge") {
        return;
    }
    let fixture = degraded_fixture();
    let envelopes = fixture
        .registry
        .tasks_for_workspace(WORKSPACE)
        .unwrap()
        .iter()
        .map(|binding| {
            serde_yaml::from_slice::<TaskEnvelopeV2>(
                &std::fs::read(binding.canonical_path.join(TASK_ENVELOPE_FILE_NAME)).unwrap(),
            )
            .unwrap()
        })
        .collect::<Vec<_>>();

    let error = fixture
        .registry
        .replace_workspace_task_indexes(WORKSPACE, &envelopes)
        .expect_err("validator stays strict");
    assert!(
        error.to_string().contains(&format!(
            "{} spawned_from -> '{}'",
            fixture.source, fixture.target
        )),
        "the refusal must name the source and relation: {error}"
    );

    let unresolved = fixture
        .registry
        .unresolved_relation_targets(WORKSPACE, &envelopes)
        .expect("audit");
    assert_eq!(
        unresolved
            .iter()
            .map(|edge| (
                edge.source_task_id.as_str(),
                edge.relation_type.as_str(),
                edge.target_task_id.as_str(),
                edge.indexed
            ))
            .collect::<Vec<_>>(),
        vec![(
            fixture.source.as_str(),
            "spawned_from",
            fixture.target.as_str(),
            false
        )],
        "only the locally known task edge is unresolved, and the index lacks it"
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

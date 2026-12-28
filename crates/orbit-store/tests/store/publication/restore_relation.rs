//! Publication restore and relations to missing tasks. The index rebuild accepts
//! such a relation, so restore refuses one itself, before it moves or registers
//! a bundle, and its rollback must cope with one that was there before.

use orbit_store::maintenance::task_registry::task_workspaces_dir;
use orbit_types::task::TaskRelationType;

use super::*;

const SOURCE: &str = "ws_source";

const TARGET: &str = "ws_target";

const FINGERPRINT: &str = "ssh://source.test/orbit.git";

/// A parent and its child, with ids from `first_id`. `retire_parent` drops the
/// parent's binding, which leaves the child with a missing target.
fn linked_pair(
    root: &Path,
    partition: &str,
    first_id: u32,
    retire_parent: bool,
) -> (Coordinated, String, String) {
    let owner = Coordinated::open_with_fingerprint(root, partition, FINGERPRINT);
    owner.registry.seed_allocator_start(first_id).unwrap();
    let parent = owner.create_task("parent").id;
    let child = owner
        .create_task_with_status(
            "child",
            &["src/lib.rs"],
            TaskStatus::Backlog,
            Some(parent.clone()),
        )
        .id;
    if retire_parent {
        assert!(
            owner
                .registry
                .unregister_task_bundle(&parent, partition)
                .unwrap()
        );
    }
    (owner, parent, child)
}

fn publish(root: &Path, source: &Coordinated) -> PublicationFixture {
    PublicationFixture::publish(
        root,
        &source.registry,
        SOURCE,
        FINGERPRINT,
        "pub_relations",
        "hm_owner",
    )
}

fn sql(root: &Path, statement: &str) {
    Connection::open(task_registry_path(root))
        .unwrap()
        .execute_batch(statement)
        .unwrap();
}

#[test]
fn restore_with_a_missing_target_is_refused_before_it_changes_anything() {
    if !allocation_admission_isolated(
        "restore_relation::restore_with_a_missing_target_is_refused_before_it_changes_anything",
    ) {
        return;
    }
    let source_root = TempDir::new().unwrap();
    let (source, parent, child) = linked_pair(source_root.path(), SOURCE, 5, true);
    let publication = publish(source_root.path(), &source);

    let target_root = TempDir::new().unwrap();
    let target = registry_at(target_root.path());
    bind_with_fingerprint(&target, target_root.path(), TARGET, FINGERPRINT);
    // A rollback removes the binding again, so only a trigger can show that
    // none was ever inserted.
    sql(
        target_root.path(),
        "CREATE TABLE restore_audit (task_id TEXT NOT NULL);
         CREATE TRIGGER restore_audit_binding AFTER INSERT ON task_bundle_bindings
         BEGIN INSERT INTO restore_audit VALUES (NEW.task_id); END;",
    );
    let next = target.allocator_next_number().unwrap();
    let partition = task_workspaces_dir(target_root.path()).join(TARGET);
    let existed = partition.exists();

    let error = publication
        .restore(
            &target,
            target_root.path(),
            TARGET,
            PublicationRestoreMode::EmptyDestination,
        )
        .expect_err("a relation to a task neither side has");
    match &error {
        OrbitError::NotFound { id, guidance, .. } => {
            assert_eq!(id, &parent, "{error}");
            let guidance = guidance.as_deref().unwrap_or("");
            assert!(
                guidance.contains(&format!("{child} child_of -> '{parent}'")),
                "the refusal names the source, type and target: {guidance}"
            );
        }
        other => panic!("expected a task not-found diagnostic, got {other}"),
    }

    let registered: i64 = Connection::open(task_registry_path(target_root.path()))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM restore_audit", [], |row| row.get(0))
        .unwrap();
    assert_eq!(registered, 0, "no bundle was registered");
    assert_eq!(partition.exists(), existed, "no directory was created");
    assert!(target.tasks_for_workspace(TARGET).unwrap().is_empty());
    assert_eq!(target.allocator_next_number().unwrap(), next);
}

#[test]
fn restore_rolls_back_over_a_missing_target_that_was_there_before() {
    if !allocation_admission_isolated(
        "restore_relation::restore_rolls_back_over_a_missing_target_that_was_there_before",
    ) {
        return;
    }
    // Both restored tasks resolve: the parent is in the restored set.
    let source_root = TempDir::new().unwrap();
    let (source, parent, child) = linked_pair(source_root.path(), SOURCE, 5, false);
    let publication = publish(source_root.path(), &source);

    let target_root = TempDir::new().unwrap();
    let (target, missing, existing) = linked_pair(target_root.path(), TARGET, 100, true);
    // Unregistering a task keeps its files; the destination no longer has it.
    let partition = task_workspaces_dir(target_root.path()).join(TARGET);
    std::fs::remove_dir_all(partition.join(&missing)).unwrap();
    let next = target.registry.allocator_next_number().unwrap();
    sql(
        target_root.path(),
        &format!(
            "CREATE TRIGGER refuse_restored_row BEFORE INSERT ON task_bundle_index
             WHEN NEW.task_id = '{child}'
             BEGIN SELECT RAISE(ABORT, 'refused by the fixture'); END;"
        ),
    );
    let restore = || {
        publication.restore(
            &target.registry,
            target_root.path(),
            TARGET,
            PublicationRestoreMode::AllowIdenticalRetry,
        )
    };
    let bound = || {
        target
            .registry
            .tasks_for_workspace(TARGET)
            .unwrap()
            .into_iter()
            .map(|binding| binding.task_id)
            .collect::<Vec<_>>()
    };
    let indexed = || {
        target
            .registry
            .indexed_task_versions_for_workspace(TARGET)
            .unwrap()
            .into_keys()
            .collect::<Vec<_>>()
    };

    let error = restore().expect_err("the rebuild fails after the bundles moved");
    assert!(
        error.to_string().contains("refused by the fixture"),
        "{error}"
    );
    assert_eq!(bound(), vec![existing.clone()]);
    assert_eq!(indexed(), vec![existing.clone()]);
    assert_eq!(
        target
            .registry
            .indexed_relation_targets(TARGET, &existing, TaskRelationType::ChildOf)
            .unwrap(),
        vec![missing],
        "the rollback rebuilt the index with the earlier missing target"
    );
    for id in [&parent, &child] {
        assert!(!partition.join(id).exists(), "{id}: bundle removed");
    }
    assert_eq!(target.registry.allocator_next_number().unwrap(), next);

    // The missing target already there does not stop a restore that adds none.
    sql(target_root.path(), "DROP TRIGGER refuse_restored_row;");
    restore().expect("restore beside an existing missing target");
    assert_eq!(indexed(), vec![parent, child, existing]);
}

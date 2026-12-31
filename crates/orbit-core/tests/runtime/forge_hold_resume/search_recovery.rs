//! Recovery at the owner sweep, task mutation and lexical store boundaries.

use orbit_core::app::{search, task};
use orbit_store::contract::TaskDocumentUpdateParams;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::{Fixture, find_task_events_log, run_isolated_test};

fn add_task(fx: &Fixture) -> String {
    task::add_task(
        &fx.runtime,
        task::TaskAddParams {
            title: "Search recovery".into(),
            description: "originalbeacon".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
}

#[test]
fn stale_repair_cannot_settle_a_new_mark_after_a_rebuild_and_sweep() {
    if run_isolated_test(
        "forge_hold_resume::search_recovery::stale_repair_cannot_settle_a_new_mark_after_a_rebuild_and_sweep",
    ) {
        return;
    }
    let fx = Fixture::new();
    let path = &fx.runtime.base().persistence().semantic_db;
    assert!(!path.exists());
    fx.tick();
    assert!(!path.exists(), "an idle owner sweep opened the index");

    let id = add_task(&fx);
    let stored = fx.runtime.stored();
    let coordination = stored.stores().task_coordination();
    coordination.set_search_repair_pending(&id, true).unwrap();
    let old = coordination.search_repair_state(&id).unwrap().unwrap();
    search::search_reindex(stored).unwrap();
    assert_eq!(
        coordination.search_repair_state(&id).unwrap().as_deref(),
        Some(old.as_str())
    );
    fx.tick();
    assert!(coordination.pending_search_repairs().unwrap().is_empty());

    // A writer marks a newer revision while a second repair still has the old token.
    coordination.set_search_repair_pending(&id, true).unwrap();
    assert!(
        !coordination
            .settle_search_repair_if_unchanged(&id, Some(&old))
            .unwrap()
    );
    // Model a newer mark winning after settlement read the matching token.
    // The conditional UPDATE then affects zero rows.
    let current = coordination.search_repair_state(&id).unwrap().unwrap();
    let db = rusqlite::Connection::open(fx.global.join("orbit.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER supersede_repair BEFORE UPDATE ON task_coordination_rows
         WHEN OLD.kind = 'search-repair-v1' AND NEW.payload_json = 'false'
         BEGIN
           UPDATE task_coordination_rows SET payload_json = 'pending:42'
             WHERE workspace_id = OLD.workspace_id AND kind = OLD.kind AND row_id = OLD.row_id;
           SELECT RAISE(IGNORE);
         END;",
    )
    .unwrap();
    assert!(
        !coordination
            .settle_search_repair_if_unchanged(&id, Some(&current))
            .unwrap()
    );
    assert_eq!(
        coordination.search_repair_state(&id).unwrap().as_deref(),
        Some("pending:42")
    );
    assert_eq!(coordination.pending_search_repairs().unwrap(), [id]);
}

#[test]
fn repair_recovers_task_fields_while_sidecars_are_damaged() {
    if run_isolated_test(
        "forge_hold_resume::search_recovery::repair_recovers_task_fields_while_sidecars_are_damaged",
    ) {
        return;
    }
    let fx = Fixture::new();
    let id = add_task(&fx);
    let stores = fx.runtime.stored().stores();
    let index = stores.lexical_index().unwrap().store().unwrap();
    let events = find_task_events_log(fx._root.path(), &id);
    let bundle = events.parent().unwrap();
    for (sidecar, text) in [
        ("comments.jsonl", "commentfailurebeacon"),
        ("artifacts/manifest.yaml", "manifestfailurebeacon"),
    ] {
        // Save a revision without refreshing the lexical index.
        stores
            .task_documents()
            .update_task_document(
                &id,
                TaskDocumentUpdateParams {
                    actor: "test".into(),
                    description: Some(text.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        stores
            .task_coordination()
            .set_search_repair_pending(&id, true)
            .unwrap();
        let path = bundle.join(sidecar);
        let original = path
            .try_exists()
            .unwrap()
            .then(|| std::fs::read(&path).unwrap());
        std::fs::write(&path, b"{invalid\n{}\n").unwrap();
        assert!(stores.tasks().get_task(&id).is_err());
        fx.tick();
        assert!(
            index.substring_task_ids(text).unwrap().contains(&id),
            "{sidecar}"
        );
        assert!(!index.sidecar_indexed_task_ids().unwrap().contains(&id));
        assert!(
            stores
                .task_coordination()
                .pending_search_repairs()
                .unwrap()
                .contains(&id)
        );

        match original {
            Some(bytes) => std::fs::write(path, bytes).unwrap(),
            None => std::fs::remove_file(path).unwrap(),
        }
        fx.tick();
        assert!(index.sidecar_indexed_task_ids().unwrap().contains(&id));
        assert!(
            stores
                .task_coordination()
                .pending_search_repairs()
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn guarded_delete_retracts_an_in_flight_repair() {
    if run_isolated_test(
        "forge_hold_resume::search_recovery::guarded_delete_retracts_an_in_flight_repair",
    ) {
        return;
    }
    let fx = Fixture::new();
    let id = add_task(&fx);
    let stores = fx.runtime.stored().stores();
    stores
        .task_coordination()
        .set_search_repair_pending(&id, true)
        .unwrap();
    let (snapshot, ready) = mpsc::channel();
    let (deleted, done) = mpsc::channel::<()>();
    let runtime = fx.runtime.clone();
    let repair = std::thread::spawn(move || {
        task::with_search_index_write_checkpoint(
            move || {
                snapshot.send(()).unwrap();
                // Let an unguarded cascade finish before publishing. A serialized
                // cascade waits for this snapshot to be released.
                let _ = done.recv_timeout(Duration::from_secs(1));
            },
            || task::repair_search_for_test(&runtime, Instant::now() + Duration::from_secs(10)),
        )
        .unwrap();
    });
    ready.recv_timeout(Duration::from_secs(10)).unwrap();
    task::delete_task_guarded(fx.runtime.stored(), &id, true).unwrap();
    drop(deleted);
    repair.join().unwrap();
    let index = stores.lexical_index().unwrap().store().unwrap();
    assert_eq!(index.stats().unwrap().chunks, 0);
    assert!(!index.sidecar_indexed_task_ids().unwrap().contains(&id));
}

fn plant_pending_write(
    bundle: &std::path::Path,
    task_id: &str,
    commit_file: &str,
    envelope_sha256: String,
    comments_len: u64,
    manifest_sha256: Option<&str>,
    published_sha256: Option<&str>,
) {
    use orbit_types::task::{
        TASK_ACCEPTANCE_FILE_NAME, TASK_DESCRIPTION_FILE_NAME, TASK_EVENTS_FILE_NAME,
        TASK_EXECUTION_SUMMARY_FILE_NAME, TASK_PLAN_FILE_NAME,
    };
    let documents: serde_json::Map<String, serde_json::Value> = [
        TASK_DESCRIPTION_FILE_NAME,
        TASK_ACCEPTANCE_FILE_NAME,
        TASK_PLAN_FILE_NAME,
        TASK_EXECUTION_SUMMARY_FILE_NAME,
    ]
    .into_iter()
    .map(|name| {
        let body = std::fs::read_to_string(bundle.join(name)).unwrap();
        (name.to_string(), serde_json::Value::String(body))
    })
    .collect();
    let events_len =
        std::fs::metadata(bundle.join(TASK_EVENTS_FILE_NAME)).map_or(0, |meta| meta.len());
    let mut journal = serde_json::json!({
        "schema_version": 2,
        "events_len": events_len,
        "comments_len": comments_len,
        "envelope_sha256": envelope_sha256,
        "documents": documents,
        "target": task_id,
        "generation": 1,
        "phase": "prepared",
        "commit_file": commit_file,
    });
    if let Some(manifest_sha256) = manifest_sha256 {
        journal["manifest_sha256"] = manifest_sha256.into();
    }
    if let Some(published_sha256) = published_sha256 {
        journal["published_sha256"] = published_sha256.into();
    }
    std::fs::write(
        bundle.join(".pending-write.yaml"),
        serde_yaml::to_string(&journal).unwrap(),
    )
    .unwrap();
}

#[test]
fn repair_recovers_task_fields_across_pending_write_states() {
    if run_isolated_test(
        "forge_hold_resume::search_recovery::repair_recovers_task_fields_across_pending_write_states",
    ) {
        return;
    }
    let fx = Fixture::new();
    let id = add_task(&fx);
    let stores = fx.runtime.stored().stores();
    let index = stores.lexical_index().unwrap().store().unwrap();
    let events = find_task_events_log(fx._root.path(), &id);
    let bundle = events.parent().unwrap();
    let pending_path = bundle.join(".pending-write.yaml");
    let comments_path = bundle.join("comments.jsonl");

    // 1. Unsettled artifact-manifest pending write: task-only fallback succeeds,
    // indexes without sidecar coverage, and keeps the repair mark pending.
    stores
        .task_documents()
        .update_task_document(
            &id,
            TaskDocumentUpdateParams {
                actor: "test".into(),
                description: Some("unsettledmanifestbeacon".into()),
                ..Default::default()
            },
        )
        .unwrap();
    stores
        .task_coordination()
        .set_search_repair_pending(&id, true)
        .unwrap();
    let envelope_sha = orbit_common::security::release::sha256_hex(
        std::fs::read(bundle.join("task.yaml")).unwrap(),
    );
    plant_pending_write(
        bundle,
        &id,
        "artifact_manifest",
        envelope_sha.clone(),
        std::fs::metadata(&comments_path).map_or(0, |meta| meta.len()),
        Some(&"0".repeat(64)),
        Some(&"f".repeat(64)),
    );
    assert!(stores.tasks().get_task(&id).is_err());
    assert_eq!(
        stores
            .tasks()
            .get_task_search_fields(&id)
            .unwrap()
            .description,
        "unsettledmanifestbeacon"
    );
    fx.tick();
    assert!(
        index
            .substring_task_ids("unsettledmanifestbeacon")
            .unwrap()
            .contains(&id)
    );
    assert!(!index.sidecar_indexed_task_ids().unwrap().contains(&id));
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .contains(&id)
    );
    std::fs::remove_file(&pending_path).unwrap();

    // 2. Aborted pre-image pending write alongside damaged comments.jsonl:
    // ignores comment bounds/parsing, restores pre-image documents, and keeps
    // the repair mark pending.
    stores
        .task_documents()
        .update_task_document(
            &id,
            TaskDocumentUpdateParams {
                actor: "test".into(),
                description: Some("preimagependingbeacon".into()),
                ..Default::default()
            },
        )
        .unwrap();
    stores
        .task_coordination()
        .set_search_repair_pending(&id, true)
        .unwrap();
    let envelope_sha = orbit_common::security::release::sha256_hex(
        std::fs::read(bundle.join("task.yaml")).unwrap(),
    );
    let original_comments = comments_path
        .try_exists()
        .unwrap()
        .then(|| std::fs::read(&comments_path).unwrap());
    plant_pending_write(bundle, &id, "envelope", envelope_sha, 64, None, None);
    std::fs::write(bundle.join("description.md"), "abortedtailbeacon").unwrap();
    std::fs::write(&comments_path, b"{invalid").unwrap();
    assert!(stores.tasks().get_task(&id).is_err());
    assert_eq!(
        stores
            .tasks()
            .get_task_search_fields(&id)
            .unwrap()
            .description,
        "preimagependingbeacon"
    );
    fx.tick();
    assert!(
        index
            .substring_task_ids("preimagependingbeacon")
            .unwrap()
            .contains(&id)
    );
    assert!(
        !index
            .substring_task_ids("abortedtailbeacon")
            .unwrap()
            .contains(&id)
    );
    assert!(!index.sidecar_indexed_task_ids().unwrap().contains(&id));
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .contains(&id)
    );
    match original_comments {
        Some(bytes) => std::fs::write(&comments_path, bytes).unwrap(),
        None => std::fs::remove_file(&comments_path).unwrap(),
    }
    std::fs::write(bundle.join("description.md"), "preimagependingbeacon").unwrap();

    // 3. Unsettled envelope pending write is still refused.
    plant_pending_write(
        bundle,
        &id,
        "envelope",
        "0".repeat(64),
        0,
        None,
        Some(&"f".repeat(64)),
    );
    assert!(stores.tasks().get_task_search_fields(&id).is_err());
    fx.tick();
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .contains(&id)
    );
}

#[test]
fn lock_busy_row_read_does_not_drop_sidecar_coverage() {
    if run_isolated_test(
        "forge_hold_resume::search_recovery::lock_busy_row_read_does_not_drop_sidecar_coverage",
    ) {
        return;
    }
    let fx = Fixture::new();
    let id = add_task(&fx);
    task::update_task_as_human(
        &fx.runtime,
        &id,
        task::TaskUpdateParams {
            comment: Some("sidecarcommentbeacon".into()),
            ..Default::default()
        },
        "test".into(),
    )
    .unwrap();
    let stores = fx.runtime.stored().stores();
    let index = stores.lexical_index().unwrap().store().unwrap();
    assert!(index.sidecar_indexed_task_ids().unwrap().contains(&id));
    assert!(
        index
            .substring_task_ids("sidecarcommentbeacon")
            .unwrap()
            .contains(&id)
    );

    // Foreground write encountering a transient lock-busy row read keeps
    // existing sidecar coverage and marks the task for pending repair.
    let busy = || {
        Some(orbit_common::OrbitError::StorageLockBusy {
            layer: orbit_common::StorageLayer::Store,
            message: "injected lock-busy row read".into(),
        })
    };
    task::with_search_row_read_checkpoint(busy, || {
        task::update_task_as_human(
            &fx.runtime,
            &id,
            task::TaskUpdateParams {
                description: Some("busyupdatebeacon".into()),
                ..Default::default()
            },
            "test".into(),
        )
        .unwrap()
    });
    assert!(index.sidecar_indexed_task_ids().unwrap().contains(&id));
    assert!(
        index
            .substring_task_ids("sidecarcommentbeacon")
            .unwrap()
            .contains(&id)
    );
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .contains(&id)
    );

    // Repair sweep encountering a transient lock-busy row read also keeps
    // sidecar coverage and leaves the repair mark pending.
    task::with_search_row_read_checkpoint(busy, || {
        task::repair_search_for_test(&fx.runtime, Instant::now() + Duration::from_secs(10)).unwrap()
    });
    assert!(index.sidecar_indexed_task_ids().unwrap().contains(&id));
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .contains(&id)
    );

    // A healthy repair pass picks up the updated description and clears the mark.
    fx.tick();
    assert!(
        index
            .substring_task_ids("busyupdatebeacon")
            .unwrap()
            .contains(&id)
    );
    assert!(index.sidecar_indexed_task_ids().unwrap().contains(&id));
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn foreground_write_marks_pending_repair_on_sidecar_fallback() {
    if run_isolated_test(
        "forge_hold_resume::search_recovery::foreground_write_marks_pending_repair_on_sidecar_fallback",
    ) {
        return;
    }
    let fx = Fixture::new();
    let id = add_task(&fx);
    task::update_task_as_human(
        &fx.runtime,
        &id,
        task::TaskUpdateParams {
            comment: Some("originalcommentbeacon".into()),
            ..Default::default()
        },
        "test".into(),
    )
    .unwrap();
    let stores = fx.runtime.stored().stores();
    let index = stores.lexical_index().unwrap().store().unwrap();
    assert!(index.sidecar_indexed_task_ids().unwrap().contains(&id));
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .is_empty()
    );

    let events = find_task_events_log(fx._root.path(), &id);
    let comments_path = events.parent().unwrap().join("comments.jsonl");
    let original_comments = std::fs::read(&comments_path).unwrap();
    let corrupt_path = comments_path.clone();

    task::with_search_row_read_checkpoint(
        move || {
            std::fs::write(&corrupt_path, b"{invalid\n{}\n").unwrap();
            None
        },
        || {
            task::update_task_as_human(
                &fx.runtime,
                &id,
                task::TaskUpdateParams {
                    description: Some("foregroundfallbackbeacon".into()),
                    ..Default::default()
                },
                "test".into(),
            )
            .unwrap()
        },
    );
    assert!(
        index
            .substring_task_ids("foregroundfallbackbeacon")
            .unwrap()
            .contains(&id)
    );
    assert!(!index.sidecar_indexed_task_ids().unwrap().contains(&id));
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .contains(&id)
    );

    std::fs::write(&comments_path, original_comments).unwrap();
    fx.tick();
    assert!(index.sidecar_indexed_task_ids().unwrap().contains(&id));
    assert!(
        index
            .substring_task_ids("originalcommentbeacon")
            .unwrap()
            .contains(&id)
    );
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn repair_keeps_a_pending_mark_when_settled_before_its_shard_lock() {
    if run_isolated_test(
        "forge_hold_resume::search_recovery::repair_keeps_a_pending_mark_when_settled_before_its_shard_lock",
    ) {
        return;
    }
    let fx = Fixture::new();
    let healthy = add_task(&fx);
    let damaged = add_task(&fx);
    task::update_task_as_human(
        &fx.runtime,
        &damaged,
        task::TaskUpdateParams {
            comment: Some("settledcommentbeacon".into()),
            ..Default::default()
        },
        "test".into(),
    )
    .unwrap();
    let stores = fx.runtime.stored().stores();
    let coordination = stores.task_coordination();
    let index = stores.lexical_index().unwrap().store().unwrap();
    assert!(index.sidecar_indexed_task_ids().unwrap().contains(&damaged));

    let events = find_task_events_log(fx._root.path(), &damaged);
    let comments_path = events.parent().unwrap().join("comments.jsonl");
    let original_comments = std::fs::read(&comments_path).unwrap();
    std::fs::write(&comments_path, b"{invalid\n{}\n").unwrap();
    assert!(stores.tasks().get_task(&damaged).is_err());
    coordination
        .set_search_repair_pending(&healthy, true)
        .unwrap();
    coordination
        .set_search_repair_pending(&damaged, true)
        .unwrap();

    // The sweep snapshots both pending marks. A concurrent writer then settles
    // them before the damaged task's shard lock is taken, so its repair state
    // is no longer pending when the sidecar fallback runs.
    let runtime = fx.runtime.clone();
    let ids = [healthy.clone(), damaged.clone()];
    task::with_search_row_read_checkpoint(
        move || {
            let coordination = runtime.stored().stores().task_coordination();
            for id in &ids {
                coordination.settle_search_repair(id).unwrap();
            }
            None
        },
        || {
            task::repair_search_for_test(&fx.runtime, Instant::now() + Duration::from_secs(10))
                .unwrap()
        },
    );
    assert!(!index.sidecar_indexed_task_ids().unwrap().contains(&damaged));
    assert!(
        !index
            .substring_task_ids("settledcommentbeacon")
            .unwrap()
            .contains(&damaged)
    );
    assert_eq!(
        coordination.pending_search_repairs().unwrap(),
        vec![damaged.clone()]
    );

    std::fs::write(&comments_path, original_comments).unwrap();
    fx.tick();
    assert!(index.sidecar_indexed_task_ids().unwrap().contains(&damaged));
    assert!(
        index
            .substring_task_ids("settledcommentbeacon")
            .unwrap()
            .contains(&damaged)
    );
    assert!(coordination.pending_search_repairs().unwrap().is_empty());
}

#[test]
fn foreground_write_marks_pending_repair_when_fallback_fields_read_is_lock_busy() {
    if run_isolated_test(
        "forge_hold_resume::search_recovery::foreground_write_marks_pending_repair_when_fallback_fields_read_is_lock_busy",
    ) {
        return;
    }
    let fx = Fixture::new();
    let id = add_task(&fx);
    task::update_task_as_human(
        &fx.runtime,
        &id,
        task::TaskUpdateParams {
            comment: Some("lockbusycommentbeacon".into()),
            ..Default::default()
        },
        "test".into(),
    )
    .unwrap();
    let stores = fx.runtime.stored().stores();
    let index = stores.lexical_index().unwrap().store().unwrap();
    assert!(index.sidecar_indexed_task_ids().unwrap().contains(&id));
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .is_empty()
    );

    let events = find_task_events_log(fx._root.path(), &id);
    let comments_path = events.parent().unwrap().join("comments.jsonl");
    let original_comments = std::fs::read(&comments_path).unwrap();
    let corrupt_path = comments_path.clone();

    // Sidecars are unreadable, so the row read fails and the fallback fields
    // read then hits transient lock contention.
    task::with_search_row_read_checkpoint(
        move || {
            std::fs::write(&corrupt_path, b"{invalid\n{}\n").unwrap();
            None
        },
        || {
            task::with_search_fields_read_checkpoint(
                || {
                    Some(orbit_common::OrbitError::StorageLockBusy {
                        layer: orbit_common::StorageLayer::Store,
                        message: "injected lock-busy fields read".into(),
                    })
                },
                || {
                    task::update_task_as_human(
                        &fx.runtime,
                        &id,
                        task::TaskUpdateParams {
                            description: Some("lockbusyfallbackbeacon".into()),
                            ..Default::default()
                        },
                        "test".into(),
                    )
                    .unwrap()
                },
            )
        },
    );
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .contains(&id)
    );
    // The lock-busy result aborted the fallback before any index write, so the
    // prior coverage survives and the new description is not yet searchable.
    assert!(index.sidecar_indexed_task_ids().unwrap().contains(&id));
    assert!(
        !index
            .substring_task_ids("lockbusyfallbackbeacon")
            .unwrap()
            .contains(&id)
    );

    std::fs::write(&comments_path, original_comments).unwrap();
    fx.tick();
    assert!(
        index
            .substring_task_ids("lockbusyfallbackbeacon")
            .unwrap()
            .contains(&id)
    );
    assert!(index.sidecar_indexed_task_ids().unwrap().contains(&id));
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .is_empty()
    );
}

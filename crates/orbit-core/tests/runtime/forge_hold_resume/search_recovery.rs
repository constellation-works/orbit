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

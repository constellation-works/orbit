//! A record a resident read cannot decode is an error or a skipped row, never
//! an empty or healthy answer.

use super::*;

/// Replace `id`'s event log with text that decodes as no event row.
pub(crate) fn corrupt_event_log(runtime: &Run, id: &str) {
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    use orbit_types::task::TASK_EVENTS_FILE_NAME;

    let base = runtime.base();
    let registry = TaskRegistryStore::open(&task_registry_path(&base.global_root())).unwrap();
    let path = registry
        .canonical_task_bundle_path(&base.workspace_id().unwrap(), id)
        .unwrap()
        .join(TASK_EVENTS_FILE_NAME);
    // A bad last line alone is a torn append the reader drops.
    std::fs::write(path, "not an event row\nnor is this\n").unwrap();
    assert!(task::get_task_history(runtime.stored(), id).is_err());
}

fn a_handoff_does_not_settle_past_a_corrupt_control_record() {
    let fx = fixture();
    let (_, mandate) = fx.watched_mandate("Watched slice");
    let (run, brief) = fx.start_cycle(&mandate, "handoff", Utc::now());
    fx.checkpoint_with_outcome(&brief, &run, "handoff");
    fx.append_history(&mandate, "resident_control", "{not a control".into());

    let error = resident::finish_resident_cycle(&fx.runtime, &run).unwrap_err();

    assert!(error.to_string().contains("control"), "{error}");
    assert_eq!(fx.task_status(&mandate), TaskStatus::InProgress);
}

fn the_list_skips_only_the_mandate_it_cannot_read() {
    let fx = fixture();
    let (_, readable) = fx.watched_mandate("Readable slice");
    let (_, unreadable) = fx.watched_mandate("Unreadable slice");
    corrupt_event_log(&fx.runtime, &unreadable);

    let listed = fx.operator_call("orbit.resident.list", json!({}));

    let text = listed.to_string();
    assert!(text.contains(&readable), "{listed}");
    assert!(!text.contains(&unreadable), "{listed}");
}

fn a_brief_refuses_when_a_requests_task_cannot_be_read() {
    let fx = fixture();
    let (_, mandate) = fx.watched_mandate("Watched slice");
    let holder = fx.task("Holds the decision request");
    let now = Utc::now();
    let (run, brief) = fx.start_cycle(&mandate, "asks", now);
    for (id, task) in [("absent", "ORB-99999999991"), ("held", holder.as_str())] {
        let request = json!({
            "kind": "resident.request", "schema": 1, "mandate": mandate,
            "cycle": brief["cycle"], "id": id, "decision_request": format!("dreq-{id}"),
            "task": task, "class": "product_scope", "question": "Proceed?",
            "recommended": "Yes", "blocking": false, "blocks": []
        });
        fx.update_task(
            &mandate,
            TaskUpdateParams {
                comment: Some(request.to_string()),
                ..Default::default()
            },
        );
    }
    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);

    // A request naming a task this workspace does not hold is still skipped.
    let (run, brief) = fx.start_cycle(&mandate, "readable", now + Duration::hours(3));
    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);

    corrupt_event_log(&fx.runtime, &holder);
    let run = fx.cycle_run(&mandate, "unreadable");
    resident::begin_resident_cycle(&fx.runtime, &run, now + Duration::hours(6))
        .expect_err("an unreadable decision request is not an empty one");
}

crate::scenario_table!(
    unreadable_record_scenarios,
    a_handoff_does_not_settle_past_a_corrupt_control_record,
    the_list_skips_only_the_mandate_it_cannot_read,
    a_brief_refuses_when_a_requests_task_cannot_be_read,
);

use orbit_core::runtime::stored::locks::{
    active_task_lock_holders, lock_holder_index, task_lock_overlaps,
};
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{NO_DRAIN_TAG, TaskComplexity, TaskHistoryEntry};

use super::*;

fn add(runtime: &Run, title: &str, file: &str, status: TaskStatus) -> String {
    std::fs::write(runtime.base().paths().repo_root.join(file), "fixture\n").unwrap();
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.into(),
            description: format!("Fixture task: {title}"),
            acceptance_criteria: vec!["Fixture task is observable.".into()],
            plan: "Fixture plan.".into(),
            complexity: TaskComplexity::Medium,
            context_files: vec![format!("file:{file}")],
            status: Some(status),
            ..Default::default()
        },
    )
    .unwrap()
    .id
}

/// Record that the task entered `status` `hours` ago, the way a transition does.
fn entered(runtime: &Run, id: &str, status: TaskStatus, hours: i64) {
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(runtime),
        id,
        TaskAutomationUpdate {
            append_history: vec![
                TaskHistoryEntry::new(Utc::now() - Duration::hours(hours), "fixture", "status")
                    .with_status_change(Some(TaskStatus::InProgress), Some(status)),
            ],
            ..Default::default()
        },
    )
    .unwrap();
}

fn items(runtime: &Run) -> Vec<Value> {
    let response = call(
        runtime,
        json!({"kind": "parked_lock"}),
        &session(McpCapability::Operator),
    );
    assert_eq!(response["degraded"], json!([]), "{response}");
    response["items"].as_array().unwrap().clone()
}

fn review_parked_holder_is_reported_with_the_task_it_blocks_and_clears_on_release() {
    crate::scenarios::require_isolated_mutable_fixture("parked lock fixture");
    let (_root, runtime) = attention_runtime();
    let holder = add(&runtime, "Review holder", "shared.txt", TaskStatus::Review);
    let blocked = add(&runtime, "Blocked", "shared.txt", TaskStatus::Backlog);
    // Disjoint footprint: eligible, but nothing keeps it out.
    add(&runtime, "Free", "free.txt", TaskStatus::Backlog);

    // A review that has just begun is not yet an item.
    assert_eq!(items(&runtime), Vec::<Value>::new());

    entered(&runtime, &holder, TaskStatus::Review, 5);
    let found = items(&runtime);
    assert_eq!(found.len(), 1, "{found:?}");
    let item = &found[0];
    assert_eq!(item["kind"], "parked_lock");
    assert_eq!(item["refs"]["task_id"], json!(holder));
    assert_eq!(item["detail"]["blocked"], json!([blocked]));
    assert_eq!(item["detail"]["blocked_count"], 1);
    assert_eq!(item["detail"]["parked_as"], "review");
    assert!(
        (5 * 3600..5 * 3600 + 600).contains(&item["age_seconds"].as_u64().unwrap()),
        "{item}"
    );
    assert!(
        item["reason"].as_str().unwrap().contains(&blocked),
        "{item}"
    );

    // The holder leaves review: the lock releases and the item clears.
    settle_task(&runtime, &holder);
    assert_eq!(items(&runtime), Vec::<Value>::new());
}

fn in_progress_no_drain_holder_guidance_never_offers_tag_removal_as_release() {
    crate::scenarios::require_isolated_mutable_fixture("parked lock fixture");
    let (_root, runtime) = attention_runtime();
    std::fs::write(
        runtime.base().paths().repo_root.join("shared.txt"),
        "fixture\n",
    )
    .unwrap();
    let holder = task::add_task(
        &runtime,
        TaskAddParams {
            title: "In-progress no-drain holder".into(),
            description: "Fixture task: in-progress no-drain holder.".into(),
            acceptance_criteria: vec!["Fixture task is observable.".into()],
            plan: "Fixture plan.".into(),
            complexity: TaskComplexity::Medium,
            context_files: vec!["file:shared.txt".into()],
            status: Some(TaskStatus::InProgress),
            tags: vec![NO_DRAIN_TAG.into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let blocked = add(&runtime, "Blocked", "shared.txt", TaskStatus::Backlog);

    entered(&runtime, &holder, TaskStatus::InProgress, 5);
    let found = items(&runtime);
    assert_eq!(found.len(), 1, "{found:?}");
    let item = &found[0];
    assert_eq!(item["kind"], "parked_lock");
    assert_eq!(item["refs"]["task_id"], json!(holder));
    assert_eq!(item["detail"]["parked_as"], "in-progress, no-drain");
    assert_eq!(item["detail"]["blocked"], json!([blocked]));
    let summary = item["next"]["summary"].as_str().unwrap();
    assert!(
        summary.contains("finish it or send it back"),
        "in-progress guidance must name a lock-releasing move: {item}"
    );
    assert!(
        !summary.contains("remove no-drain"),
        "removing no-drain alone does not release an in-progress lock: {item}"
    );

    // Removing the tag un-parks the holder so the item clears, but the
    // in-progress lock still overlaps the blocked task at admission.
    task::update_task_as_human(
        &runtime,
        &holder,
        TaskUpdateParams {
            tags: Some(Vec::new()),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
    assert_eq!(items(&runtime), Vec::<Value>::new());
    let tasks = task::observe_task_metadata(runtime.stored()).unwrap();
    let holder_task = tasks
        .iter()
        .find(|task| task.id == holder)
        .expect("holder still exists");
    let blocked_task = tasks
        .iter()
        .find(|task| task.id == blocked)
        .expect("blocked task still exists");
    assert_eq!(holder_task.status, TaskStatus::InProgress);
    let workspace_root = runtime.base().paths().repo_root.as_path();
    let unlocked = runtime.base().unlocked_context_paths();
    let lock_modes = runtime.base().footprint_lock_modes();
    let holders = active_task_lock_holders(tasks.iter(), workspace_root, unlocked);
    assert!(
        holders.values().any(|ids| ids.contains(&holder)),
        "the un-tagged in-progress holder still holds its surface: {holders:?}"
    );
    let holder_index = lock_holder_index(&holders);
    let overlaps = task_lock_overlaps(
        blocked_task,
        &holder_index,
        workspace_root,
        unlocked,
        lock_modes,
    );
    assert!(
        overlaps
            .iter()
            .any(|overlap| overlap.locking_task_id == holder),
        "the blocked backlog task still overlaps the holder after tag removal"
    );
}

crate::scenario_table!(
    parked_lock,
    review_parked_holder_is_reported_with_the_task_it_blocks_and_clears_on_release,
    in_progress_no_drain_holder_guidance_never_offers_tag_removal_as_release,
);

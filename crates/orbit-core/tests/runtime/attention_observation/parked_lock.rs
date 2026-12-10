use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{TaskComplexity, TaskHistoryEntry};

use super::*;

fn add(runtime: &OrbitRuntime, title: &str, file: &str, status: TaskStatus) -> String {
    std::fs::write(runtime.paths().repo_root.join(file), "fixture\n").unwrap();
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
fn entered(runtime: &OrbitRuntime, id: &str, status: TaskStatus, hours: i64) {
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

fn items(runtime: &OrbitRuntime) -> Vec<Value> {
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

crate::scenario_table!(
    parked_lock,
    review_parked_holder_is_reported_with_the_task_it_blocks_and_clears_on_release,
);

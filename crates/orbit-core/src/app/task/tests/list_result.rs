use serde_json::json;

use crate::adapter::tool_execution::run_tool;
use crate::app::task::tests::task::{enter_isolated_child, test_runtime};
use crate::app::task::{self, TaskAddParams};
use crate::app::task::{TaskListResultPolicy, TaskListResultProfile};

#[test]
fn empty_projections_are_compact_or_rejected() {
    if !enter_isolated_child(module_path!(), "empty_projections_are_compact_or_rejected") {
        return;
    }
    let (_root, runtime) = test_runtime();
    task::add_task(
        &runtime,
        TaskAddParams {
            title: "List fixture".into(),
            description: "Long description".into(),
            ..Default::default()
        },
    )
    .unwrap();
    for mut input in [json!({"fields": []}), json!({"fields": ""})] {
        let policy = TaskListResultPolicy::for_call(
            "orbit.task.list",
            &input,
            TaskListResultProfile::Default,
        );
        policy.apply_compact_hint(&mut input);
        match run_tool(&runtime, "orbit.task.list", input) {
            Ok(output) => {
                let result = policy.finalize(output);
                let rows = result["tasks"].as_array().unwrap();
                assert!(!rows.is_empty());
                assert!(
                    rows.iter().all(|row| row.get("description").is_none()),
                    "{result}"
                );
            }
            Err(orbit_common::OrbitError::InvalidInput(_)) => {}
            Err(error) => panic!("unexpected list error: {error}"),
        }
    }
}

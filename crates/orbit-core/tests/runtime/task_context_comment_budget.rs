//! The implementer envelope's comment budget keeps human and orchestrator
//! comments ahead of task-pilot assessments: a re-piloted task's superseded
//! assessment JSON must not push steering out of the agent's context, and
//! only the latest assessment is carried, as its summary line [ORB-23676].

use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::OrbitRuntime;
use orbit_engine::Dispatch;
use serde_json::{Value, json};
use tempfile::TempDir;

fn pilot_comment(runtime: &OrbitRuntime, task: &str, rationale: &str) {
    let assessment = json!({
        "disposition": "selectors", "confidence": "high", "recommended_crew": "fixture-crew",
        "recommended_complexity": "medium",
        "assessment_rationale": rationale,
        "padding": "x".repeat(6 * 1024),
    });
    let message = format!(
        "operation_id={}\n{}",
        "a".repeat(64),
        json!({ "assessment": assessment })
    );
    comment_as(runtime, task, &message, "task-pilot");
}

fn comment_as(runtime: &OrbitRuntime, task: &str, message: &str, actor: &str) {
    task::update_task_as_human(
        runtime.run(),
        task,
        TaskUpdateParams {
            comment: Some(message.into()),
            ..Default::default()
        },
        actor.into(),
    )
    .unwrap();
}

fn runtime_at(global: &std::path::Path, workspace: &std::path::Path) -> OrbitRuntime {
    crate::scenarios::require_isolated_mutable_fixture("task_context_comment_budget::runtime_at");
    orbit_core::composition::from_roots(global, workspace).unwrap()
}

#[test]
fn human_comments_outrank_superseded_pilot_assessments_in_the_comment_budget() {
    if !crate::dispatch_admission::isolated(
        "task_context_comment_budget::human_comments_outrank_superseded_pilot_assessments_in_the_comment_budget",
    ) {
        return;
    }
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = runtime_at(&global, &workspace);
    let task = task::add_task(
        runtime.run(),
        TaskAddParams {
            title: "Budget fixture".into(),
            description: "A task re-piloted several times.".into(),
            acceptance_criteria: vec!["Human comments survive.".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;

    comment_as(
        &runtime,
        &task,
        "HUMAN-OLDEST: scope decision.",
        "human:operator",
    );
    pilot_comment(&runtime, &task, "first pass");
    comment_as(&runtime, &task, "ORCH: refinement.", "orchestrator");
    pilot_comment(&runtime, &task, "second pass");
    comment_as(&runtime, &task, "HUMAN-NEWEST: steering.", "human:operator");
    pilot_comment(&runtime, &task, "latest pass");

    let context = Dispatch::task_context_for_agent_input(
        &orbit_core::test_support::EngineHost::new(runtime.run()),
        "run",
        "step",
        &json!({ "task_id": task }),
    )
    .unwrap()
    .expect("a task context");
    let messages: Vec<&str> = context["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|comment| comment["message"].as_str().unwrap())
        .collect();

    assert_eq!(messages.len(), 4, "{messages:?}");
    assert!(messages[0].contains("HUMAN-OLDEST"), "{messages:?}");
    assert!(messages[1].contains("ORCH"), "{messages:?}");
    assert!(messages[2].contains("HUMAN-NEWEST"), "{messages:?}");
    assert!(
        messages[3].starts_with("selectors (high); crew fixture-crew")
            && messages[3].contains("latest pass")
            && !messages[3].contains("assessment"),
        "the latest pilot comment is its summary line: {:?}",
        messages[3]
    );
    assert_eq!(context["comments_omitted_count"], 2);
    assert_eq!(context["comments_truncated"], Value::Bool(true));
}

#[test]
fn pilot_summary_replacement_marks_comments_truncated_without_omitting_a_comment() {
    if !crate::dispatch_admission::isolated(
        "task_context_comment_budget::pilot_summary_replacement_marks_comments_truncated_without_omitting_a_comment",
    ) {
        return;
    }
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = runtime_at(&global, &workspace);
    let task = task::add_task(
        runtime.run(),
        TaskAddParams {
            title: "Oversized pilot comment budget fixture".into(),
            description: "A large pilot receipt follows a human comment.".into(),
            acceptance_criteria: vec!["The envelope marks the replacement.".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;

    comment_as(
        &runtime,
        &task,
        "HUMAN: keep this short comment.",
        "human:operator",
    );
    let assessment = json!({
        "disposition": "selectors",
        "confidence": "high",
        "recommended_crew": "fixture-crew",
        "recommended_complexity": "medium",
        "assessment_rationale": "large pilot receipt",
        "padding": "x".repeat(20 * 1024),
    });
    let oversized_pilot = format!(
        "operation_id={}\n{}",
        "b".repeat(64),
        json!({ "assessment": assessment })
    );
    comment_as(&runtime, &task, &oversized_pilot, "task-pilot");

    let context = Dispatch::task_context_for_agent_input(
        &orbit_core::test_support::EngineHost::new(runtime.run()),
        "run",
        "step",
        &json!({ "task_id": task }),
    )
    .unwrap()
    .expect("a task context");
    let messages: Vec<&str> = context["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|comment| comment["message"].as_str().unwrap())
        .collect();

    assert_eq!(
        messages.len(),
        2,
        "no comment should be omitted: {messages:?}"
    );
    assert!(messages[0].contains("HUMAN"), "{messages:?}");
    assert!(
        messages[1].starts_with("selectors (high); crew fixture-crew; complexity medium;"),
        "the pilot body is replaced by its summary: {:?}",
        messages[1]
    );
    assert_eq!(context["comments_truncated"], Value::Bool(true));
    assert!(
        context.get("comments_omitted_count").is_none(),
        "no comment was omitted: {context:?}"
    );
}

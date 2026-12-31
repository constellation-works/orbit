//! Approval cards describe the stopped publication without reading the forge.

use orbit_types::task::{DecisionAct, DecisionAnswer, DecisionBinding, DecisionGate, OrbitAct};

use super::*;

fn cards_read_the_recorded_repair_and_leave_landing_open_without_the_forge() {
    let f = held_completion_fixture();
    let owner = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let workspace_id = f.runtime.base().workspace_id().unwrap();
    let repair_options = [
        (None, "Repair"),
        (Some(workspace_id), "Repair in this workspace"),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (scope, label))| {
        let mut input = json!({
            "action": "resume_delivery",
            "id": f.task,
            "run_id": f.source.run_id,
            "diagnosis": "Rerun the check with the corrected fixture.",
        });
        if let Some(workspace) = scope {
            input["workspace"] = json!(workspace);
        }
        let mut option =
            DecisionAnswer::plain((index + 1).to_string(), label, "Repair the delivery.");
        option.acts.push(DecisionAct::Orbit(OrbitAct {
            digest: format!("sha256:v2:repair-preview-fixture-{index}"),
            tool: "orbit.task.recover".into(),
            input,
            reason: "The fixture did not produce check evidence.".into(),
            bindings: Vec::new(),
        }));
        option
    });
    let land = DecisionAct::Orbit(OrbitAct {
        digest: "sha256:v2:land-preview-fixture".into(),
        tool: "orbit.workflow".into(),
        input: json!({"action": "land", "task_id": f.task}),
        reason: "The fixture has a pull request.".into(),
        bindings: Vec::new(),
    });
    let mut land_option = DecisionAnswer::plain("3", "Land", "Land the task.");
    land_option.acts.push(land);
    let request = DecisionRequest::new(
        f.task.clone(),
        DecisionGate::ActRequest,
        repair_options.chain([land_option]).collect(),
        DecisionBinding::for_task(&owner, None),
        "agent_request".into(),
        Utc::now(),
    );
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![request.history_entry("codex")],
                ..Default::default()
            },
        )
        .unwrap();
    let calls = f._root.path().join("gh-calls");
    std::fs::write(&calls, "").unwrap();

    let shown = task::decision_request_shown(&f.runtime, &request.id, Some(&f.task)).unwrap();
    for (index, complete) in [true, false].into_iter().enumerate() {
        let act = &shown["answers"][index]["acts"][0];
        let repair = &act["card"];
        assert_eq!(repair["admission"]["allowed"], true, "{repair}");
        assert_eq!(repair["previewed"], true, "{repair}");
        assert_eq!(repair["complete"], complete, "{repair}");
        assert_eq!(repair["repair_pull_request"], 17, "{repair}");
        assert_eq!(act["summary"]["repair_instructions"], true, "{act}");
        assert_eq!(
            repair["preview"],
            format!(
                "If pull request #17 is still open, an agent repairs {}, pushes to it, and sends the \
                 task back to review.",
                f.task
            ),
            "{repair}"
        );
    }
    let land = &shown["answers"][2]["acts"][0]["card"];
    assert_eq!(land["admission"]["allowed"], true, "{land}");
    assert_eq!(land["previewed"], false, "{land}");
    assert_eq!(land["complete"], false, "{land}");
    assert_eq!(std::fs::read_to_string(calls).unwrap().lines().count(), 0);
}

crate::scenario_table!(
    approval_previews,
    cards_read_the_recorded_repair_and_leave_landing_open_without_the_forge,
);

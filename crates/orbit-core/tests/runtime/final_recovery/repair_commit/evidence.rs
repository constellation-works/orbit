//! Evidence fixtures exercise the public host handoff while task tools stay closed.

use orbit_core::app::task;
use orbit_engine::{HostEnvironment, Recovery};

use super::*;

pub(super) fn repair_evidence_output(fixture: &Fixture, step_id: &str) -> Value {
    let asset = load_activity_asset(
        &std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("assets/activities/final_recovery.yaml"),
        )
        .unwrap(),
    )
    .unwrap();
    let orbit_types::workflow::ActivityV2Spec::AgentLoop(spec) = asset.spec.spec else {
        unreachable!()
    };
    let policy = orbit_types::workflow::ActivityToolDenyPolicy {
        activity: "final_recovery".into(),
        disallow_list: spec.tool_disallow_list.unwrap(),
    };
    let other = task::add_task(
        fixture.runtime.run(),
        orbit_core::app::task::TaskAddParams {
            title: "Another task".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    for task in [&fixture.task_id, &other] {
        for tool in ["orbit.task.update", "orbit.task.artifact.put"] {
            let error = HostEnvironment::run_tool_with_context(
                &orbit_core::test_support::EngineHost::new(fixture.runtime.run()),
                tool,
                json!({"id": task, "model": "codex"}),
                ToolContext {
                    tool_deny_policy: Some(policy.clone()),
                    ..Default::default()
                },
            )
            .unwrap_err();
            assert!(error.to_string().contains("disallow"), "{tool}: {error}");
        }
    }
    let scratch = fixture.repo.join(".orbit/tmp");
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(scratch.join("repair.log"), "repair validation passed\n").unwrap();
    let evidence = json!({
        "execution_summary": "Outcome: success\nChanges: repaired candidate with evidence.",
        "task_artifacts": [{"path": "recovery/repair.log", "source_path": ".orbit/tmp/repair.log"}],
    });
    let run = fixture.input["job_run_id"].as_str().unwrap();
    let persist = |task: &str, value: &Value| {
        Recovery::persist_final_recovery_evidence(
            &orbit_core::test_support::EngineHost::new(fixture.runtime.run()),
            run,
            task,
            &fixture.repo,
            value,
        )
    };
    let error = persist(&other, &evidence).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("no undecided final recovery for this task"),
        "{error}"
    );
    assert!(
        task::get_task_artifacts(fixture.runtime.stored(), &other)
            .unwrap()
            .is_empty()
    );
    assert!(
        task::get_task(fixture.runtime.stored(), &other)
            .unwrap()
            .execution_summary
            .is_empty()
    );

    let original_summary = task::get_task(fixture.runtime.stored(), &fixture.task_id)
        .unwrap()
        .execution_summary;
    let mut invalid = evidence.clone();
    invalid["task_id"] = json!(other);
    assert!(
        persist(&fixture.task_id, &invalid).is_err(),
        "no caller-selected target"
    );
    for bad in [
        json!({"path": "review-report.json", "source_path": ".orbit/tmp/repair.log"}),
        json!({"path": "recovery/outside.log", "source_path": "candidate.txt"}),
        json!({"path": "recovery/absent.log", "source_path": ".orbit/tmp/absent.log"}),
        evidence["task_artifacts"][0].clone(),
    ] {
        let mut invalid = evidence.clone();
        invalid["task_artifacts"].as_array_mut().unwrap().push(bad);
        assert!(
            persist(&fixture.task_id, &invalid).is_err(),
            "the entire batch must be valid"
        );
        assert!(
            task::get_task_artifact(
                fixture.runtime.stored(),
                &fixture.task_id,
                "recovery/repair.log"
            )
            .unwrap()
            .is_none(),
            "an invalid later entry cannot partially attach the earlier one"
        );
        assert_eq!(
            task::get_task(fixture.runtime.stored(), &fixture.task_id)
                .unwrap()
                .execution_summary,
            original_summary
        );
    }
    json!({"decision": "resume", "fault": "implementer", "fault_evidence": "run fixture: the candidate failed its check", "step_id": step_id,
        "rationale": "repaired and verified candidate", "repair_evidence": evidence})
}

/// The same resume without its fault attribution. The engine must escalate it
/// before the evidence reaches the host, so the task keeps its prior summary
/// and artifacts.
pub(super) fn unattributed_repair_output(fixture: &Fixture) -> Value {
    let mut output = repair_evidence_output(fixture, "review_gate_settle");
    let object = output.as_object_mut().unwrap();
    object.remove("fault");
    object.remove("fault_evidence");
    output
}

/// A valid resume whose evidence batch ends with an artifact the host refuses
/// after the engine has admitted the resume and its repair commit.
pub(super) fn refused_artifact_output(fixture: &Fixture) -> Value {
    let mut output = repair_evidence_output(fixture, "review_gate_settle");
    output["repair_evidence"]["task_artifacts"]
        .as_array_mut()
        .unwrap()
        .push(json!({"path": "recovery/absent.log", "source_path": ".orbit/tmp/absent.log"}));
    output
}

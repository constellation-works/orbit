//! Pilot-warning triage through `orbit.task.block_triage`: `propose` — the
//! default whenever the operator resolves the hold by choosing — opens a
//! decision card on the held proposed task, `report` opens a single "Done"
//! card for an action outside Orbit, and a human's answer approves the task
//! into backlog and closes the request in one operation.

use orbit_core::app::task;
use orbit_types::task::{DecisionGate, DecisionRequestState, TaskStatus};
use serde_json::{Value, json};

use super::escalation_triage_crews::held_pilot_warning;
use super::recovery_fixture::{Fixture, fixture};

fn triage(fx: &Fixture, input: Value) -> Result<Value, String> {
    let mut input = input;
    input["model"] = json!("claude");
    input["workspace"] = json!(fx.repo.to_string_lossy());
    orbit_core::adapter::tool_execution::run_tool(&fx.runtime, "orbit.task.block_triage", input)
        .map_err(|error| error.to_string())
}

#[test]
fn a_proposal_opens_a_decision_card_and_a_human_answer_approves_the_task() {
    if !super::dispatch_admission::isolated(
        "pilot_warning_cards::a_proposal_opens_a_decision_card_and_a_human_answer_approves_the_task",
    ) {
        return;
    }
    let fx = fixture();
    let task = held_pilot_warning(&fx, None);
    // An approval option is refused for a task the backlog would not admit, so
    // the held task carries the footprint admission needs.
    fx.update(json!({"id": task, "context_files": ["crates/orbit-web/assets/dashboard"], "allow_missing_context": true}));
    triage(
        &fx,
        json!({
            "action": "propose",
            "id": task,
            "summary": "The task reaches an unnamed surface, so the pilot will not promote it.",
            "options": [
                {
                    "summary": "Name the surface and approve",
                    "consequence": "The criteria name the surface and the task moves to backlog.",
                    "rewrite": {"acceptance_criteria": ["Triaged.", "Only the dashboard assets change."]},
                    "action": {"kind": "requeue"}
                },
                {
                    "summary": "Archive the task",
                    "consequence": "The task is dropped.",
                    "action": {"kind": "archive"}
                }
            ],
            "recommended": 1,
        }),
    )
    .unwrap();
    assert_eq!(fx.status(&task), "proposed", "proposing changes no status");
    let request = task::list_decision_requests(&fx.runtime, None, Some(&task), false)
        .unwrap()
        .pop()
        .expect("the proposal opened a decision request");
    assert_eq!(request.gate, DecisionGate::ProposedApproval);
    assert!(
        request
            .summary
            .as_deref()
            .unwrap()
            .contains("unnamed surface"),
        "{request:?}"
    );
    assert_eq!(request.recommended.as_deref(), Some("1"));
    assert_eq!(request.answers.len(), 2);

    task::answer_decision_request_as_human(
        &fx.human(),
        &request.id,
        "1",
        Some("Dashboard only.".to_string()),
        "human:operator".to_string(),
        Some("cli".to_string()),
    )
    .unwrap();
    let after = task::get_task(fx.runtime.stored(), &task).unwrap();
    assert_eq!(
        after.status,
        TaskStatus::Backlog,
        "approval moves it to backlog"
    );
    assert_eq!(
        after.acceptance_criteria,
        ["Triaged.", "Only the dashboard assets change."]
    );
    let comments = task::get_task_comments(fx.runtime.stored(), &task).unwrap();
    assert!(
        comments.iter().any(
            |comment| comment.message.contains("Name the surface and approve")
                && comment.message.contains("Dashboard only.")
        ),
        "the answer comment names the option and the note"
    );
    assert_eq!(
        task::get_decision_request(&fx.runtime, &request.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Answered
    );
}

#[test]
fn a_report_opens_one_done_card_with_the_exact_human_action() {
    if !super::dispatch_admission::isolated(
        "pilot_warning_cards::a_report_opens_one_done_card_with_the_exact_human_action",
    ) {
        return;
    }
    let fx = fixture();
    let task = held_pilot_warning(&fx, None);
    triage(
        &fx,
        json!({
            "action": "report",
            "id": task,
            "summary": "The task needs a repository secret that only an owner can add.",
            "reason": "Add the DEPLOY_TOKEN secret in the repository settings.",
        }),
    )
    .unwrap();
    let request = task::list_decision_requests(&fx.runtime, None, Some(&task), false)
        .unwrap()
        .pop()
        .expect("the report opened a decision request");
    assert_eq!(request.answers.len(), 1, "one Done option: {request:?}");
    assert!(
        request
            .human_action
            .as_deref()
            .unwrap()
            .contains("DEPLOY_TOKEN"),
        "{request:?}"
    );
    assert_eq!(fx.status(&task), "proposed");
}

#[test]
fn the_retired_block_subject_is_refused_by_the_triage_tool() {
    if !super::dispatch_admission::isolated(
        "pilot_warning_cards::the_retired_block_subject_is_refused_by_the_triage_tool",
    ) {
        return;
    }
    let fx = fixture();
    let task = fx.task(&[]);
    fx.escalate(&task);
    let error = triage(&fx, json!({"action": "candidates", "subject": "block"})).unwrap_err();
    assert!(
        error.contains("retired") && error.contains("final recovery"),
        "{error}"
    );
}

fn footprint_receipt(fx: &Fixture, id: &str, key: &str, text: &str, mixed: bool) {
    let mut audit = json!({
        "assessment": {"utility_warnings": [
            {"text": text, "hold": "footprint_unresolved", "holds_promotion": true}
        ]},
        "pilot_feasibility_rules":orbit_core::test_support::pilot_feasibility_rules_digest()
    });
    if mixed {
        audit["assessment"]["surface_warnings"] =
            json!([{"text":"Independent surface","holds_promotion":true}]);
    }
    orbit_core::adapter::tool_execution::run_tool(
        &orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap(),
            orbit_core::runtime::context::ActorIdentity::human("task-pilot"),
        ),
        "orbit.task.update",
        json!({
            "id": id,
            "comment": format!("operation_id={}\n{audit}", key.repeat(64)),
            "workspace": fx.repo.to_string_lossy()
        }),
    )
    .unwrap();
}

fn propose_footprint(fx: &Fixture, id: &str) -> Result<Value, String> {
    triage(
        fx,
        json!({
            "action":"propose","id":id,"summary":"The prerequisite is unavailable.",
            "options":[
                {
                    "summary": "Approve despite the missing prerequisite",
                    "consequence": "Wait for the dependency in backlog.",
                    "action": {"kind":"requeue"}
                },
                {"summary":"Archive","consequence":"Drop the task.","action":{"kind":"archive"}}
            ],"recommended":1
        }),
    )
}

#[test]
fn human_accepts_only_the_reviewed_footprint_once() {
    if !super::dispatch_admission::isolated(
        "pilot_warning_cards::human_accepts_only_the_reviewed_footprint_once",
    ) {
        return;
    }
    let fx = fixture();
    let dependency = held_pilot_warning(&fx, None);
    for replace in [false, true] {
        let id = held_pilot_warning(&fx, None);
        fx.update(json!({
            "id": id, "dependencies": [dependency], "tags": ["no-drain"],
            "context_files": ["crates/orbit-web/assets/dashboard"],
            "allow_missing_context": true
        }));
        footprint_receipt(&fx, &id, "c", "Prerequisite unavailable", true);
        assert!(
            propose_footprint(&fx, &id)
                .unwrap_err()
                .contains("one matching unresolved footprint")
        );
        footprint_receipt(&fx, &id, "d", "Prerequisite unavailable", false);
        propose_footprint(&fx, &id).unwrap();
        let request = task::list_decision_requests(&fx.runtime, None, Some(&id), false)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(
            request.recommended.as_deref(),
            Some("1"),
            "pilot-warning approval whose binding resolves the hold must read back as recommended: {request:?}"
        );
        let shown = task::decision_request_shown(&fx.runtime, &request.id, Some(&id)).unwrap();
        assert_eq!(
            shown["recommended"], "1",
            "shown pilot-warning card must keep recommended option 1: {shown}"
        );
        assert!(
            request
                .answer("1")
                .unwrap()
                .consequence
                .contains("accepts this unresolved footprint")
        );
        let answer = |actor: &str| {
            task::answer_decision_request_as_human(
                &fx.human(),
                &request.id,
                "1",
                None,
                actor.into(),
                Some("cli".into()),
            )
        };
        let history = || task::get_task_history(fx.runtime.stored(), &id).unwrap();
        let before = history();
        assert!(answer("task-pilot").is_err());
        assert_eq!(history(), before);
        if replace {
            footprint_receipt(&fx, &id, "e", "Replacement finding", false);
            let replaced_request =
                task::list_decision_requests(&fx.runtime, None, Some(&id), false)
                    .unwrap()
                    .pop()
                    .unwrap();
            assert_eq!(
                replaced_request.recommended, None,
                "once the reviewed assessment changes, recommended must be cleared: {replaced_request:?}"
            );
            let before = history();
            assert!(answer("human:operator").is_err());
            assert_eq!(history(), before);
            assert_eq!(fx.status(&id), "proposed");
            continue;
        }
        // Fail the bundle publication before rename. No receipt or comment
        // may survive on its own, and the same answer must remain available.
        use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
        let registry =
            TaskRegistryStore::open(&task_registry_path(&fx.runtime.base().global_root())).unwrap();
        let bundle = registry
            .canonical_task_bundle_path(&fx.runtime.base().workspace_id().unwrap(), &id)
            .unwrap();
        let comments = || task::get_task_comments(fx.runtime.stored(), &id).unwrap();
        let original = comments();
        orbit_common::fs::io::fail_next_staged_commit(
            bundle.join(orbit_types::task::TASK_ENVELOPE_FILE_NAME),
            false,
        );
        let err = answer("human:operator").unwrap_err();
        assert!(
            err.to_string()
                .contains("injected staged publication failure"),
            "{err}"
        );
        assert_eq!(history(), before);
        assert_eq!(comments(), original);
        assert_eq!(fx.status(&id), "proposed");
        assert_eq!(
            answer("human:operator").unwrap().state,
            DecisionRequestState::Answered
        );
        let after = task::get_task(fx.runtime.stored(), &id).unwrap();
        assert_eq!(after.status, TaskStatus::Backlog);
        assert!(after.tags.iter().any(|tag| tag == "no-drain"));
        assert_eq!(after.dependencies()[0].as_str(), dependency);
        let committed = history();
        for event in [
            "proposal_approved",
            "decision_answered",
            orbit_types::task::PILOT_ADMISSION_DECIDED_EVENT,
        ] {
            assert_eq!(
                committed
                    .iter()
                    .filter(|entry| entry.event == event)
                    .count(),
                1
            );
        }
        let receipt = committed
            .iter()
            .find(|entry| entry.event == orbit_types::task::PILOT_ADMISSION_DECIDED_EVENT)
            .unwrap();
        assert_eq!(receipt.by, "human:operator");
        assert!(receipt.note.as_deref().unwrap().contains(&request.id));
        assert!(
            matches!(&receipt.decision, Some(orbit_types::task::TaskDecision::PilotAdmission {
                operation_id,
                verdict: orbit_types::task::PilotAdmissionVerdict::ApproveAnyway,
                ..
            }) if *operation_id == "d".repeat(64))
        );
        assert!(answer("human:operator").is_err());
        assert_eq!(history(), committed);
    }
}

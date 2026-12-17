//! A claimed leaf's handoff may owe a criterion the owner's pilot typed
//! post-deploy: the owner accepts it, lands it, and leaves the task in review
//! with the owed criterion listed. A handoff owing a criterion the pilot did
//! not type is refused at acceptance.

use orbit_core::app::task;
use orbit_engine::{Dispatch, ReviewGate};
use orbit_types::task::TaskDecision;
use orbit_types::workflow::{
    OwedCriterion, POST_DEPLOY_OWED_EVENT, POST_DEPLOY_RECORDED_EVENT, PostDeployOutcome,
    PostDeployOwed, PostDeployResult,
};

use super::*;

pub(super) const HOST: &str = "hm_owner";

pub(super) const COMMAND: &str = "orbit-latency --samples 20 /api/workflows/auto/readiness";

pub(super) fn owed() -> OwedCriterion {
    OwedCriterion {
        criterion: 1,
        host: HOST.into(),
        command: COMMAND.into(),
        target: "p95 <= 150 ms".into(),
        candidate_evidence: String::new(),
    }
}

/// Apply the owner pilot's assessment of the pair's task, typing criterion 1
/// post-deploy when `typed`.
pub(super) fn assess(pair: &Pair, typed: bool) {
    let owner = &pair.wire.owner;
    let task = &pair.tasks[0];
    let action = |name: &str, input: Value| {
        orbit_core::test_support::EngineHost::new(owner)
            .run_deterministic(name, &json!({}), &input, ToolContext::default())
            .unwrap()
    };
    let prepared = action(
        "prepare_task_pilot",
        json!({"workspace_path": pair.owner_repo, "task_ids": [task], "base_branch": "main"}),
    );
    let post_deploy = if typed {
        json!([{
            "criterion": 1, "host": HOST, "command": COMMAND,
            "evidence": "Only the deployed dashboard on the owner serves live readiness.",
        }])
    } else {
        json!([])
    };
    // A checkout under version control must prove what the pilot inspected.
    let has_commit = crate::git_test_support::command()
        .arg("-C")
        .arg(&pair.owner_repo)
        .args(["rev-parse", "--verify", "-q", "HEAD"])
        .output()
        .unwrap()
        .status
        .success();
    let inspected = if has_commit {
        json!({
            "observed_revision": git(&pair.owner_repo, &["rev-parse", "HEAD"]).trim(),
            "observed_tree": git(&pair.owner_repo, &["rev-parse", "HEAD^{tree}"]).trim(),
        })
    } else {
        json!({})
    };
    let mut result = json!({"partition_index": 0, "task_ids": [task], "tasks": [{
        "task_id": task, "context_files_after": ["file:src/f0.rs"],
        "disposition": "selectors", "recommended_crew": "fixture",
        "recommended_complexity": "low", "confidence": "high",
        "assessment_rationale": "The file contains the repair.",
        "validation_approach": "Land the handoff.",
        "evidence_gaps": [], "reassessment_triggers": [], "blocked_by": [],
        "adr_conflicts": [], "utility_warnings": [], "surface_warnings": [],
        "duplicate_of": null, "already_landed": null,
        "post_deploy": post_deploy,
    }]});
    result
        .as_object_mut()
        .unwrap()
        .extend(inspected.as_object().unwrap().clone());
    let applied = action(
        "apply_task_pilot_results",
        json!({
            "workspace_path": pair.owner_repo, "prepared": prepared,
            "results": [result],
        }),
    );
    assert_eq!(applied["applied_count"], 1, "{applied}");
}

/// Hand off the pair's claimed leaf owing criterion 1, and return the
/// owner's settlement pass with the handoff and the drain.
fn hand_off_owing(pair: &Pair) -> (Value, TaskHandoff, String) {
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let record = pair.admission(&leaf);
    let mut delivered = handoff(&record);
    delivered.owed_criteria = vec![owed()];
    pair.advance(
        &leaf,
        LocalPullMutation::Settle(Box::new(ClaimMutation::AcceptHandoff(delivered.clone()))),
    );
    pair.follower_jobs
        .finalize_job_run(&leaf, JobRunState::Success, Utc::now(), None)
        .unwrap();
    (pair.pass(&drain), delivered, drain)
}

fn authorize_landing(pair: &Pair, delivered: &TaskHandoff) -> (String, ClaimInvocation) {
    let owner = &pair.wire.owner;
    let handoff_id =
        orbit_core::app::review::accepted_task_handoff(owner.stored(), &delivered.claim_id)
            .unwrap()
            .handoff_id;
    let context = ClaimInvocation::trusted_operator(
        delivered.task_id.clone(),
        delivered.claim_id.clone(),
        "owner-landing".into(),
    )
    .with_handoff_observation(HandoffObservation {
        candidate: delivered.candidate.clone(),
        footprint_widening: vec![],
        required_commands: vec![],
        owner_completion_authority: None,
        review: None,
        known_red: vec![],
        light_delivery: Vec::new(),
    });
    for (id, mutation) in [
        (
            "approve-landing",
            ClaimMutation::ApproveHandoff {
                handoff_id: handoff_id.clone(),
                candidate: delivered.candidate.clone(),
            },
        ),
        (
            "dispatch-landing",
            ClaimMutation::DispatchLanding {
                handoff_id: handoff_id.clone(),
                job_run_id: None,
            },
        ),
    ] {
        task::mutate_execution_claim(owner.host(), Some(&context), id, &mutation).unwrap();
    }
    (handoff_id, context)
}

fn a_claimed_handoff_owing_a_typed_criterion_lands_in_review() {
    let pair = Pair::new(1);
    assess(&pair, true);
    let (settled, delivered, _) = hand_off_owing(&pair);
    assert!(settled["error"].is_null(), "{settled}");
    let owner = &pair.wire.owner;
    let (handoff_id, _) = authorize_landing(&pair, &delivered);
    ReviewGate::record_handoff_landing(
        &orbit_core::test_support::EngineHost::new(owner),
        &orbit_engine::HandoffLandingUpdate {
        handoff_id,
        step: orbit_engine::HandoffLandingStep::Complete,
        observed: Some(delivered.candidate.clone()),
        evidence: json!({"delivery": {"merge_commit": "e".repeat(40), "pr_number": "42"}, "pull_request": 42}).to_string(),
    })
    .unwrap();

    let task = pair.owner_task(&delivered.task_id);
    assert_eq!(task["status"], "review", "the landed task owes criterion 1");
    assert_eq!(task["owed_criteria"][0]["state"], "owed", "{task}");
    assert_eq!(task["owed_criteria"][0]["host"], HOST, "{task}");
    assert_eq!(task["owed_criteria"][0]["command"], COMMAND, "{task}");
    assert_eq!(
        task["owed_criteria"][0]["run_id"],
        delivered.run_id.as_str(),
        "{task}"
    );
    let expected_owed = PostDeployOwed {
        run_id: delivered.run_id.clone(),
        criteria: vec![owed()],
    };
    let owed_entry = task::get_task_history(owner.stored(), &delivered.task_id)
        .unwrap()
        .into_iter()
        .rev()
        .find(|entry| entry.event == POST_DEPLOY_OWED_EVENT)
        .expect("claimed handoff post_deploy_owed history entry");
    assert_eq!(
        owed_entry.decision,
        Some(TaskDecision::PostDeployOwed(expected_owed.clone()))
    );
    assert_eq!(
        owed_entry.note,
        Some(serde_json::to_string(&expected_owed).unwrap())
    );
    assert!(
        task["history"]
            .as_array()
            .expect("raw history")
            .iter()
            .any(|entry| {
                entry["event"] == POST_DEPLOY_OWED_EVENT
                    && entry["decision"]["kind"] == "post_deploy_owed"
            }),
        "raw history must expose typed post_deploy_owed decision: {task}"
    );
}

fn a_claimed_handoff_owing_an_untyped_criterion_is_refused() {
    let pair = Pair::new(1);
    assess(&pair, false);
    let (settled, delivered, drain) = hand_off_owing(&pair);
    assert_eq!(settled["settlement_refused"], 1, "{settled}");
    let refused = orbit_core::unit::distributed::pull_drain_refused_settlements(
        pair.follower.stored(),
        &drain,
    )
    .unwrap();
    assert!(
        refused[0]
            .reason
            .contains("not one its task-pilot assessment typed post-deploy"),
        "{refused:?}"
    );
    let task = pair.owner_task(&delivered.task_id);
    assert_ne!(task["status"], "review", "{task}");
    assert!(task.get("owed_criteria").is_none(), "{task}");
}

/// [ORB-23540] Recovering a handed-off claim to `done` keeps the ordinary
/// completion gate: while the handoff owes a post-deploy criterion, the picker
/// does not offer `done`, the recovery is refused naming the rule, and the
/// claim and its task are left as they were.
fn a_done_recovery_is_refused_while_a_post_deploy_criterion_is_owed() {
    let pair = Pair::new(1);
    assess(&pair, true);
    let (settled, delivered, _) = hand_off_owing(&pair);
    assert!(settled["error"].is_null(), "{settled}");
    let owner = &pair.wire.owner;
    assert_eq!(pair.owner_status(&delivered.task_id), "review");
    let console = orbit_core::app::review::distributed_claim_console(owner).unwrap();
    let targets = &console["claims"][0]["recover_targets"];
    assert_eq!(
        targets,
        &json!(["blocked", "backlog", "review", "archived", "rejected"]),
        "{console:#}"
    );

    let refused = orbit_core::app::review::recover_claim_as_operator(
        owner,
        &delivered.claim_id,
        "handed_off",
        orbit_types::task::TaskStatus::Done,
        "operator",
        "merged by hand",
        ("operator-recover", "recover-done"),
    )
    .expect_err("done while a post-deploy criterion is owed")
    .to_string();

    assert!(
        refused.contains("completion requires an operator's post-deploy met record"),
        "{refused}"
    );
    assert_eq!(pair.owner_status(&delivered.task_id), "review");
    assert_eq!(
        pair.owner_claim(&delivered.claim_id)["claim"]["phase"],
        "handed_off"
    );
}

/// A repair or replacement must honor the accepted history. Operator results
/// are recorded after the original landing releases its claim; the automatic
/// repair case keeps the original, still-unmeasured obligation.
fn a_repair_omitting_criteria_preserves_the_prior_operator_obligation() {
    for outcome in ["owed", "failed", "met"] {
        let pair = Pair::new(1);
        assess(&pair, true);
        let (settled, first, drain) = hand_off_owing(&pair);
        assert!(settled["error"].is_null(), "{settled}");
        let owner = &pair.wire.owner;
        let (first_id, _) = authorize_landing(&pair, &first);
        if outcome == "owed" {
            ReviewGate::record_handoff_landing(
                &orbit_core::test_support::EngineHost::new(owner),
                &orbit_engine::HandoffLandingUpdate {
                    handoff_id: first_id,
                    step: orbit_engine::HandoffLandingStep::Stop { repairable: true },
                    observed: None,
                    evidence: "candidate conflicts with its moved base".into(),
                },
            )
            .unwrap();
            assert_eq!(pair.owner_status(&first.task_id), "in-progress");
        } else {
            ReviewGate::record_handoff_landing(
                &orbit_core::test_support::EngineHost::new(owner),
                &orbit_engine::HandoffLandingUpdate {
                handoff_id: first_id,
                step: orbit_engine::HandoffLandingStep::Complete,
                observed: Some(first.candidate.clone()),
                evidence: json!({"delivery": {"merge_commit": "e".repeat(40), "pr_number": "42"}, "pull_request": 42}).to_string(),
            }).unwrap();
            assert_eq!(pair.owner_status(&first.task_id), "review");
            record_measurement(&pair, &first.task_id, outcome);
            task::update_task_as_human(
                owner,
                &first.task_id,
                orbit_core::app::task::TaskUpdateParams {
                    status: Some(orbit_types::task::TaskStatus::Backlog),
                    ..Default::default()
                },
                "human:fixture".into(),
            )
            .unwrap();
        }

        let leaf = pair.running_leaf(&drain, 1);
        let record = pair.admission(&leaf);
        assert_eq!(
            record
                .receipt
                .as_ref()
                .unwrap()
                .claim
                .as_ref()
                .unwrap()
                .repair
                .is_some(),
            outcome == "owed",
        );
        let replacement = handoff(&record);
        // Exercise the persisted handoff wire contract's omitted-field default.
        let mut wire = serde_json::to_value(&replacement).unwrap();
        wire.as_object_mut().unwrap().remove("owed_criteria");
        let replacement: TaskHandoff = serde_json::from_value(wire).unwrap();
        assert!(replacement.owed_criteria.is_empty());
        pair.advance(
            &leaf,
            LocalPullMutation::Settle(Box::new(ClaimMutation::AcceptHandoff(replacement.clone()))),
        );
        pair.follower_jobs
            .finalize_job_run(&leaf, JobRunState::Success, Utc::now(), None)
            .unwrap();
        let settled = pair.pass(&drain);
        assert!(settled["error"].is_null(), "{settled}");
        let (handoff_id, _) = authorize_landing(&pair, &replacement);
        ReviewGate::record_handoff_landing(
            &orbit_core::test_support::EngineHost::new(owner),
            &orbit_engine::HandoffLandingUpdate {
            handoff_id,
            step: orbit_engine::HandoffLandingStep::Complete,
            observed: Some(replacement.candidate.clone()),
            evidence: json!({"delivery": {"merge_commit": "e".repeat(40), "pr_number": "42"}, "pull_request": 42}).to_string(),
        }).unwrap();
        let shown = pair.owner_task(&first.task_id);
        assert_eq!(
            shown["status"],
            if outcome == "met" { "done" } else { "review" },
            "a replacement must honor the persisted {outcome} obligation: {shown}"
        );
        assert_eq!(shown["owed_criteria"][0]["state"], outcome, "{shown}");
        assert_eq!(shown["owed_criteria"][0]["run_id"], first.run_id, "{shown}");
        assert_eq!(shown["owed_criteria"][0]["criterion"], 1, "{shown}");
        assert_eq!(shown["owed_criteria"][0]["host"], HOST, "{shown}");
        assert_eq!(shown["owed_criteria"][0]["command"], COMMAND, "{shown}");
        if outcome != "met" {
            record_measurement(&pair, &first.task_id, "met");
            let completed = orbit_engine::execute_deterministic_action(
                &orbit_core::test_support::EngineHost::new(owner),
                "task_complete",
                &json!({}),
                &json!({"run_id": replacement.run_id, "task_id": first.task_id}),
                false,
                &Default::default(),
                None,
            )
            .unwrap();
            assert_eq!(
                completed["completed_task_ids"],
                json!([first.task_id]),
                "{completed}"
            );
            let shown = pair.owner_task(&first.task_id);
            assert_eq!(shown["status"], "done", "{shown}");
            assert_eq!(shown["owed_criteria"][0]["state"], "met", "{shown}");
            let expected_result = PostDeployResult {
                criterion: 1,
                outcome: PostDeployOutcome::Met,
                evidence: "Measured on the deployed owner host.".into(),
            };
            let recorded_entry = task::get_task_history(owner.stored(), &first.task_id)
                .unwrap()
                .into_iter()
                .rev()
                .find(|entry| entry.event == POST_DEPLOY_RECORDED_EVENT)
                .expect("post_deploy_recorded history entry");
            assert_eq!(
                recorded_entry.decision,
                Some(TaskDecision::PostDeployResult(expected_result.clone()))
            );
            assert_eq!(
                recorded_entry.note,
                Some(serde_json::to_string(&expected_result).unwrap())
            );
        }
    }
}

fn record_measurement(pair: &Pair, task: &str, outcome: &str) {
    task::update_task_as_human(
        &pair.wire.owner,
        task,
        orbit_core::app::task::TaskUpdateParams {
            comment: Some(format!(
                "post-deploy: {outcome} 1\nMeasured on the deployed owner host."
            )),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_claimed_handoff_owing_a_typed_criterion_lands_in_review_scenarios,
    a_claimed_handoff_owing_a_typed_criterion_lands_in_review,
    a_claimed_handoff_owing_an_untyped_criterion_is_refused,
    a_done_recovery_is_refused_while_a_post_deploy_criterion_is_owed,
    a_repair_omitting_criteria_preserves_the_prior_operator_obligation
);

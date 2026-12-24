//! A claimed leaf cannot write its owner's task history, so its handoff
//! carries the implementer's `unmet_criteria`. The owner records them as the
//! task's current report when it accepts the handoff, and its landing under
//! `workflow.distributed_completion = "done"` keeps a task whose report names
//! a criterion in `review`, as `task_complete` does. An all-met handoff
//! clears an earlier report and lands to `done`.
//!
//! The owner drains its own backlog in local ship mode (see `landing_repair`):
//! the shipped claimed-local pipeline builds and hands off the candidate, and
//! the owner's `handoff_land` fast-forwards `main`.

use chrono::Utc;
use orbit_engine::{
    HandoffLandingStep, HandoffLandingUpdate, ReviewGate, RunLifecycle, TaskAutomationUpdate,
};
use orbit_types::workflow::{
    UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, UNMET_CRITERIA_REPORTED_EVENT,
    UnmetCriteriaReport, UnmetCriterion,
};

use super::*;

/// The notes of `task`'s history entries of `event`, oldest first.
fn notes(task: &Value, event: &str) -> Vec<String> {
    task["history"]
        .as_array()
        .expect("task history")
        .iter()
        .filter(|entry| entry["event"] == event)
        .map(|entry| entry["note"].as_str().unwrap_or("").to_string())
        .collect()
}

fn report(note: &str) -> UnmetCriteriaReport {
    serde_json::from_str(note).unwrap_or_else(|error| panic!("{note}: {error}"))
}

fn implement_first(checkout: &Path, _: &Value) -> &'static str {
    std::fs::write(checkout.join(FILE), FIRST).unwrap();
    "Outcome: success\nImplemented the first change; its docs are still missing."
}

fn a_claimed_handoff_reporting_an_unmet_criterion_lands_held_in_review() {
    let owner = OwnerLocal::new();
    let leaf = owner.handed_off_leaf_with(
        json!({"unmet_criteria": [
            {"criterion": 2, "status": "partial", "reason": "docs missing"}
        ]}),
        implement_first,
    );
    let task = owner.pair.claimed_task(&leaf);
    let claim = owner.claim_of(&leaf);

    let accepted = owner.accepted(&claim);
    assert_eq!(
        accepted.handoff.unmet_criteria,
        Some(
            UnmetCriterion::from_output(&json!({"unmet_criteria": [
                {"criterion": 2, "status": "partial", "reason": "docs missing"}
            ]}))
            .unwrap()
        ),
        "the typed handoff carries the implementer's list"
    );
    assert!(
        accepted
            .handoff
            .execution_summary
            .contains("Handed off unmet: criterion 2 partial."),
        "{}",
        accepted.handoff.execution_summary
    );
    let shown = owner.pair.owner_task(&task);
    let reports = notes(&shown, UNMET_CRITERIA_REPORTED_EVENT);
    assert_eq!(reports.len(), 1, "{shown}");
    let recorded = report(&reports[0]);
    assert_eq!(recorded.run_id, accepted.handoff.run_id);
    assert_eq!(
        recorded.criteria,
        accepted.handoff.unmet_criteria.as_deref().unwrap_or(&[])
    );
    assert_eq!(owner.pair.owner_status(&task), "review");

    let landed = owner
        .land(&task)
        .expect("the owner policy lands the candidate");
    assert_eq!(landed["phase"], "landed", "{landed}");
    assert_eq!(owner.claim_phase(&claim), "landed");
    assert_eq!(
        git(&owner.pair.owner_repo, &["rev-parse", "main"]).trim(),
        accepted.handoff.candidate.candidate.commit,
        "the candidate merged"
    );
    let shown = owner.pair.owner_task(&task);
    assert_eq!(
        shown["status"], "review",
        "the report keeps the landed task from done: {shown}"
    );
    let held = notes(&shown, UNMET_CRITERIA_HELD_EVENT);
    assert_eq!(held.len(), 1, "{shown}");
    let reason = format!(
        "held for review: the implementer of run {} handed off criterion 2 partial",
        accepted.handoff.run_id
    );
    assert!(held[0].starts_with(&reason), "{held:?}");
    let comments = comments_of(&shown);
    assert!(
        comments.contains(&reason) && comments.contains("stays in review for a person"),
        "the hold is explained on the task: {comments}"
    );
}

fn an_all_met_claimed_handoff_clears_an_earlier_report_and_lands_done() {
    let owner = OwnerLocal::new();
    let task = owner.pair.tasks[0].clone();
    // An earlier delivery's report, written before this claim binds: a bound
    // claim refuses the owner's own history writes.
    orbit_core::test_support::EngineHost::new(&owner.pair.wire.owner)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                append_history: vec![
                    orbit_types::task::TaskHistoryEntry::new(
                        Utc::now(),
                        "system",
                        UNMET_CRITERIA_REPORTED_EVENT,
                    )
                    .with_note(Some(
                        json!({"run_id": "jrun-earlier", "criteria": [
                            {"criterion": 1, "status": "unmet", "reason": "not started"}
                        ]})
                        .to_string(),
                    )),
                ],
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("earlier report");

    let leaf = owner.handed_off_leaf(implement_first);
    assert_eq!(owner.pair.claimed_task(&leaf), task);
    let claim = owner.claim_of(&leaf);
    let accepted = owner.accepted(&claim);
    assert_eq!(accepted.handoff.unmet_criteria, Some(Vec::new()));
    let wire_json = serde_json::to_value(&accepted.handoff).unwrap();
    assert_eq!(
        wire_json.get("unmet_criteria"),
        Some(&json!([])),
        "an explicit all-met handoff serializes unmet_criteria as [] rather than omitting it: {wire_json}"
    );
    let reports = notes(&owner.pair.owner_task(&task), UNMET_CRITERIA_REPORTED_EVENT);
    assert_eq!(reports.len(), 2, "{reports:?}");
    let cleared = report(&reports[1]);
    assert_eq!(cleared.run_id, accepted.handoff.run_id);
    assert!(cleared.criteria.is_empty(), "the all-met handoff clears it");

    let landed = owner.land(&task).expect("the candidate lands");
    assert_eq!(landed["phase"], "landed", "{landed}");
    let shown = owner.pair.owner_task(&task);
    assert_eq!(shown["status"], "done", "{shown}");
    assert!(
        notes(&shown, UNMET_CRITERIA_HELD_EVENT).is_empty(),
        "{shown}"
    );
}

/// An accepted legacy handoff that omits `unmet_criteria` preserves an active
/// or unreadable prior report and keeps the landed task held in `review` under
/// owner policy, rather than appending a clearing report.
fn a_legacy_handoff_omitting_unmet_criteria_preserves_active_and_unreadable_reports() {
    for (case, prior_note) in [
        (
            "active",
            json!({"run_id": "jrun-earlier", "criteria": [
                {"criterion": 1, "status": "unmet", "reason": "not started"}
            ]})
            .to_string(),
        ),
        ("unreadable", "not json".to_string()),
    ] {
        let owner = OwnerLocal::new();
        let task = owner.pair.tasks[0].clone();
        orbit_core::test_support::EngineHost::new(&owner.pair.wire.owner)
            .apply_task_automation_update(
                &task,
                TaskAutomationUpdate {
                    append_history: vec![
                        orbit_types::task::TaskHistoryEntry::new(
                            Utc::now(),
                            "system",
                            UNMET_CRITERIA_REPORTED_EVENT,
                        )
                        .with_note(Some(prior_note.clone())),
                    ],
                    ..TaskAutomationUpdate::default()
                },
            )
            .expect("earlier report");

        let leaf = owner.pair.running_leaf(&owner.drain, 1);
        let bound = owner.bound(&leaf);
        let record = owner.pair.admission(&leaf);
        let worktree = engine_action(
            &bound,
            "worktree_setup",
            &json!({
                "job_run_id": leaf,
                "run_id": leaf,
                "task_ids": [task],
                "base": "main",
                "base_sync": "local",
                "landing_mode": "local",
            }),
        );
        let checkout = PathBuf::from(worktree["workspace_path"].as_str().unwrap());
        std::fs::write(checkout.join(FILE), FIRST).unwrap();
        let _committed = engine_action(
            &bound,
            "git_commit",
            &json!({
                "job_run_id": leaf,
                "scope": "all",
                "workspace_path": worktree["workspace_path"],
                "base_ref": worktree["base_ref"],
                "base_sha": worktree["base_sha"],
                "implementation": {"status": "success", "execution_summary": "Outcome: success"},
            }),
        );
        let validated = engine_action(
            &bound,
            "claim_validate",
            &json!({
                "workspace_path": worktree["workspace_path"],
                "base_sync": "local",
                "base_sha": worktree["base_sha"],
            }),
        );
        let candidate: HandoffCandidate =
            serde_json::from_value(validated["candidate"].clone()).unwrap();
        let validation: Vec<HandoffArtifactRef> =
            serde_json::from_value(validated["validation"].clone()).unwrap();

        let mut wire = serde_json::to_value(TaskHandoff {
            schema_version: 1,
            workspace_id: record.destination.owner_workspace_id.clone(),
            task_id: task.clone(),
            claim_id: owner.claim_of(&leaf),
            machine_id: OWNER.into(),
            run_id: leaf.clone(),
            candidate,
            review: HandoffReview::not_required(),
            execution_summary: "Outcome: success\nLegacy handoff without unmet_criteria.".into(),
            validation,
            footprint_widening: vec![],
            owed_criteria: vec![],
            unmet_criteria: None,
            regression_from: vec![],
            visual: None,
        })
        .unwrap();
        wire.as_object_mut().unwrap().remove("unmet_criteria");
        let legacy: TaskHandoff = serde_json::from_value(wire).unwrap();
        assert_eq!(legacy.unmet_criteria, None, "{case}");

        owner.pair.advance(
            &leaf,
            LocalPullMutation::Settle(Box::new(ClaimMutation::AcceptHandoff(legacy))),
        );
        owner
            .pair
            .follower_jobs
            .finalize_job_run(&leaf, JobRunState::Success, Utc::now(), None)
            .unwrap();
        let settled = owner.pair.pass(&owner.drain);
        assert!(settled["error"].is_null(), "{case}: {settled}");
        let claim = owner.claim_of(&leaf);
        let accepted = owner.accepted(&claim);
        assert_eq!(accepted.handoff.unmet_criteria, None, "{case}");
        let reports = notes(&owner.pair.owner_task(&task), UNMET_CRITERIA_REPORTED_EVENT);
        assert_eq!(
            reports,
            vec![prior_note],
            "{case}: legacy handoff must not append a clearing report"
        );

        let landed = owner.land(&task).expect("the candidate lands");
        assert_eq!(landed["phase"], "landed", "{case}: {landed}");
        let shown = owner.pair.owner_task(&task);
        assert_eq!(
            shown["status"], "review",
            "{case}: preserved report must keep the task out of done: {shown}"
        );
        let held = notes(&shown, UNMET_CRITERIA_HELD_EVENT);
        assert_eq!(held.len(), 1, "{case}: {shown}");
    }
}

/// A current `claim_handoff` without an implementer output (such as a resumed
/// candidate skipping implementation) omits `unmet_criteria` (`None`) and
/// preserves any active prior report, whereas an explicit all-met implementer
/// output clears even an unreadable prior report.
fn claim_handoff_distinguishes_missing_implementation_from_explicit_all_met() {
    let owner = OwnerLocal::new();
    let task = owner.pair.tasks[0].clone();
    orbit_core::test_support::EngineHost::new(&owner.pair.wire.owner)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                append_history: vec![
                    orbit_types::task::TaskHistoryEntry::new(
                        Utc::now(),
                        "system",
                        UNMET_CRITERIA_REPORTED_EVENT,
                    )
                    .with_note(Some("not json".to_string())),
                ],
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("unreadable prior report");

    let leaf = owner.handed_off_leaf(implement_first);
    let claim = owner.claim_of(&leaf);
    let accepted = owner.accepted(&claim);
    assert_eq!(accepted.handoff.unmet_criteria, Some(Vec::new()));
    let reports = notes(&owner.pair.owner_task(&task), UNMET_CRITERIA_REPORTED_EVENT);
    assert_eq!(reports.len(), 2, "{reports:?}");
    assert!(report(&reports[1]).criteria.is_empty());
    let landed = owner.land(&task).expect("the candidate lands");
    assert_eq!(landed["phase"], "landed", "{landed}");
    assert_eq!(owner.pair.owner_status(&task), "done");

    // A fresh task with an active report, then run `claim_handoff`
    // directly with `implementation: null` (resumed candidate without implementer).
    let owner = OwnerLocal::new();
    let task = owner.pair.tasks[0].clone();
    orbit_core::test_support::EngineHost::new(&owner.pair.wire.owner)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                append_history: vec![
                    orbit_types::task::TaskHistoryEntry::new(
                        Utc::now(),
                        "system",
                        UNMET_CRITERIA_REPORTED_EVENT,
                    )
                    .with_note(Some(
                        json!({"run_id": "jrun-prior", "criteria": [
                            {"criterion": 1, "status": "unmet", "reason": "still missing"}
                        ]})
                        .to_string(),
                    )),
                ],
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("active prior report");

    let leaf2 = owner.pair.running_leaf(&owner.drain, 1);
    let bound2 = owner.bound(&leaf2);
    let worktree = engine_action(
        &bound2,
        "worktree_setup",
        &json!({
            "job_run_id": leaf2,
            "run_id": leaf2,
            "task_ids": [task],
            "base": "main",
            "base_sync": "local",
            "landing_mode": "local",
        }),
    );
    let checkout = PathBuf::from(worktree["workspace_path"].as_str().unwrap());
    std::fs::write(checkout.join(FILE), REPAIRED).unwrap();
    let _committed = engine_action(
        &bound2,
        "git_commit",
        &json!({
            "job_run_id": leaf2,
            "scope": "all",
            "workspace_path": worktree["workspace_path"],
            "base_ref": worktree["base_ref"],
            "base_sha": worktree["base_sha"],
            "implementation": {"status": "success", "execution_summary": "Outcome: success"},
        }),
    );
    let validated = engine_action(
        &bound2,
        "claim_validate",
        &json!({
            "workspace_path": worktree["workspace_path"],
            "base_sync": "local",
            "base_sha": worktree["base_sha"],
        }),
    );
    engine_action(
        &bound2,
        "claim_handoff",
        &json!({
            "workspace_path": worktree["workspace_path"],
            "base_sync": "local",
            "base_sha": worktree["base_sha"],
            "candidate": validated["candidate"],
            "validation": validated["validation"],
            "execution_summary": "Outcome: success\nReused candidate without re-implementing.",
            "implementation": Value::Null,
        }),
    );
    owner
        .pair
        .follower_jobs
        .finalize_job_run(&leaf2, JobRunState::Success, Utc::now(), None)
        .unwrap();
    let settled = owner.pair.pass(&owner.drain);
    assert!(settled["error"].is_null(), "{settled}");
    let accepted2 = owner.accepted(&owner.claim_of(&leaf2));
    assert_eq!(accepted2.handoff.unmet_criteria, None);
    let landed2 = owner.land(&task).expect("lands with preserved hold");
    assert_eq!(landed2["phase"], "landed", "{landed2}");
    assert_eq!(owner.pair.owner_status(&task), "review");
    assert_eq!(
        notes(&owner.pair.owner_task(&task), UNMET_CRITERIA_HELD_EVENT).len(),
        1
    );
}

/// A previously admitted or pending handoff settles cleanly or enters an
/// explicit `protocol_skew` recovery path against a pre-`unmet_criteria` owner:
/// - an all-met handoff (`Some([])`) falls back to omitting the unknown field
///   and settles compatibly on the older owner;
/// - a handoff reporting unmet criteria never drops them, surfaces
///   `protocol_skew` while holding admissions, and either delivers unchanged
///   once the owner upgrades or closes obsolete after operator recovery.
fn pending_handoffs_against_older_owner_settle_or_hold_for_recovery() {
    // 1. Previously admitted all-met handoff settles compatibly against an
    //    older owner whose decoder rejects `unmet_criteria`.
    {
        let pair = Pair::new(1);
        let drain = pair.run_drain();
        let leaf = pair.running_leaf(&drain, 1);
        let delivered = handoff(&pair.admission(&leaf));
        assert_eq!(delivered.unmet_criteria, Some(Vec::new()));
        *pair.wire.reject_unknown_unmet_criteria.lock().unwrap() = true;

        pair.advance(
            &leaf,
            LocalPullMutation::Settle(Box::new(ClaimMutation::AcceptHandoff(delivered))),
        );
        pair.follower_jobs
            .finalize_job_run(&leaf, JobRunState::Success, Utc::now(), None)
            .unwrap();
        let settled = pair.pass(&drain);
        assert!(settled["error"].is_null(), "{settled}");
        assert_eq!(settled["settlement_refused"], 0, "{settled}");
        let claim = orbit_core::unit::distributed::pull_leaf_claim(pair.follower.stored(), &leaf)
            .unwrap()
            .unwrap();
        assert_eq!(claim.settlement_phase, "settled");
        let calls = pair.wire.calls("orbit.drain.claim.settle");
        assert_eq!(
            calls.len(),
            2,
            "first with [] then compatible fallback: {calls:?}"
        );
        assert!(
            calls[0]["settlement"]["AcceptHandoff"]
                .get("unmet_criteria")
                .is_some()
        );
        assert!(
            calls[1]["settlement"]["AcceptHandoff"]
                .get("unmet_criteria")
                .is_none()
        );
    }

    // 2. Nonempty unmet_criteria handoff holds with `protocol_skew`, then
    //    delivers intact once the owner upgrades.
    {
        let pair = Pair::new(2);
        let drain = pair.run_drain();
        let leaf = pair.running_leaf(&drain, 1);
        let task = pair.claimed_task(&leaf);
        let mut delivered = handoff(&pair.admission(&leaf));
        delivered.unmet_criteria = Some(
            UnmetCriterion::from_output(&json!({"unmet_criteria": [
                {"criterion": 2, "status": "partial", "reason": "docs missing"}
            ]}))
            .unwrap(),
        );
        *pair.wire.reject_unknown_unmet_criteria.lock().unwrap() = true;

        pair.advance(
            &leaf,
            LocalPullMutation::Settle(Box::new(ClaimMutation::AcceptHandoff(delivered))),
        );
        pair.follower_jobs
            .finalize_job_run(&leaf, JobRunState::Success, Utc::now(), None)
            .unwrap();
        let pulls_before = pair.wire.calls("orbit.task.pull").len();
        let held = pair.pass_with(&drain, 2);
        assert_eq!(held["settlement_refused"], 1, "{held}");
        assert_eq!(held["settlement_refused_holding"], 1, "{held}");
        assert_eq!(
            pair.wire.calls("orbit.task.pull").len(),
            pulls_before,
            "protocol_skew settlement refusal must hold fresh pulls"
        );
        let refused = orbit_core::unit::distributed::pull_drain_refused_settlements(
            pair.follower.stored(),
            &drain,
        )
        .unwrap();
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!(
            refused[0].code.as_deref(),
            Some("protocol_skew"),
            "{refused:?}"
        );

        // Owner upgrades and now understands `unmet_criteria`.
        *pair.wire.reject_unknown_unmet_criteria.lock().unwrap() = false;
        pair.elapse_settlement_backoff(&leaf);
        let recovered = pair.pass(&drain);
        assert!(recovered["error"].is_null(), "{recovered}");
        assert_eq!(recovered["settlement_refused"], 0, "{recovered}");
        let owner_task = pair.owner_task(&task);
        let reports = notes(&owner_task, UNMET_CRITERIA_REPORTED_EVENT);
        assert_eq!(reports.len(), 1, "{owner_task}");
        assert_eq!(report(&reports[0]).criteria.len(), 1);
    }

    // 3. Operator recovery on the older owner closes the skewed pending
    //    settlement cleanly as obsolete.
    {
        let pair = Pair::new(1);
        let drain = pair.run_drain();
        let leaf = pair.running_leaf(&drain, 1);
        let task = pair.claimed_task(&leaf);
        let claim_id = pair.owner_claim_for_leaf(&leaf)["claim"]["claim_id"]
            .as_str()
            .unwrap()
            .to_string();
        let mut delivered = handoff(&pair.admission(&leaf));
        delivered.unmet_criteria = Some(
            UnmetCriterion::from_output(&json!({"unmet_criteria": [
                {"criterion": 1, "status": "unmet", "reason": "missing"}
            ]}))
            .unwrap(),
        );
        *pair.wire.reject_unknown_unmet_criteria.lock().unwrap() = true;
        pair.advance(
            &leaf,
            LocalPullMutation::Settle(Box::new(ClaimMutation::AcceptHandoff(delivered))),
        );
        pair.follower_jobs
            .finalize_job_run(&leaf, JobRunState::Success, Utc::now(), None)
            .unwrap();
        let held = pair.pass(&drain);
        assert_eq!(held["settlement_refused"], 1, "{held}");

        orbit_core::app::review::recover_claim_as_operator(
            &pair.wire.owner,
            &claim_id,
            "running",
            orbit_types::task::TaskStatus::Blocked,
            "operator",
            "Owner predates unmet_criteria; rescued manually",
            ("operator-recover", "recover-skewed-handoff"),
        )
        .unwrap();
        pair.elapse_settlement_backoff(&leaf);
        let closed = pair.pass(&drain);
        assert!(closed["error"].is_null(), "{closed}");
        let claim_view =
            orbit_core::unit::distributed::pull_leaf_claim(pair.follower.stored(), &leaf)
                .unwrap()
                .unwrap();
        assert_eq!(claim_view.settlement_phase, "settled");
        assert!(
            claim_view
                .refusal
                .as_deref()
                .unwrap()
                .contains("already ended")
        );
        assert_eq!(pair.owner_status(&task), "blocked");
    }
}

/// A list the implement step would refuse never reaches the task's history.
fn a_claimed_handoff_with_a_malformed_unmet_list_is_refused() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let mut delivered = handoff(&pair.admission(&leaf));
    let mut unmet = UnmetCriterion::from_output(&json!({"unmet_criteria": [
        {"criterion": 1, "status": "unmet", "reason": "first"}
    ]}))
    .unwrap();
    unmet.push(unmet[0].clone());
    delivered.unmet_criteria = Some(unmet);
    pair.advance(
        &leaf,
        LocalPullMutation::Settle(Box::new(ClaimMutation::AcceptHandoff(delivered.clone()))),
    );
    pair.follower_jobs
        .finalize_job_run(&leaf, JobRunState::Success, Utc::now(), None)
        .unwrap();
    let settled = pair.pass(&drain);
    assert_eq!(settled["settlement_refused"], 1, "{settled}");
    let refused = orbit_core::unit::distributed::pull_drain_refused_settlements(
        pair.follower.stored(),
        &drain,
    )
    .unwrap();
    assert!(
        refused[0].reason.contains("names criterion 1 twice"),
        "{refused:?}"
    );
    let task = pair.owner_task(&delivered.task_id);
    assert_ne!(task["status"], "review", "{task}");
    assert!(
        notes(&task, UNMET_CRITERIA_REPORTED_EVENT).is_empty(),
        "{task}"
    );
}

/// An owner-policy landing whose handoff owes one typed post-deploy criterion
/// and also reports a different unmet criterion lands in `review` with both
/// obligations recorded: the owed record and the unmet-criteria hold.
fn a_handoff_owing_post_deploy_and_reporting_unmet_records_both_holds() {
    let owner = OwnerLocal::new();
    post_deploy::assess(&owner.pair, true);
    let owed = post_deploy::owed();
    let leaf = owner.handed_off_leaf_with(
        json!({
            "owed_criteria": [{
                "criterion": owed.criterion,
                "host": owed.host,
                "command": owed.command,
                "target": owed.target,
            }],
            "unmet_criteria": [
                {"criterion": 2, "status": "partial", "reason": "docs missing"}
            ],
        }),
        implement_first,
    );
    let task = owner.pair.claimed_task(&leaf);
    let claim = owner.claim_of(&leaf);
    let accepted = owner.accepted(&claim);
    assert_eq!(accepted.handoff.owed_criteria.len(), 1);

    owner
        .land(&task)
        .expect("the owner policy lands the candidate");
    assert_eq!(owner.claim_phase(&claim), "landed");
    let shown = owner.pair.owner_task(&task);
    assert_eq!(shown["status"], "review", "{shown}");
    assert_eq!(shown["owed_criteria"][0]["state"], "owed", "{shown}");
    assert_eq!(shown["owed_criteria"][0]["criterion"], 1, "{shown}");
    let held = notes(&shown, UNMET_CRITERIA_HELD_EVENT);
    assert_eq!(held.len(), 1, "{shown}");
    let reason = format!(
        "held for review: the implementer of run {} handed off criterion 2 partial",
        accepted.handoff.run_id
    );
    assert!(held[0].starts_with(&reason), "{held:?}");
    assert!(!held[0].contains("criterion 1"), "{held:?}");
    let comments = comments_of(&shown);
    assert_eq!(comments.matches(&reason).count(), 1, "{comments}");
}

/// Settle `delivered` as `leaf`'s handoff and let the drain pass record it.
fn settle_delivered(pair: &Pair, drain: &str, leaf: &str, delivered: &TaskHandoff) {
    pair.advance(
        leaf,
        LocalPullMutation::Settle(Box::new(ClaimMutation::AcceptHandoff(delivered.clone()))),
    );
    pair.follower_jobs
        .finalize_job_run(leaf, JobRunState::Success, Utc::now(), None)
        .unwrap();
    let settled = pair.pass(drain);
    assert!(settled["error"].is_null(), "{settled}");
}

/// Approve `delivered` as the operator, dispatch its landing and record the
/// merge, as `complete_landing` in `landing_attribution` does.
fn approve_and_land(pair: &Pair, delivered: &TaskHandoff) {
    let owner = &pair.wire.owner;
    let accepted =
        orbit_core::app::review::accepted_task_handoff(owner.stored(), &delivered.claim_id)
            .expect("accepted handoff");
    let context = ClaimInvocation::trusted_operator(
        delivered.task_id.clone(),
        delivered.claim_id.clone(),
        "operator".into(),
    )
    .with_handoff_observation(HandoffObservation {
        candidate: delivered.candidate.clone(),
        footprint_widening: vec![],
        required_commands: vec![],
        owner_completion_authority: None,
        review: None,
        known_red: vec![],
        light_delivery: vec![],
    });
    orbit_core::app::task::mutate_execution_claim(
        owner.host(),
        Some(&context),
        "approve-unmet-criteria-landing",
        &ClaimMutation::ApproveHandoff {
            handoff_id: accepted.handoff_id.clone(),
            candidate: delivered.candidate.clone(),
        },
    )
    .expect("operator approval recorded");
    orbit_core::app::task::mutate_execution_claim(
        owner.host(),
        Some(&context),
        "dispatch-unmet-criteria-landing",
        &ClaimMutation::DispatchLanding {
            handoff_id: accepted.handoff_id.clone(),
            job_run_id: None,
        },
    )
    .expect("landing dispatched");
    ReviewGate::record_handoff_landing(
        &orbit_core::test_support::EngineHost::new(owner),
        &HandoffLandingUpdate {
            handoff_id: accepted.handoff_id,
            step: HandoffLandingStep::Complete,
            observed: Some(delivered.candidate.clone()),
            evidence: json!({
                "delivery": {"merge_commit": "e".repeat(40), "pr_number": 42},
                "pull_request": 42,
            })
            .to_string(),
        },
    )
    .expect("the approved merge lands");
}

/// An operator's approval names an unreadable newest report instead of
/// accepting it silently, and the approved change still lands — but the
/// landed task stays in `review` under a hold naming the report, as it does
/// for the external-merge settlement of a stopped handoff.
fn an_operator_approved_unreadable_report_lands_but_stays_held_in_review() {
    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    // An unreadable prior report, written before this claim binds; a legacy
    // handoff that omits `unmet_criteria` preserves it.
    orbit_core::test_support::EngineHost::new(&pair.wire.owner)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                append_history: vec![
                    orbit_types::task::TaskHistoryEntry::new(
                        Utc::now(),
                        "system",
                        UNMET_CRITERIA_REPORTED_EVENT,
                    )
                    .with_note(Some("not json".to_string())),
                ],
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("unreadable prior report");

    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), task);
    let mut delivered = handoff(&pair.admission(&leaf));
    delivered.unmet_criteria = None;
    settle_delivered(&pair, &drain, &leaf, &delivered);
    let shown = pair.owner_task(&task);
    assert_eq!(
        notes(&shown, UNMET_CRITERIA_REPORTED_EVENT),
        vec!["not json".to_string()],
        "the legacy handoff preserves the unreadable report: {shown}"
    );

    approve_and_land(&pair, &delivered);

    let shown = pair.owner_task(&task);
    let approvals = notes(&shown, "handoff_approved");
    assert!(
        approvals
            .iter()
            .any(|note| note.contains("cannot be read") && note.contains("unreadable")),
        "approving says the report cannot be read: {approvals:?}"
    );
    assert_eq!(
        pair.owner_claim_for_leaf(&leaf)["claim"]["phase"],
        "landed",
        "the approved change still lands: {shown}"
    );
    assert_eq!(shown["status"], "review", "{shown}");
    let held = notes(&shown, UNMET_CRITERIA_HELD_EVENT);
    assert_eq!(held.len(), 1, "{shown}");
    assert!(
        held[0].contains("unmet-criteria report") && held[0].contains("unreadable"),
        "the hold names the report: {held:?}"
    );
    let comments = comments_of(&shown);
    assert!(
        comments.contains("unreadable") && comments.contains("stays in review for a person"),
        "the hold names the next step on the task: {comments}"
    );
    assert!(
        notes(&shown, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT).is_empty(),
        "{shown}"
    );
}

/// A readable shortfall under an operator's approval completes as it did
/// before: approval accepts it, no hold is recorded, and the landed task
/// reaches `done`.
fn an_operator_approved_readable_shortfall_completes() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let mut delivered = handoff(&pair.admission(&leaf));
    delivered.unmet_criteria = Some(
        UnmetCriterion::from_output(&json!({"unmet_criteria": [
            {"criterion": 1, "status": "partial", "reason": "docs missing"}
        ]}))
        .unwrap(),
    );
    settle_delivered(&pair, &drain, &leaf, &delivered);
    assert_eq!(
        notes(&pair.owner_task(&task), UNMET_CRITERIA_REPORTED_EVENT).len(),
        1
    );

    approve_and_land(&pair, &delivered);

    let shown = pair.owner_task(&task);
    let approvals = notes(&shown, "handoff_approved");
    assert!(
        !approvals.iter().any(|note| note.contains("cannot be read")),
        "a readable report draws no unreadable warning: {approvals:?}"
    );
    assert_eq!(
        pair.owner_claim_for_leaf(&leaf)["claim"]["phase"],
        "landed",
        "{shown}"
    );
    assert_eq!(shown["status"], "done", "{shown}");
    assert!(
        notes(&shown, UNMET_CRITERIA_HELD_EVENT).is_empty(),
        "{shown}"
    );
}

crate::scenario_table!(
    unmet_criteria_landing_scenarios,
    a_claimed_handoff_reporting_an_unmet_criterion_lands_held_in_review,
    an_all_met_claimed_handoff_clears_an_earlier_report_and_lands_done,
    a_legacy_handoff_omitting_unmet_criteria_preserves_active_and_unreadable_reports,
    claim_handoff_distinguishes_missing_implementation_from_explicit_all_met,
    pending_handoffs_against_older_owner_settle_or_hold_for_recovery,
    a_claimed_handoff_with_a_malformed_unmet_list_is_refused,
    a_handoff_owing_post_deploy_and_reporting_unmet_records_both_holds,
    an_operator_approved_unreadable_report_lands_but_stays_held_in_review,
    an_operator_approved_readable_shortfall_completes
);

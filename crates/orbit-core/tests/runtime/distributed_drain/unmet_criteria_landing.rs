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
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::workflow::{
    UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_REPORTED_EVENT, UnmetCriteriaReport, UnmetCriterion,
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
        UnmetCriterion::from_output(&json!({"unmet_criteria": [
            {"criterion": 2, "status": "partial", "reason": "docs missing"}
        ]}))
        .unwrap(),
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
    assert_eq!(recorded.criteria, accepted.handoff.unmet_criteria);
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
    assert!(accepted.handoff.unmet_criteria.is_empty());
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

/// A list the implement step would refuse never reaches the task's history.
fn a_claimed_handoff_with_a_malformed_unmet_list_is_refused() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let mut delivered = handoff(&pair.admission(&leaf));
    delivered.unmet_criteria = UnmetCriterion::from_output(&json!({"unmet_criteria": [
        {"criterion": 1, "status": "unmet", "reason": "first"}
    ]}))
    .unwrap();
    delivered
        .unmet_criteria
        .push(delivered.unmet_criteria[0].clone());
    pair.advance(
        &leaf,
        LocalPullMutation::Settle(Box::new(ClaimMutation::AcceptHandoff(delivered.clone()))),
    );
    pair.follower_jobs
        .finalize_job_run(&leaf, JobRunState::Success, Utc::now(), None)
        .unwrap();
    let settled = pair.pass(&drain);
    assert_eq!(settled["settlement_refused"], 1, "{settled}");
    let refused =
        orbit_core::unit::distributed::pull_drain_refused_settlements(&pair.follower, &drain)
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

crate::scenario_table!(
    unmet_criteria_landing_scenarios,
    a_claimed_handoff_reporting_an_unmet_criterion_lands_held_in_review,
    an_all_met_claimed_handoff_clears_an_earlier_report_and_lands_done,
    a_claimed_handoff_with_a_malformed_unmet_list_is_refused
);

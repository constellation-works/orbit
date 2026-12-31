//! `workflow.approval_hold_tags`: a proposal carrying one of the listed tags
//! waits for a person at every automatic promotion authority, and only its
//! approval is held.

use super::*;

const HOLD: &str = "approval_hold_tag";

fn approvals_readout(ws: &Workspace) -> Value {
    orbit_core::unit::workspace_auto::workspace_auto_readiness(&ws.runtime, &[], None, 50, &[])
        .unwrap()["approvals"]
        .clone()
}

/// The default holds `security` and says so the same way
/// before the pilot, after a clean pilot, in the readiness report and in the
/// CI sweep.
fn a_listed_tag_holds_a_clean_proposal_and_names_its_release() {
    let (ws, drain) = harness();
    let held = ws.tagged_task("held", &["Security"]);
    assert_tag_holds_at_drain(&ws, &drain, &held, HOLD);
    for readout in [ws.select(&drain), approvals_readout(&ws)] {
        assert_held(&readout, &held, HOLD);
        assert_held_detail(&readout, &held, "`security`");
        assert_held_detail(&readout, &held, "workflow.approval_hold_tags");
        assert_held_detail(&readout, &held, "a person approves the task");
        assert_eq!(readout["held_by_reason"][HOLD], 1, "{readout}");
    }
    let filed = ws.tagged_task(
        "ci failure",
        &["ci-failure-sweep", "ci-failure:fixture-key", "security"],
    );
    let applied = ws.sweep_ok(&filed, assessment(&filed));
    assert_classification(&applied, "ci_sweep_admission", HOLD);
    assert_status(&ws, &filed, TaskStatus::Proposed);
}

/// A pilot asked for by hand still assesses the proposal, and its clean
/// receipt is not reused as an approval.
fn a_held_proposal_is_still_assessed_and_its_receipt_does_not_approve_it() {
    let (ws, drain) = harness_for(3600);
    let held = ws.tagged_task("held", &["security"]);
    let (explicit, prepared) = explicit_pilot(&ws, &held);
    let applied = succeeded(ws.apply_unpromoted(&explicit, &prepared, &held));
    assert_eq!(applied["applied_count"], 1, "{applied}");
    ws.finish(&explicit, JobRunState::Success);
    let selection = assert_idle_hold(&ws, &drain, &held, HOLD);
    assert_eq!(selection["reused"], json!([]), "{selection}");
    assert_status(&ws, &held, TaskStatus::Proposed);
}

/// A person's approval is enough: the tag stays and a drain takes the task.
fn a_persons_approval_releases_the_task_to_the_drain() {
    let (ws, drain) = harness_for(3600);
    let held = ws.tagged_task("held", &["security-review"]);
    assert_idle_hold(&ws, &drain, &held, HOLD);
    task::approve_task(&ws.runtime, &held.id, Some("rated".into()), None).unwrap();
    assert_status(&ws, &held, TaskStatus::Backlog);
    let input = json!({"run_id": drain, "max_active_leaf_runs": 4});
    let admitted = ws.action("classify_workspace_auto_tasks", input).unwrap();
    assert!(
        admitted["loose_task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(held.id)),
        "{admitted}"
    );
}

/// The default also holds `breaking-change` and says why before the pilot
/// and in the readiness report.
fn breaking_change_holds_a_clean_proposal_by_default_and_names_its_release() {
    let (ws, drain) = harness();
    let held = ws.tagged_task("breaking", &["breaking-change"]);
    assert_tag_holds_at_drain(&ws, &drain, &held, HOLD);
    for readout in [ws.select(&drain), approvals_readout(&ws)] {
        assert_held(&readout, &held, HOLD);
        assert_held_detail(&readout, &held, "`breaking-change`");
        assert_held_detail(&readout, &held, "workflow.approval_hold_tags");
        assert_held_detail(&readout, &held, "a person approves the task");
        assert_eq!(readout["held_by_reason"][HOLD], 1, "{readout}");
    }
    assert_status(&ws, &held, TaskStatus::Proposed);
}

/// The workspace's list replaces the default, and an empty one holds nothing.
fn the_configured_list_decides_which_tags_hold() {
    for (list, held_tag, free_tags) in [
        (
            "[\"Billing\"]",
            Some("billing"),
            &["security", "breaking-change"][..],
        ),
        ("[]", None, &["security", "breaking-change"][..]),
    ] {
        let ws = Workspace::with_config(&format!("approval_hold_tags = {list}\n"));
        let drain = ws.drain();
        let held = held_tag.map(|tag| ws.tagged_task("held", &[tag]));
        let free: Vec<_> = free_tags
            .iter()
            .map(|tag| ws.tagged_task(&format!("free {tag}"), &[tag]))
            .collect();
        let free_refs: Vec<_> = free.iter().collect();
        let pilot = ws.dispatch(&drain, &free_refs);
        if let Some(held) = &held {
            assert_held(&ws.select(&drain), held, HOLD);
        }
        let assessments = free.iter().map(assessment).collect();
        ws.pilot_ok(&drain, &pilot, assessments);
        for task in &free {
            assert_status(&ws, task, TaskStatus::Backlog);
        }
    }
}

/// A hold the pilot recorded does not outlive the tag that caused it.
fn a_recorded_tag_hold_ends_with_the_tag() {
    let (ws, drain) = harness();
    let held = ws.tagged_task("held", &["security"]);
    assert_tag_holds_at_drain(&ws, &drain, &held, HOLD);
    task::update_task_with_identity(
        &ws.runtime,
        &held.id,
        TaskUpdateParams {
            tags: Some(vec![]),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    let selection = ws.select(&drain);
    assert_ne!(held_reason(&selection, &held), Some(HOLD), "{selection}");
}

crate::scenario_table!(
    approval_hold_tag_scenarios,
    a_listed_tag_holds_a_clean_proposal_and_names_its_release,
    a_held_proposal_is_still_assessed_and_its_receipt_does_not_approve_it,
    a_persons_approval_releases_the_task_to_the_drain,
    breaking_change_holds_a_clean_proposal_by_default_and_names_its_release,
    the_configured_list_decides_which_tags_hold,
    a_recorded_tag_hold_ends_with_the_tag
);

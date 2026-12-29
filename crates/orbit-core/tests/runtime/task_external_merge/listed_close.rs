//! Closing merged tasks with one answer for all of them. Each case is one task
//! of such a list, answered as the dashboard answers it.

use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_types::task::{Task, TaskHistoryEntry};

use super::close_without_landing::repository;
use super::reopening::{merged_in_review, press, reopen};
use super::*;

crate::scenario_table!(
    listed_close,
    a_listed_close_is_recorded_as_a_single_one_and_can_be_taken_back,
    a_listed_close_refuses_a_task_that_changes_while_its_merge_is_read,
    a_listed_close_refuses_what_needs_a_look_of_its_own
);

fn stored(fx: &Fixture, id: &str) -> (Task, Vec<TaskHistoryEntry>) {
    let rt = fx.runtime.stored();
    (
        task::get_task(rt, id).unwrap(),
        task::get_task_history(rt, id).unwrap(),
    )
}

/// Answer `shown` as one task of a list.
fn answer(fx: &Fixture, operator: bool, shown: &Task) -> Result<(), String> {
    answer_with(fx, operator, shown, task::ListedAnswer::CloseMerged)
}

fn answer_with(
    fx: &Fixture,
    operator: bool,
    shown: &Task,
    answer: task::ListedAnswer,
) -> Result<(), String> {
    press(
        &fx.runtime,
        operator,
        "close",
        &shown.id,
        task::DashboardAction::AnswerListed {
            entry: task::ListedTask {
                id: shown.id.clone(),
                version: shown.updated_at,
            },
            answer,
        },
    )
}

fn append(runtime: &Run, id: &str, event: &str, note: Value) {
    append_entry(
        runtime,
        id,
        TaskHistoryEntry::new(Utc::now(), "system", event).with_note(Some(note.to_string())),
    );
}

fn append_entry(runtime: &Run, id: &str, entry: TaskHistoryEntry) {
    orbit_engine::RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(runtime),
        id,
        orbit_engine::TaskAutomationUpdate {
            append_history: vec![entry],
            ..Default::default()
        },
    )
    .unwrap();
}

fn a_listed_close_is_recorded_as_a_single_one_and_can_be_taken_back() {
    let fx = repository();
    let single = merged_in_review(&fx, 81);
    let listed = merged_in_review(&fx, 82);
    let request = serde_json::from_value(json!({
        "expected_status": "review", "status": "done", "review_approval": true,
        "confirmed_runs": [],
    }))
    .unwrap();
    let action = task::DashboardAction::Close {
        id: single.clone(),
        request,
    };
    press(&fx.runtime, true, "close", &single, action).unwrap();
    let shown = stored(&fx, &listed).0;
    answer(&fx, true, &shown).unwrap();
    assert_eq!(fx.status(&listed), Done);

    let record = |id: &str| -> Vec<_> {
        stored(&fx, id)
            .1
            .into_iter()
            .map(|entry| (entry.event, entry.by, entry.note, entry.to_status))
            .collect()
    };
    assert_eq!(record(&listed), record(&single));

    // The same answer again meets a task that has changed.
    let closed = stored(&fx, &listed);
    let refused = answer(&fx, true, &shown).unwrap_err();
    assert!(refused.contains("changed since it was shown"), "{refused}");
    assert_eq!(stored(&fx, &listed), closed);

    reopen(&fx, &listed).unwrap();
    assert_eq!(fx.status(&listed), Review);
    // What the operator took back is looked at by itself.
    let refused = answer(&fx, true, &stored(&fx, &listed).0).unwrap_err();
    assert!(refused.contains("you reopened it"), "{refused}");
    assert_eq!(fx.status(&listed), Review);
}

fn a_listed_close_refuses_a_task_that_changes_while_its_merge_is_read() {
    let fx = repository();
    let id = merged_in_review(&fx, 89);
    let shown = stored(&fx, &id).0;
    let (runtime, changed) = (fx.runtime.clone(), id.clone());
    fx.forge.0.lock().unwrap().during_merged_read = Some(Box::new(move || {
        append(&runtime, &changed, "noted", json!("written meanwhile"));
    }));
    let refused = answer(&fx, true, &shown).unwrap_err();
    assert!(refused.contains("changed since it was shown"), "{refused}");
    assert_eq!(fx.status(&id), Review);
    assert_eq!(stored(&fx, &id).1.last().unwrap().event, "noted");
}

fn a_listed_close_refuses_what_needs_a_look_of_its_own() {
    let fx = repository();
    let open_criterion = merged_in_review(&fx, 83);
    append(
        &fx.runtime,
        &open_criterion,
        "unmet_criteria_reported",
        json!({"run_id": "jrun-1", "criteria": [
            {"criterion": 1, "status": "unmet", "reason": "Not done."}
        ]}),
    );
    let unreadable = merged_in_review(&fx, 84);
    append(
        &fx.runtime,
        &unreadable,
        "unmet_criteria_reported",
        json!("torn"),
    );
    let unchecked = merged_in_review(&fx, 85);
    append(
        &fx.runtime,
        &unchecked,
        "merge_settlement_refused",
        json!({
            "code": "unverified_merged_head", "pull_request": 85, "head_sha": "abc",
            "reason": "nobody reviewed the merged head",
        }),
    );
    let on_hold = merged_in_review(&fx, 90);
    cli_upd(
        &fx,
        &on_hold,
        json!({"hold": {"reason": "waits for the release", "until": "Monday"}}),
    )
    .unwrap();
    let for_a_person = merged_in_review(&fx, 91);
    let rule = CompletionHold {
        rule: "security-paths".into(),
        field: CompletionHoldField::Paths,
        pattern: "src/auth/**".into(),
        matched: "src/auth/session.rs".into(),
        matched_task_id: None,
        run_id: "jrun-held".into(),
    };
    append_entry(
        &fx.runtime,
        &for_a_person,
        TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
            .with_decision(Some(TaskDecision::CompletionHeld(rule))),
    );
    let unmerged = fx.add_task("Not merged", Review, &[86]);
    let no_change = fx.add_task("Delivers no change", Review, &[]);
    cli_upd(&fx, &no_change, json!({"tags": ["no-diff-expected"]})).unwrap();
    let proposal = fx.add_task("Not in review", TaskStatus::Proposed, &[]);
    let claimed = merged_in_review(&fx, 88);
    fx.claim_with_phase(&claimed, "still-held", "handed_off");
    let not_operator = merged_in_review(&fx, 87);
    for (id, operator, reason) in [
        (&open_criterion, true, "criterion 1 unmet"),
        (&unreadable, true, "unreadable"),
        (&unchecked, true, "nobody reviewed the merged head"),
        (&on_hold, true, "it is on hold: waits for the release"),
        (&for_a_person, true, "rule security-paths"),
        (&unmerged, true, "no merge is known"),
        (&no_change, true, "no merge is known"),
        (&claimed, true, "still has a claim"),
        (&proposal, true, "status changed"),
        (&not_operator, false, "operator"),
    ] {
        let before = stored(&fx, id);
        let refused = answer(&fx, operator, &before.0).unwrap_err();
        assert!(refused.contains(reason), "{id}: {refused}");
        assert_eq!(stored(&fx, id), before, "{reason}");
    }
    // The single approval would close a task in review; starting never does.
    let before = stored(&fx, &not_operator);
    let start = task::ListedAnswer::StartProposal;
    let refused = answer_with(&fx, true, &before.0, start).unwrap_err();
    assert!(refused.contains("not a proposal"), "{refused}");
    assert_eq!(stored(&fx, &not_operator), before);
}

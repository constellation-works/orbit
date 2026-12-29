//! Starting proposals with one answer for all of them. Such an answer shows
//! only names, so whatever keeps a proposal for a person refuses it.

use orbit_core::app::task;
use orbit_types::task::{Task, TaskHoldInput, TaskHoldText, TaskType};

use super::promote_held::assess;
use super::*;
use crate::task_external_merge::reopening::press;

#[test]
fn one_answer_starts_only_the_proposals_whose_checks_passed() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::listed_start::one_answer_starts_only_the_proposals_whose_checks_passed",
    ) {
        return;
    }
    let fx = fixture();
    let proposal = |title: &str, tags: &[&str]| {
        fx.add_task(TaskAddParams {
            title: title.into(),
            description: "Adjust the ignore rule for workspace scratch output.".into(),
            acceptance_criteria: vec!["Scratch output is ignored.".into()],
            task_type: Some(TaskType::Chore),
            tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        })
    };
    let stored = |id: &str| task::get_task(fx.runtime.stored(), id).unwrap();
    let answer = |operator: bool, shown: &Task| {
        press(
            &fx.runtime,
            operator,
            "approve",
            &shown.id,
            task::DashboardAction::AnswerListed {
                entry: task::ListedTask {
                    id: shown.id.clone(),
                    version: shown.updated_at,
                },
                answer: task::ListedAnswer::StartProposal,
            },
        )
    };
    let assessed = |title: &str, tags: &[&str], warnings: Value| {
        let id = proposal(title, tags);
        assess(&fx, &id, warnings);
        id
    };

    let clean = assessed("Clean pilot", &[], json!([]));
    let held = assessed("Opted out", &["no-auto-approve"], json!([]));
    let kept = assessed("Kept for a person", &["security"], json!([]));
    let advised = assessed(
        "Pilot left advice",
        &[],
        json!([{"text": "The rule may be wider than needed.", "holds_promotion": false}]),
    );
    let warned = assessed(
        "Pilot has a warning",
        &[],
        json!([{"text": "The scope needs a decision.", "holds_promotion": true}]),
    );
    let edited = assessed("Edited since", &[], json!([]));
    fx.update_task(
        &edited,
        TaskUpdateParams {
            description: Some("Implement a different change after the pilot.".into()),
            ..Default::default()
        },
    );
    let on_hold = assessed("On hold", &[], json!([]));
    fx.update_task(
        &on_hold,
        TaskUpdateParams {
            hold: Some(TaskHoldInput::Set(TaskHoldText {
                reason: "waits for the release".into(),
                until: "Monday".into(),
            })),
            ..Default::default()
        },
    );
    let unassessed = proposal("No pilot", &[]);
    for (id, reason) in [
        (&held, "no-auto-approve"),
        (&kept, "security"),
        (&advised, "has a warning"),
        (&warned, "the task pilot holds it"),
        (&edited, "changed_since_pilot"),
        (&on_hold, "no-drain"),
        (&unassessed, "needs an answer of its own"),
    ] {
        let before = stored(id);
        let refused = answer(true, &before).unwrap_err();
        assert!(refused.contains(reason), "{id}: {refused}");
        assert_eq!(stored(id), before, "{reason}");
    }

    let shown = stored(&clean);
    answer(false, &shown).unwrap_err();
    assert_eq!(stored(&clean), shown);
    answer(true, &shown).unwrap();
    let started = stored(&clean);
    assert_eq!(started.status, TaskStatus::Backlog);
    let refused = answer(true, &shown).unwrap_err();
    assert!(refused.contains("changed since it was shown"), "{refused}");
    assert_eq!(stored(&clean), started);
}

//! A `partial` criterion owed to post-handoff evidence does not refuse a
//! landing that checks that evidence itself: `workflow land` and the owner's
//! automatic landing merge the pull request after its required checks passed,
//! settle the task to done and record the criterion met with the evidence. A
//! partial with no evidence kind still refuses before anything merges, and an
//! external merge settles a partial owed to the merge but not one owed to
//! required checks it never observed.

use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::UNMET_CRITERIA_MET_BY_PIPELINE_EVENT;

use super::*;

crate::scenario_table!(
    owed_evidence,
    land_merges_a_task_whose_only_partial_is_owed_to_required_checks,
    land_still_refuses_a_partial_with_no_evidence_kind_before_merging,
    auto_landing_merges_and_settles_a_partial_owed_to_required_checks,
    an_external_merge_meets_a_partial_owed_to_the_merge_but_not_to_required_checks
);

fn report_owed(fx: &Fixture, task: &str, owed_to: Option<&str>) {
    let mut criterion =
        json!({"criterion": 3, "status": "partial", "reason": "runs after handoff"});
    if let Some(owed_to) = owed_to {
        criterion["owed_to"] = json!(owed_to);
    }
    fx.report_unmet_criteria(
        task,
        &json!({"run_id": "jrun-impl", "criteria": [criterion]}).to_string(),
    );
}

fn met_entries(fx: &Fixture, task: &str) -> Vec<TaskHistoryEntry> {
    task::get_task_history(fx.runtime.stored(), task)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event == UNMET_CRITERIA_MET_BY_PIPELINE_EVENT)
        .collect()
}

/// The one met-by-pipeline record names criterion 3, `owed_to` and evidence
/// containing every part of `evidence`.
fn assert_met(fx: &Fixture, task: &str, owed_to: &str, evidence: &[&str], case: &str) {
    let met = met_entries(fx, task);
    assert_eq!(met.len(), 1, "{case}: {met:?}");
    let record: Value = serde_json::from_str(met[0].note.as_deref().unwrap()).unwrap();
    assert_eq!(record["run_id"], "jrun-impl", "{case}");
    assert_eq!(record["criteria"][0]["criterion"], 3, "{case}");
    assert_eq!(record["criteria"][0]["owed_to"], owed_to, "{case}");
    let detail = record["criteria"][0]["evidence"].as_str().unwrap();
    for part in evidence {
        assert!(detail.contains(part), "{case}: missing {part}: {detail}");
    }
}

fn land_merges_a_task_whose_only_partial_is_owed_to_required_checks() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    // A run with completion authority: without one the operator's merge
    // decides and no report holds.
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Held, None);
    report_owed(&fx, &task, Some("required_checks"));
    let landed = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
        .expect("a partial owed to the required checks lands");
    assert_eq!(landed.status, TaskStatus::Done, "{landed:?}");
    assert!(landed.settlement_pending.is_none(), "{landed:?}");
    assert_eq!(forge.merges(), vec![(LAND_PR, LAND_HEAD.to_string())]);
    fx.assert_done(&task, "land settles the task");
    assert_met(
        &fx,
        &task,
        "required_checks",
        &[&format!("passed on head {LAND_HEAD}"), "Test"],
        "land",
    );
}

fn land_still_refuses_a_partial_with_no_evidence_kind_before_merging() {
    for owed_to in [None, Some("base_ci")] {
        let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
        auto_landing::delivery_run(&fx, &task, "done", JobRunState::Held, None);
        report_owed(&fx, &task, owed_to);
        let error = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
            .expect_err("an unobservable partial still refuses")
            .to_string();
        assert!(
            error.contains("task_landing_refused") && error.contains("criterion 3 partial"),
            "{owed_to:?}: {error}"
        );
        assert!(forge.merges().is_empty(), "{owed_to:?}: nothing merges");
        fx.assert_status(&task, TaskStatus::Review, "refused land stays in review");
        assert!(met_entries(&fx, &task).is_empty(), "{owed_to:?}");
    }
}

fn auto_landing_merges_and_settles_a_partial_owed_to_required_checks() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    auto_landing::observe_passed(&fx, &task);
    report_owed(&fx, &task, Some("required_checks"));
    let landed = task::land_completion_authorized_tasks(&fx.runtime).unwrap();
    assert_eq!(landed.len(), 1, "{landed:?}");
    assert_eq!(forge.merges().len(), 1);
    fx.assert_done(&task, "the owner's landing settles the task");
    assert_met(
        &fx,
        &task,
        "required_checks",
        &[&format!("passed on head {LAND_HEAD}")],
        "auto landing",
    );
}

fn an_external_merge_meets_a_partial_owed_to_the_merge_but_not_to_required_checks() {
    // Required checks: an external merge observed none of them, so it holds.
    let fx = Fixture::new();
    let task = fx.add_task("Owed to checks", TaskStatus::Review, &[711]);
    fx.merge(711, &task, BOT, &fx.base.clone());
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    report_owed(&fx, &task, Some("required_checks"));
    let error = fx.settle_err(&task, "required checks were not observed");
    assert!(error.contains("criterion 3 partial"), "{error}");
    fx.assert_status(&task, TaskStatus::Review, "held");
    assert!(met_entries(&fx, &task).is_empty());

    // The merge: the settlement verified it, so the task settles.
    let fx = Fixture::new();
    let task = fx.add_task("Owed to the merge", TaskStatus::Review, &[712]);
    fx.merge(712, &task, BOT, &fx.base.clone());
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    report_owed(&fx, &task, Some("merged"));
    let settlement = fx.settle_one(&task);
    assert_eq!(settlement.pr_number, 712);
    fx.assert_done(&task, "a partial owed to the merge settles");
    assert_met(
        &fx,
        &task,
        "merged",
        &["pull request #712 merged", &settlement.merge_commit],
        "external merge",
    );
}

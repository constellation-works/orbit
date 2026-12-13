//! A resident with `recover` resumes a delivery still in `review` whose
//! published pull request conflicts with its base. The recovery leaf gets the
//! conflict to resolve on the current base and the result goes through fresh
//! validation and review. A review task whose pull request does not conflict,
//! whose head moved, that is security-tagged, or that already reserved a
//! resident recovery is refused with nothing written. A workspace with
//! `review.timing = off` still admits the conflicting review task, within the
//! pull request's repair budget; a blocked task there stays refused.

use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_types::workflow::{SOURCE_REPAIR_KEY, SourceRepairAdmission};

use super::*;
use crate::task_delivery::source_repair::escalated_publication::{ChecksForge, green_forge};

/// A completion held on a conflicting pull request, the task left in review,
/// under before-PR review, with a forge reporting the conflict on the
/// recorded head.
fn conflicting_review_fixture() -> (Fixture, ChecksForge) {
    conflicting_review_fixture_with_policy("before-pr")
}

fn conflicting_review_fixture_with_policy(timing: &str) -> (Fixture, ChecksForge) {
    let mut f = held_completion_fixture_with_policy(DeliveryRefusal::CompletionConflict, timing);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );
    let forge = green_forge(&mut f);
    forge.set_conflicting(true);
    (f, forge)
}

/// Advance `main` with a change to the candidate's own file, so the
/// published candidate conflicts with the current base.
fn advance_base_conflicting(f: &Fixture) -> String {
    git(&f.repo, &["checkout", "-q", "main"]);
    std::fs::write(
        f.repo.join("source.txt"),
        "base changed after publication\n",
    )
    .unwrap();
    git(&f.repo, &["add", "source.txt"]);
    git(&f.repo, &["commit", "-qm", "conflicting base change"]);
    git(&f.repo, &["push", "-q", "origin", "main"]);
    git(&f.repo, &["rev-parse", "HEAD"])
}

fn refused_without_writes(f: &Fixture, expected: &str) {
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let (_, broker) = resident_recovery_cycle(f);
    let error = format!("{:?}", resident_resume_delivery(f, &broker).unwrap_err());
    assert!(error.contains(expected), "expected {expected:?}: {error}");
    assert_eq!(task::get_task(f.runtime.stored(), &f.task).unwrap(), task);
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
        history
    );
}

fn resident_resumes_conflicting_review_delivery_through_fresh_checks_and_review() {
    let (f, _forge) = conflicting_review_fixture();
    let current_base = advance_base_conflicting(&f);
    let (mandate, broker) = resident_recovery_cycle(&f);
    let admitted =
        resident_resume_delivery(&f, &broker).unwrap_or_else(|error| panic!("{error:?}"));
    let id = admitted["run_id"].as_str().unwrap();
    assert_eq!(admitted["retry_source_run_id"], f.source.run_id);
    assert_eq!(admitted["completion"], "review");
    let key = admitted["resident_action_key"].as_str().unwrap();
    assert!(
        key.starts_with(&format!("resident:{mandate}:")),
        "{admitted}"
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::InProgress
    );
    // The leaf is a fresh delivery: no auto-fix or completion authority
    // survives, and review admission is captured now under before-PR policy.
    let input = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), id)
        .unwrap()
        .input
        .unwrap();
    let reservation: SourceRepairAdmission =
        serde_json::from_value(input[SOURCE_REPAIR_KEY].clone()).unwrap();
    assert_eq!(reservation.request_key, key);
    assert_eq!(reservation.binding.head_sha, f.head);
    assert!(reservation.review.gates_pr());
    assert!(reservation.resident_repair_deadline().is_some());
    assert_eq!(input["completion"], "review");
    assert_eq!(input["auto_fix"], false);

    f.wait(id);
    f.start_actions(id);
    let setup = f.action("worktree_setup", json!({
        "job_run_id": id, "run_id": id, "task_ids": [f.task], "base": "main", "base_sync": "remote",
    }));
    assert_eq!(setup["base_sha"], current_base);
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let resumed = f.action(
        "candidate_resume",
        json!({
            "job_run_id": id, "task_ids": [f.task], "workspace_path": checkout,
            "base_sha": setup["base_sha"], "prior_job_run_id": f.source.run_id,
        }),
    );
    assert_eq!(resumed["implement"], true);
    assert_eq!(resumed["source_sha"], f.head);
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["prior_pull_request"], "17");
    assert_eq!(
        resumed["repair"]["failed_step_id"],
        "resident_source_repair"
    );
    assert_eq!(resumed["repair"]["trigger"], "conflict", "{resumed}");
    assert_eq!(
        resumed["repair"]["conflicting_paths"],
        json!(["source.txt"])
    );

    std::fs::write(
        checkout.join("source.txt"),
        "candidate reconciled with the changed base\n",
    )
    .unwrap();
    f.action(
        "git_commit",
        json!({
            "job_run_id": id, "scope": "all", "workspace_path": checkout,
            "base_sha": setup["base_sha"], "base_ref": setup["base_ref"],
        }),
    );
    let validated = f.action(
        "candidate_validate",
        json!({
            "job_run_id": id, "completed_task_ids": [f.task], "workspace_path": checkout,
            "base_sha": setup["base_sha"], "base_ref": setup["base_ref"],
        }),
    );
    assert_eq!(validated["decision"], "passed");
    assert_ne!(git(&checkout, &["rev-parse", "HEAD"]), f.head);
    f.assert_original();
}

fn resident_review_delivery_refusals_write_nothing() {
    // The pull request does not conflict: waiting or an ordinary resume
    // still owns it, so the resident cannot repair it.
    {
        let (f, forge) = conflicting_review_fixture();
        forge.set_conflicting(false);
        refused_without_writes(&f, "requires its pull request to conflict");
    }
    // The provider reports a head other than the one this run published.
    {
        let (f, _forge) = conflicting_review_fixture();
        let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
        answer["headRefOid"] = json!(f.base);
        std::fs::write(&f.answer, answer.to_string()).unwrap();
        refused_without_writes(&f, "provider PR identity changed");
    }
    // The forge's conflict answer describes another head.
    {
        let (f, forge) = conflicting_review_fixture();
        forge.set(&f.base, &[], &[], &["Check", "Test"]);
        refused_without_writes(&f, "not the recorded head");
    }
    // A security task stays the operator's.
    {
        let (f, _forge) = conflicting_review_fixture();
        task::update_task_as_human(
            f.runtime.run(),
            &f.task,
            TaskUpdateParams {
                tags: Some(vec!["security".into()]),
                ..Default::default()
            },
            "human:operator".into(),
        )
        .unwrap();
        refused_without_writes(&f, "a security task requires an operator");
    }
    // A task that already reserved a resident recovery is refused, even when
    // it is back in review with its pull request still conflicting.
    {
        let (f, _forge) = conflicting_review_fixture();
        let (_, broker) = resident_recovery_cycle(&f);
        resident_resume_delivery(&f, &broker).unwrap_or_else(|error| panic!("{error:?}"));
        orbit_core::test_support::EngineHost::new(f.runtime.run())
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Review),
                    ..Default::default()
                },
            )
            .unwrap();
        refused_without_writes(&f, "resident_recovery_limit");
    }
    // Other statuses are still refused before any observation.
    {
        let (f, _forge) = conflicting_review_fixture();
        orbit_core::test_support::EngineHost::new(f.runtime.run())
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap();
        refused_without_writes(&f, "resident recovery requires a blocked task");
    }
}

/// With `review.timing = off` the resident still reconciles the conflicting
/// review delivery: the reservation captures the workspace's own policy and
/// the leaf is a fresh review-completion delivery with no auto-fix authority.
fn resident_resumes_conflicting_review_delivery_when_review_timing_is_off() {
    let (f, _forge) = conflicting_review_fixture_with_policy("none");
    advance_base_conflicting(&f);
    let (_, broker) = resident_recovery_cycle(&f);
    let admitted =
        resident_resume_delivery(&f, &broker).unwrap_or_else(|error| panic!("{error:?}"));
    let id = admitted["run_id"].as_str().unwrap();
    assert_eq!(admitted["retry_source_run_id"], f.source.run_id);
    assert_eq!(admitted["completion"], "review");
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::InProgress
    );
    let input = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), id)
        .unwrap()
        .input
        .unwrap();
    let reservation: SourceRepairAdmission =
        serde_json::from_value(input[SOURCE_REPAIR_KEY].clone()).unwrap();
    assert_eq!(reservation.binding.head_sha, f.head);
    assert!(!reservation.review.gates_merge());
    assert!(reservation.resident_repair_deadline().is_some());
    assert_eq!(input["completion"], "review");
    assert_eq!(input["auto_fix"], false);
    f.wait(id);
}

/// The repair budget, the conflict observation and the blocked-task review
/// requirement still bind a resident under `review.timing = off`.
fn resident_review_delivery_refusals_hold_when_review_timing_is_off() {
    // A spent repair budget refuses with nothing written.
    {
        let (f, _forge) = conflicting_review_fixture_with_policy("none");
        spend_pr_auto_fix_budget(&f);
        refused_without_writes(&f, "pull request repair budget exhausted");
    }
    // A pull request that does not conflict is not reconciled.
    {
        let (f, forge) = conflicting_review_fixture_with_policy("none");
        forge.set_conflicting(false);
        refused_without_writes(&f, "requires its pull request to conflict");
    }
    // A blocked task has no conflict proof, so it still needs a review layer.
    {
        let (f, _forge) = conflicting_review_fixture_with_policy("none");
        block_fixture_task(&f);
        refused_without_writes(&f, "requires before-PR or before-landing review");
    }
}

crate::scenario_table!(
    review_conflict_source_repair,
    resident_resumes_conflicting_review_delivery_through_fresh_checks_and_review,
    resident_review_delivery_refusals_write_nothing,
    resident_resumes_conflicting_review_delivery_when_review_timing_is_off,
    resident_review_delivery_refusals_hold_when_review_timing_is_off,
);

//! Admission budgets across resumes, fresh delivery runs and dead runs, and
//! the re-review a completion rebase asks for.

use chrono::{Duration, Utc};
use orbit_automation::review::{combined_task_meaning_digest, task_meaning_digest};
use orbit_core::app::task;
use orbit_engine::DispatchError;
use orbit_engine::RunLifecycle;
use orbit_store::contract::{ReviewInvocationRecord, ReviewReserveRequest};
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::{
    JobRunState, ReviewAttemptState, ReviewBudget, ReviewReservation, ReviewVerdict,
    ReviewerInvocationEvent,
};
use serde_json::json;
use std::fs;

use super::review_support::lineage_key;
use super::review_support::{BEFORE_PR, gated_fixture, git};

fn each_candidate_gets_one_review_while_a_fresh_delivery_run_starts_over() {
    let gated = gated_fixture(BEFORE_PR);
    let first = gated.admit().expect("admit");
    gated.reviewer_ran(&gated.run_id, &first, 30);
    let runtime = &gated.fixture.runtime;
    runtime
        .stored()
        .sqlite_store()
        .expect("store")
        .write(|tx| {
            orbit_core::test_support::review_ledger::settle(
                tx,
                &runtime.base().workspace_id().expect("workspace"),
                &orbit_store::contract::ReviewSettlement {
                    lineage_key: first["lineage_key"].as_str().expect("lineage"),
                    attempt_id: first["attempt_id"].as_str().expect("attempt"),
                    verdict: ReviewVerdict::Accept,
                    now: Utc::now(),
                },
            )
        })
        .expect("settle with a verdict");

    let resumed = gated.resume(&gated.run_id);
    let error = gated
        .admit_in(&resumed)
        .expect_err("a resume of the same candidate gets no second review");
    assert!(
        matches!(
            error,
            DispatchError::DeliveryRefused {
                refusal: orbit_types::workflow::DeliveryRefusal::ReviewBudgetExhausted,
                ..
            }
        ),
        "{error}"
    );
    assert!(
        error.to_string().contains("review_candidate_reviewed"),
        "{error}"
    );

    let fresh = gated.fresh_run();
    let admission = gated
        .admit_in(&fresh)
        .expect("a re-admitted task's fresh delivery run has a usable budget");
    assert_eq!(admission["decision"], "admitted");
    assert_eq!(admission["attempt_index"], 1);
    assert_ne!(admission["lineage_key"], first["lineage_key"]);
}

fn a_run_that_dies_mid_review_releases_its_attempt_when_it_terminates() {
    let gated = gated_fixture(BEFORE_PR);
    let runtime = &gated.fixture.runtime;
    let started = Utc::now() - Duration::hours(4);
    gated.start(&gated.run_id, started);
    let task = task::get_task(runtime.stored(), &gated.task_id).expect("task");
    let combined = combined_task_meaning_digest(&[(
        task.id.to_string(),
        task_meaning_digest(&task).expect("digest"),
    )])
    .expect("combined");
    let workspace_id = runtime.base().workspace_id().expect("workspace");
    let lineage = lineage_key(
        &workspace_id,
        std::slice::from_ref(&gated.task_id),
        "main",
        &gated.run_id,
    );
    let candidate = SourceRevision {
        commit: gated.implementation_sha.clone(),
        tree: git(&gated.fixture.repo, &["rev-parse", "HEAD^{tree}"]),
    };
    let store = runtime.stored().sqlite_store().expect("store");
    let ReviewReservation::Reserved { attempt } = store
        .write(|tx| {
            orbit_core::test_support::review_ledger::reserve(
                tx,
                &workspace_id,
                &ReviewReserveRequest {
                    lineage_key: &lineage,
                    task_ids: std::slice::from_ref(&gated.task_id),
                    run_id: &gated.run_id,
                    task_meaning_digest: &combined,
                    candidate: &candidate,
                    budget: ReviewBudget::default(),
                    now: started,
                },
            )
        })
        .expect("reserve in the first run")
        .0
    else {
        panic!("reserve the first run's start");
    };
    // The reviewer started a minute in under the budget's thirty-minute bound; its process
    // died with the run, which was found dead and finalized hours later.
    store
        .write(|tx| {
            orbit_core::test_support::review_ledger::record_invocation(
                tx,
                &workspace_id,
                &ReviewInvocationRecord {
                    lineage_key: &lineage,
                    attempt_id: &attempt.attempt_id,
                    run_id: &gated.run_id,
                    event: ReviewerInvocationEvent::Started,
                    now: started + Duration::minutes(1),
                },
            )
        })
        .expect("record the reviewer start");
    RunLifecycle::finalize_job_run(
        &orbit_core::test_support::EngineHost::new(runtime),
        &gated.run_id,
        JobRunState::Interrupted,
        started + Duration::hours(3),
        None,
    )
    .expect("finalize the dead run");

    let ledger = store
        .read()
        .and_then(|snapshot| snapshot.review().ledger(&workspace_id, &lineage))
        .expect("read")
        .expect("ledger");
    assert!(
        ledger.open_attempt().is_none(),
        "terminating the run released its attempt without waiting for another admission"
    );
    let released = &ledger.attempts[0];
    assert_eq!(
        released.state,
        ReviewAttemptState::Settled {
            verdict: ReviewVerdict::Incomplete
        }
    );
    assert_eq!(
        released.elapsed_seconds,
        Some(1800),
        "a reviewer that never reported its end is charged up to its own bound, not the hours \
         before the run was found dead"
    );

    let fresh = gated.fresh_run();
    let admission = gated
        .admit_in(&fresh)
        .expect("the re-admitted task's fresh run has a usable budget");
    assert_eq!(admission["decision"], "admitted");
    assert_ne!(admission["lineage_key"], lineage.as_str());
}

fn a_re_review_applies_only_after_completion_recorded_a_rebase_and_pins_its_base() {
    let gated = gated_fixture(BEFORE_PR);
    let repo = &gated.fixture.repo;

    let review_only = gated.re_admit("review").expect("a review-only run");
    assert_eq!(review_only["applies"], false);
    assert_eq!(review_only["reason"], "re_review_not_required");

    let error = gated
        .re_admit("done")
        .expect_err("a completing run with no completion checkpoint fails closed");
    assert!(
        matches!(error, DispatchError::DeterministicActionFailed { .. }),
        "{error}"
    );

    gated.record_completion(json!({ "phase": "complete", "re_review_required": false }));
    let merged = gated.re_admit("done").expect("a completion that merged");
    assert_eq!(merged["applies"], false);
    assert_eq!(merged["reason"], "re_review_not_required");

    git(repo, &["checkout", "main"]);
    fs::write(repo.join("other.txt"), "the base moved\n").expect("advance base");
    git(repo, &["add", "other.txt"]);
    git(repo, &["commit", "-m", "chore: advance the base"]);
    let base_sha = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", &format!("orbit/{}", gated.task_id)]);
    git(repo, &["rebase", "main"]);
    let head_sha = git(repo, &["rev-parse", "HEAD"]);
    gated.record_completion(json!({
        "phase": "complete",
        "re_review_required": true,
        "rebased": { "head_sha": head_sha, "base_sha": base_sha },
    }));
    let admission = gated.re_admit("done").expect("re-review the rebased head");
    assert_eq!(admission["applies"], true);
    assert_eq!(admission["head_sha"], head_sha.as_str());
    assert_eq!(admission["base_sha"], base_sha.as_str());
}

fn reset_retires_an_exhausted_attempt_and_preserves_the_history_for_a_fresh_start() {
    use orbit_store::contract::{ReviewResetRequest, ReviewSettlement};
    let gated = gated_fixture(BEFORE_PR);
    let first = gated.admit().expect("admit the candidate's review");
    gated.reviewer_ran(&gated.run_id, &first, 8000);
    let runtime = &gated.fixture.runtime;
    let workspace = runtime.base().workspace_id().unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    let lineage = first["lineage_key"].as_str().unwrap();
    let attempt = first["attempt_id"].as_str().unwrap();
    let preflight_input = json!({
        "job_run_id": gated.run_id,
        "completed_task_ids": gated.bundle,
        "workspace_path": gated.fixture.repo,
        "base": "main", "preflight": true,
    });
    let preflight =
        || super::review_support::review_gate_admit(runtime, "review_gate_admit", &preflight_input);
    let error = preflight().expect_err("exhaustion refuses before implementation");
    assert!(
        matches!(
            error,
            DispatchError::DeliveryRefused {
                refusal: orbit_types::workflow::DeliveryRefusal::ReviewBudgetExhausted,
                ..
            }
        ),
        "{error}"
    );
    assert!(
        error.to_string().contains("orbit task review-reset"),
        "{error}"
    );
    let reset = store
        .write(|tx| {
            orbit_core::test_support::review_ledger::review_reset(
                tx,
                &workspace,
                &ReviewResetRequest {
                    lineage_key: lineage,
                    task_id: &gated.task_id,
                    reason: "Repair obsolete timeout accounting",
                    actor: "human:operator",
                    budget: None,
                    now: Utc::now(),
                },
            )
        })
        .expect("reset with the open attempt still present");
    assert_eq!(reset.attempts.len(), 1);
    assert!(reset.open_attempt().is_none());
    assert_eq!(reset.consumed_seconds, 0);
    assert_eq!(reset.decisions[0].previous_consumption.seconds, 8000);
    assert_eq!(
        reset.decisions[0].reason,
        "Repair obsolete timeout accounting"
    );
    assert_eq!(reset.decisions[0].actor, "human:operator");
    let historical = reset.as_of(attempt).unwrap();
    assert_eq!(historical.consumed().seconds, 8000);
    assert!(historical.decisions.is_empty());
    assert!(
        store
            .write(|tx| orbit_core::test_support::review_ledger::settle(
                tx,
                &workspace,
                &ReviewSettlement {
                    lineage_key: lineage,
                    attempt_id: attempt,
                    verdict: ReviewVerdict::Accept,
                    now: Utc::now(),
                }
            ))
            .is_err(),
        "late settlement cannot resurrect the retired attempt"
    );
    assert_eq!(preflight().unwrap()["decision"], "preflight_passed");
    assert_eq!(
        store
            .read()
            .and_then(|snapshot| snapshot.review().ledger(&workspace, lineage))
            .unwrap()
            .unwrap(),
        reset,
        "preflight reserves no attempt"
    );
    let next = gated.admit().expect("the reset permits another admission");
    assert_eq!(next["attempt_index"], 2);
    assert_ne!(next["attempt_id"], first["attempt_id"]);
    let ledger = gated.ledger(&next);
    assert_eq!(ledger.attempts.len(), 2);
    assert_eq!(ledger.decisions, reset.decisions);
    assert_eq!(
        ledger.remaining_at(Utc::now()).seconds,
        30 * 60,
        "the reset candidate's review starts over with its full minutes"
    );
    assert_eq!(ledger.as_of(attempt).unwrap().consumed().seconds, 8000);
}

/// [ORB-13992] `review.minutes` is the wall-clock limit for one candidate's
/// review: each reviewer invocation is bounded by what the review has left,
/// an unfinished review continues on resume, and once the minutes are spent
/// no reviewer is started again for that candidate.
fn review_minutes_bound_each_reviewer_and_refuse_a_retry_once_spent() {
    let gated = gated_fixture(&format!("{BEFORE_PR}minutes = 1\n"));
    let runtime = &gated.fixture.runtime;
    let invoke = |run_id: &str, admission: &serde_json::Value, event| {
        super::review_support::record_reviewer_invocation(
            runtime,
            &orbit_engine::ReviewerInvocationRequest {
                run_id: run_id.to_string(),
                lineage_key: admission["lineage_key"].as_str().expect("lineage").into(),
                attempt_id: admission["attempt_id"].as_str().expect("attempt").into(),
                event,
            },
        )
        .expect("record reviewer invocation")
    };

    let first = gated.admit().expect("admit");
    assert_eq!(
        invoke(&gated.run_id, &first, ReviewerInvocationEvent::Started),
        Some(60),
        "the invocation may run for all of the remaining minutes"
    );
    invoke(
        &gated.run_id,
        &first,
        ReviewerInvocationEvent::Finished {
            runtime_seconds: 45,
        },
    );
    gated.release(&gated.run_id, &first);

    let resumed = gated.resume(&gated.run_id);
    let retry = gated
        .admit_in(&resumed)
        .expect("an unfinished review continues while minutes remain");
    assert_eq!(retry["remaining"]["seconds"], 15);
    assert_eq!(
        invoke(&resumed, &retry, ReviewerInvocationEvent::Started),
        Some(15),
        "the manifest advertised the deadline the reviewer is given"
    );
    invoke(
        &resumed,
        &retry,
        ReviewerInvocationEvent::Finished {
            runtime_seconds: 15,
        },
    );
    gated.release(&resumed, &retry);

    let error = gated
        .admit_in(&gated.resume(&resumed))
        .expect_err("the candidate's minutes are spent");
    assert!(
        error.to_string().contains("review_minutes_exhausted"),
        "{error}"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    each_candidate_gets_one_review_while_a_fresh_delivery_run_starts_over_scenarios,
    each_candidate_gets_one_review_while_a_fresh_delivery_run_starts_over,
    a_run_that_dies_mid_review_releases_its_attempt_when_it_terminates,
    a_re_review_applies_only_after_completion_recorded_a_rebase_and_pins_its_base,
    reset_retires_an_exhausted_attempt_and_preserves_the_history_for_a_fresh_start,
    review_minutes_bound_each_reviewer_and_refuse_a_retry_once_spent
);

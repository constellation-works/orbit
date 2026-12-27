//! A leaf whose bind the owner refused, and what its settlement then ends:
//! the second send without a run, and the claims it must leave alone.

use orbit_core::test_support::pending_pull_settlements;

use super::*;

/// What one settlement of `leaf`'s claim left: the run ids its deliveries
/// named, in order, with the claim ended and nothing pending on either side.
#[track_caller]
fn settled_runs(pair: &Pair, leaf: &str) -> Vec<Option<String>> {
    assert_eq!(pair.only_owner_claim()["claim"]["phase"], "failed");
    let pending = pending_pull_settlements(pair.follower.stored()).unwrap();
    assert_eq!(pending.count, 0, "nothing left to deliver");
    assert_eq!(pair.run_state(leaf), JobRunState::Failed);
    pair.wire
        .calls("orbit.drain.claim.settle")
        .iter()
        .map(|call| call["run_id"].as_str().map(str::to_string))
        .collect()
}

/// A leaf whose bind the owner refused without recording it is ended all the
/// same: the owner refuses the settlement naming a run it never bound, and the
/// same delivery sends it again without one.
fn a_refused_bind_the_owner_never_recorded_still_ends_the_claim() {
    let pair = Pair::new(1);
    let drain = pair.start_drain();

    pair.wire.refuse_next_bind();
    let refused = pair.pass(&drain);
    assert!(error_of(&refused).contains("pending commit"), "{refused}");

    let leaf = pair.leaf_runs().pop().expect("leaf");
    assert_eq!(settled_runs(&pair, &leaf), [Some(leaf.clone()), None]);
    assert!(pair.only_owner_claim()["bound_run"].is_null());
}

/// The owner recorded the bind, its answer was lost and the retry is refused:
/// the claim is bound to this leaf, so the settlement naming it ends the claim.
fn a_refused_bind_retry_after_a_lost_bind_answer_still_ends_the_claim() {
    let pair = Pair::new(1);
    let drain = pair.start_drain();
    let leaf = pair.queued_leaf(&drain, 1);

    pair.wire.refuse_next_bind();
    let refused = pair.pass(&drain);
    assert!(error_of(&refused).contains("pending commit"), "{refused}");

    assert_eq!(settled_runs(&pair, &leaf), [Some(leaf.clone())]);
    assert_eq!(
        pair.only_owner_claim()["bound_run"]["run_id"],
        leaf.as_str()
    );
}

/// The answer to the delivery without a run is lost after the owner applied
/// it: the recorded settlement is delivered again and the record still closes.
fn a_lost_answer_to_an_unbound_settlement_still_closes_the_record() {
    let pair = Pair::new(1);
    let drain = pair.start_drain();

    pair.wire.refuse_next_bind();
    pair.wire.lose_next_reply("orbit.drain.claim.settle");
    let lost = pair.pass(&drain);
    assert!(error_of(&lost).contains("dropped"), "{lost}");
    assert_eq!(pair.only_owner_claim()["claim"]["phase"], "failed");

    let redelivered = pair.pass(&drain);
    let leaf = pair.leaf_runs().first().cloned().expect("leaf");
    let pending = pending_pull_settlements(pair.follower.stored()).unwrap();
    assert_eq!(pending.count, 0, "{redelivered}");
    assert_eq!(pair.run_state(&leaf), JobRunState::Failed);
}

/// A cancelled drain releases a queued leaf whose bind never reached the owner
/// and is refused on the retry: the release ends the unbound claim too.
fn a_release_after_a_refused_bind_returns_the_task_to_backlog() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let task = pair.tasks[0].clone();

    *pair.wire.fail_next_bind.lock().unwrap() = Some(OrbitError::UnreachableDestination(
        "ssh: connection reset".into(),
    ));
    pair.pass(&drain);
    let leaf = pair.leaf_runs().pop().expect("leaf");
    assert!(pair.only_owner_claim()["bound_run"].is_null());

    pair.wire.refuse_next_bind();
    orbit_core::app::run::cancel_job_run_with_options(
        &pair.follower,
        &drain,
        "operator",
        "cli",
        Some("host maintenance"),
        false,
    )
    .expect("cancel");
    pair.pass(&drain);

    assert_eq!(pair.owner_status(&task), "backlog");
    assert_eq!(pair.run_state(&leaf), JobRunState::Cancelled);
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        0
    );
    let runs: Vec<_> = pair
        .wire
        .calls("orbit.drain.claim.settle")
        .iter()
        .map(|call| call["run_id"].as_str().map(str::to_string))
        .collect();
    assert_eq!(runs, [Some(leaf), None]);
}

/// A leaf that started is bound, so its settlement is sent once, as it names
/// its run, whatever the owner answers.
fn a_started_leaf_refused_as_stale_is_not_sent_without_its_run() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let claim = pair.owner_claim_for_leaf(&leaf);
    orbit_core::app::review::recover_claim_as_operator(
        &pair.wire.owner,
        claim["claim"]["claim_id"].as_str().unwrap(),
        "running",
        orbit_types::task::TaskStatus::Blocked,
        "operator",
        "The operator took the task back",
        ("operator-recover", "recover-started-leaf"),
    )
    .unwrap();
    pair.leaf_fails_with(&leaf, "the step failed");

    let settled = pair.pass(&drain);
    let closed = orbit_core::unit::distributed::pull_leaf_claim(pair.follower.stored(), &leaf)
        .unwrap()
        .expect("claimed leaf");
    assert!(
        closed
            .refusal
            .as_deref()
            .is_some_and(|reason| reason.contains("stale_claim")),
        "{closed:?} {settled}"
    );
    let calls = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0]["run_id"], leaf.as_str());
}

crate::scenario_table!(
    refused_bind_scenarios,
    a_refused_bind_the_owner_never_recorded_still_ends_the_claim,
    a_refused_bind_retry_after_a_lost_bind_answer_still_ends_the_claim,
    a_lost_answer_to_an_unbound_settlement_still_closes_the_record,
    a_release_after_a_refused_bind_returns_the_task_to_backlog,
    a_started_leaf_refused_as_stale_is_not_sent_without_its_run,
);

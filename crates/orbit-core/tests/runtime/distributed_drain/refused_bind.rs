//! A leaf whose bind the owner refused, and what its settlement then ends:
//! the second send without a run, and the claims it must leave alone.

use orbit_core::test_support::pending_pull_settlements;
use orbit_store::contract::{ClaimAttribution, ExecutionClaimPhase};

use super::*;

/// Wraps a fixture [`Wire`] so `mutation_mismatch` crosses the transport as
/// the structured `RemoteTool` error the SSH owner route emits: the owner's
/// refusal untouched in `payload`, its machine id before the display message.
struct RemoteMismatchWire(Arc<Wire>);

impl DrainOwnerTransport for RemoteMismatchWire {
    fn call(&self, selector: &str, name: &str, input: Value) -> Result<Value, OrbitError> {
        match self.0.call(selector, name, input) {
            Err(OrbitError::InvalidInput(message)) if message == "mutation_mismatch" => {
                let refusal = format!("invalid input: {message}");
                Err(OrbitError::RemoteTool {
                    code: orbit_common::RemoteToolCode::InvalidInput,
                    message: format!("{OWNER}: {refusal}"),
                    payload: json!({
                        "code": "invalid_input",
                        "message": refusal,
                    }),
                })
            }
            other => other,
        }
    }

    fn show_task(&self, selector: &str, input: Value) -> Result<Value, OrbitError> {
        self.0.show_task(selector, input)
    }

    fn task_prefix_host(&self, prefix: &str) -> Result<Option<String>, OrbitError> {
        self.0.task_prefix_host(prefix)
    }

    fn show_task_by_id(&self, input: Value) -> Result<Value, OrbitError> {
        self.0.show_task_by_id(input)
    }

    fn worker_coordinator(&self) -> Arc<dyn OwnerCoordinator> {
        self.0.worker_coordinator()
    }
}

/// A one-task pair whose follower reads the owner's refusals as it would over
/// the SSH route.
fn remote_pair() -> Pair {
    let mut pair = Pair::new(1);
    pair.follower = orbit_core::runtime::with_drain_owner_transport(
        pair.follower,
        Arc::new(RemoteMismatchWire(pair.wire.clone())),
    );
    pair
}

fn follower_session() -> ToolSessionContext {
    ToolSessionContext {
        caller_machine_id: Some(FOLLOWER.into()),
        process_machine_id: Some(OWNER.into()),
        transport: Some(McpTransport::SshMcp),
        effective_capabilities: BTreeSet::from([McpCapability::Agent]),
        ..ToolSessionContext::default()
    }
}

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
/// it: the recorded settlement is delivered again, replays the committed
/// unbound receipt cleanly, and closes the record without refusal.
fn a_lost_answer_to_an_unbound_settlement_still_closes_the_record() {
    let pair = remote_pair();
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
    let record = pair.admission(&leaf);
    assert_eq!(record.phase, LocalPullPhase::Settled, "{record:?}");
    assert!(record.refusal.is_none(), "{record:?}");
    assert_eq!(
        record.settlement_phase,
        Some(ExecutionClaimPhase::Failed),
        "{record:?}"
    );
    let runs: Vec<_> = pair
        .wire
        .calls("orbit.drain.claim.settle")
        .iter()
        .map(|call| call["run_id"].as_str().map(str::to_string))
        .collect();
    assert_eq!(runs, [Some(leaf.clone()), None, Some(leaf), None]);
}

/// The answer to an unbound release after a refused bind is lost after the
/// owner revoked the claim: redelivery replays the unbound release receipt
/// cleanly and closes the record without refusal.
fn a_lost_answer_to_an_unbound_release_still_closes_the_record() {
    let pair = remote_pair();
    let drain = pair.run_drain();
    let task = pair.tasks[0].clone();

    *pair.wire.fail_next_bind.lock().unwrap() = Some(OrbitError::UnreachableDestination(
        "ssh: connection reset".into(),
    ));
    pair.pass(&drain);
    let leaf = pair.leaf_runs().pop().expect("leaf");
    assert!(pair.only_owner_claim()["bound_run"].is_null());

    pair.wire.refuse_next_bind();
    pair.wire.lose_next_reply("orbit.drain.claim.settle");
    orbit_core::app::run::cancel_job_run_with_options(
        &pair.follower,
        &drain,
        "operator",
        "cli",
        Some("host maintenance"),
        false,
    )
    .expect("cancel");
    let settled = pair.pass(&drain);
    assert_eq!(pair.only_owner_claim()["claim"]["phase"], "revoked");
    assert_eq!(pair.owner_status(&task), "backlog");
    let pending = pending_pull_settlements(pair.follower.stored()).unwrap();
    assert_eq!(pending.count, 0, "{settled}");
    assert_eq!(pair.run_state(&leaf), JobRunState::Cancelled);
    let record = pair.admission(&leaf);
    assert_eq!(record.phase, LocalPullPhase::Settled, "{record:?}");
    assert!(record.refusal.is_none(), "{record:?}");
    assert_eq!(
        record.settlement_phase,
        Some(ExecutionClaimPhase::Revoked),
        "{record:?}"
    );
    let runs: Vec<_> = pair
        .wire
        .calls("orbit.drain.claim.settle")
        .iter()
        .map(|call| call["run_id"].as_str().map(str::to_string))
        .collect();
    assert_eq!(runs, [Some(leaf.clone()), None, Some(leaf), None]);
}

/// A genuine payload mismatch against an already-committed unbound receipt
/// remains refused even after retrying without a run.
fn a_payload_mismatch_after_an_unbound_settlement_remains_refused() {
    let pair = remote_pair();
    let drain = pair.start_drain();

    *pair.wire.fail_next_bind.lock().unwrap() = Some(OrbitError::UnreachableDestination(
        "ssh: connection reset".into(),
    ));
    pair.pass(&drain);
    let leaf = pair.leaf_runs().pop().expect("leaf");
    let claim_id = pair.only_owner_claim()["claim"]["claim_id"]
        .as_str()
        .unwrap()
        .to_string();
    orbit_core::unit::distributed::serve_claim_settle(
        &pair.wire.owner,
        &follower_session(),
        &claim_id,
        None,
        ClaimMutation::Fail(ClaimEvidence {
            summary: Some("different recorded outcome".into()),
            ..Default::default()
        }),
        ClaimAttribution::default(),
    )
    .unwrap();

    pair.wire.refuse_next_bind();
    pair.pass(&drain);
    let closed = orbit_core::unit::distributed::pull_leaf_claim(pair.follower.stored(), &leaf)
        .unwrap()
        .expect("claimed leaf");
    assert!(
        closed
            .refusal
            .as_deref()
            .is_some_and(|reason| reason.contains("mutation_mismatch")),
        "{closed:?}"
    );
    let record = pair.admission(&leaf);
    assert!(record.settlement_phase.is_none(), "{record:?}");
    let runs: Vec<_> = pair
        .wire
        .calls("orbit.drain.claim.settle")
        .iter()
        .map(|call| call["run_id"].as_str().map(str::to_string))
        .collect();
    assert_eq!(runs, [Some(leaf), None]);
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

/// A started leaf whose replay mismatches the committed owner receipt is sent
/// once, as it names its run, and stays refused.
fn a_started_leaf_mutation_mismatch_is_not_sent_without_its_run() {
    let pair = remote_pair();
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let claim_id = pair.owner_claim_for_leaf(&leaf)["claim"]["claim_id"]
        .as_str()
        .unwrap()
        .to_string();
    orbit_core::unit::distributed::serve_claim_settle(
        &pair.wire.owner,
        &follower_session(),
        &claim_id,
        Some(&leaf),
        ClaimMutation::Fail(ClaimEvidence {
            summary: Some("different recorded outcome".into()),
            ..Default::default()
        }),
        ClaimAttribution::default(),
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
            .is_some_and(|reason| reason.contains("mutation_mismatch")),
        "{closed:?} {settled}"
    );
    let record = pair.admission(&leaf);
    assert!(record.settlement_phase.is_none(), "{record:?}");
    let calls = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0]["run_id"], leaf.as_str());
}

crate::scenario_table!(
    refused_bind_scenarios,
    a_refused_bind_the_owner_never_recorded_still_ends_the_claim,
    a_refused_bind_retry_after_a_lost_bind_answer_still_ends_the_claim,
    a_lost_answer_to_an_unbound_settlement_still_closes_the_record,
    a_lost_answer_to_an_unbound_release_still_closes_the_record,
    a_payload_mismatch_after_an_unbound_settlement_remains_refused,
    a_release_after_a_refused_bind_returns_the_task_to_backlog,
    a_started_leaf_refused_as_stale_is_not_sent_without_its_run,
    a_started_leaf_mutation_mismatch_is_not_sent_without_its_run,
);

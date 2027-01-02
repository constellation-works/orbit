//! A resident cycle holding `recover` recovers a claim only once the owner
//! can show it abandoned: its reservation expired and the claiming host
//! reports no live run. Before expiry it is refused as before. The cycle's
//! grant, ledger and the recovery itself are covered in the resident cycle
//! tests.

use orbit_core::app::review::{
    ClaimingHostRun, ObservedClaim, abandoned_claim_evidence, current_claim,
    recover_claim_as_operator,
};
use orbit_core::app::task;
use orbit_store::contract::{ClaimWorkerUpdate, LeafObservation, RUN_OBSERVATION_TTL_MINUTES};

use super::*;

fn evidence(
    owner: &Run,
    claim_id: &str,
    now: chrono::DateTime<Utc>,
) -> Result<&'static str, OrbitError> {
    let claim = current_claim(task::resolve_execution_claims(owner.stored())?, claim_id)?;
    let host = ClaimingHostRun::of(
        &claim,
        owner.stored().automation_machine_identity(),
        |run_id| owner.stored().stores().jobs().get_job_run(run_id),
    )?;
    abandoned_claim_evidence(&claim, host, now)
}

/// Past the reservation's four-hour window.
fn after_reservation() -> chrono::DateTime<Utc> {
    Utc::now() + chrono::Duration::hours(5)
}

fn claim_id(pair: &Pair, leaf: &str) -> String {
    pair.owner_claim_for_leaf(leaf)["claim"]["claim_id"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn an_expired_cross_host_claim_is_abandoned_and_a_reserved_one_is_live() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let claim = claim_id(&pair, &leaf);
    let owner = &pair.wire.owner;

    let error = evidence(owner, &claim, Utc::now())
        .expect_err("the reservation is current")
        .to_string();
    assert!(error.contains("resident_claim_live"), "{error}");
    assert_eq!(
        evidence(owner, &claim, after_reservation()).unwrap(),
        "claiming_host_unreachable"
    );
    let error = evidence(owner, "claim-not-current", after_reservation())
        .expect_err("no such claim")
        .to_string();
    assert!(error.contains("stale_claim"), "{error}");
    assert_eq!(pair.owner_claim(&claim)["claim"]["phase"], "running");
}

/// A follower's report records no claim event, so it is evidence of life on
/// its own, and only until it ages out.
#[test]
fn a_fresh_remote_leaf_report_keeps_an_expired_claim_until_it_ages_out() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let claim = claim_id(&pair, &leaf);
    let owner = &pair.wire.owner;
    let reported = after_reservation();
    owner
        .stored()
        .stores()
        .tasks()
        .record_leaf_observation(
            &claim,
            &LeafObservation {
                machine_id: FOLLOWER.into(),
                run_id: leaf,
                received_at: reported,
                memory_stalled_since: None,
            },
        )
        .unwrap();

    let ttl = chrono::Duration::minutes(RUN_OBSERVATION_TTL_MINUTES);
    let error = evidence(owner, &claim, reported + ttl - chrono::Duration::seconds(1))
        .expect_err("the report still speaks for the run")
        .to_string();
    assert!(error.contains("resident_claim_live"), "{error}");
    assert_eq!(
        evidence(owner, &claim, reported + ttl).unwrap(),
        "claiming_host_unreachable"
    );
}

#[test]
fn a_local_claim_whose_bound_run_is_gone_is_abandoned_after_expiry() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let claim = claim_id(&pair, &leaf);
    let executor = pair.owner_claim(&claim)["claim"]["executed_on"]["machine_id"]
        .as_str()
        .unwrap()
        .to_string();
    // The owner's view as the claiming host: its job store holds no such run.
    let owner = orbit_core::runtime::with_automation_machine_identity(
        pair.wire.owner.clone(),
        Some(executor),
    );

    assert_eq!(
        evidence(&owner, &claim, after_reservation()).unwrap(),
        "bound_run_absent"
    );
}

fn recover_inspected(
    owner: &Run,
    inspected: &orbit_store::contract::ClaimInspection,
    key: &str,
) -> Result<Value, OrbitError> {
    recover_claim_as_operator(
        owner,
        &inspected.claim.claim_id,
        ObservedClaim::inspected("running", inspected),
        orbit_types::task::TaskStatus::Blocked,
        "resident",
        "resident cycle: the claim looked abandoned",
        ("resident-recover", key),
    )
}

/// The liveness verdict holds for the snapshot it was drawn from: a remote
/// leaf's update committed after the inspection leaves the phase running but
/// is evidence of life, so the recovery of that snapshot is refused and the
/// claim stays active. A recovery of a fresh snapshot proceeds, and an
/// identical request replays its recorded recovery from the stale snapshot.
#[test]
fn an_update_after_the_inspection_keeps_the_claim_and_a_replay_still_recovers() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let claim_id = claim_id(&pair, &leaf);
    let owner = &pair.wire.owner;
    let inspected = current_claim(
        task::resolve_execution_claims(owner.stored()).unwrap(),
        &claim_id,
    )
    .unwrap();
    assert_eq!(
        evidence(owner, &claim_id, after_reservation()).unwrap(),
        "claiming_host_unreachable"
    );

    let worker = ClaimInvocation::trusted_worker(
        task.clone(),
        claim_id.clone(),
        FOLLOWER.into(),
        Some(ClaimRun {
            machine_id: FOLLOWER.into(),
            run_id: leaf.clone(),
        }),
    );
    task::mutate_execution_claim(
        owner.host(),
        Some(&worker),
        "post-inspection-update",
        &ClaimMutation::Update(ClaimWorkerUpdate {
            evidence: ClaimEvidence {
                comment: Some("The leaf is still working.".into()),
                ..Default::default()
            },
            ..Default::default()
        }),
    )
    .expect("the bound worker's update commits");
    assert_eq!(pair.owner_claim(&claim_id)["claim"]["phase"], "running");

    let error = recover_inspected(owner, &inspected, "stale-snapshot")
        .expect_err("the update after the inspection is evidence of life")
        .to_string();
    assert!(error.contains("stale_claim"), "{error}");
    assert_eq!(
        pair.owner_claim(&claim_id)["claim"]["phase"],
        "running",
        "the claim stays active"
    );

    let fresh = current_claim(
        task::resolve_execution_claims(owner.stored()).unwrap(),
        &claim_id,
    )
    .unwrap();
    let recovered = recover_inspected(owner, &fresh, "fresh-snapshot").unwrap();
    assert_eq!(recovered["phase"], "revoked", "{recovered}");
    let replayed = recover_inspected(owner, &fresh, "fresh-snapshot")
        .expect("an identical request replays its receipt");
    assert_eq!(replayed, recovered);
}

/// A fresh leaf observation committed after inspection touches only the
/// separate observation row (leaving `claim.phase` and `state.updated_at`
/// unchanged). Resident recovery must recheck that row at commit and reject
/// the stale snapshot while preserving expired-observation recovery, receipt
/// replay, and direct operator recovery.
#[test]
fn a_newly_committed_fresh_leaf_observation_invalidates_an_inspected_resident_snapshot() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let cid = claim_id(&pair, &leaf);
    let owner = &pair.wire.owner;

    let inspected = current_claim(
        task::resolve_execution_claims(owner.stored()).unwrap(),
        &cid,
    )
    .unwrap();
    assert!(inspected.leaf_observation.is_none());
    let updated_before = inspected.updated_at.clone();

    // Follower commits a fresh leaf observation between inspection and commit.
    owner
        .stored()
        .stores()
        .tasks()
        .record_leaf_observation(
            &cid,
            &LeafObservation {
                machine_id: FOLLOWER.into(),
                run_id: leaf.clone(),
                received_at: Utc::now(),
                memory_stalled_since: None,
            },
        )
        .unwrap();
    let observed_after = current_claim(
        task::resolve_execution_claims(owner.stored()).unwrap(),
        &cid,
    )
    .unwrap();
    assert_eq!(
        observed_after.updated_at, updated_before,
        "leaf observation leaves claim updated_at unchanged"
    );

    // The pre-observation snapshot is invalidated at commit.
    let stale_err = recover_inspected(owner, &inspected, "stale-before-leaf-obs")
        .expect_err("newly committed fresh leaf observation invalidates snapshot")
        .to_string();
    assert!(stale_err.contains("stale_claim"), "{stale_err}");
    assert_eq!(pair.owner_claim(&cid)["claim"]["phase"], "running");

    // Re-inspecting while the leaf observation is still fresh still blocks
    // snapshot-pinned resident recovery.
    let live_err = recover_inspected(owner, &observed_after, "fresh-but-still-live-obs")
        .expect_err("fresh leaf observation keeps claim alive at resident commit")
        .to_string();
    assert!(live_err.contains("stale_claim"), "{live_err}");
    assert_eq!(pair.owner_claim(&cid)["claim"]["phase"], "running");

    // Once the leaf observation is expired and re-inspected, resident recovery
    // proceeds and an identical request replays its receipt.
    let expired_at = Utc::now() - chrono::Duration::minutes(RUN_OBSERVATION_TTL_MINUTES + 1);
    owner
        .stored()
        .stores()
        .tasks()
        .record_leaf_observation(
            &cid,
            &LeafObservation {
                machine_id: FOLLOWER.into(),
                run_id: leaf.clone(),
                received_at: expired_at,
                memory_stalled_since: None,
            },
        )
        .unwrap();
    let still_stale_err = recover_inspected(owner, &inspected, "stale-after-expired-obs")
        .expect_err("snapshot predating the observation row still fails")
        .to_string();
    assert!(still_stale_err.contains("stale_claim"), "{still_stale_err}");

    let after_expiry = current_claim(
        task::resolve_execution_claims(owner.stored()).unwrap(),
        &cid,
    )
    .unwrap();
    let recovered = recover_inspected(owner, &after_expiry, "expired-snapshot")
        .expect("expired observation permits resident recovery");
    assert_eq!(recovered["phase"], "revoked", "{recovered}");
    let replayed = recover_inspected(owner, &after_expiry, "expired-snapshot")
        .expect("identical request replays recorded receipt");
    assert_eq!(replayed, recovered);

    // Direct operator recovery (bare expected_phase, not snapshot-pinned)
    // still recovers even when a fresh leaf observation is present.
    let pair2 = Pair::new(1);
    let drain2 = pair2.run_drain();
    let leaf2 = pair2.running_leaf(&drain2, 1);
    let claim_id2 = claim_id(&pair2, &leaf2);
    let owner2 = &pair2.wire.owner;
    owner2
        .stored()
        .stores()
        .tasks()
        .record_leaf_observation(
            &claim_id2,
            &LeafObservation {
                machine_id: FOLLOWER.into(),
                run_id: leaf2,
                received_at: Utc::now(),
                memory_stalled_since: None,
            },
        )
        .unwrap();
    let operator_recovered = recover_claim_as_operator(
        owner2,
        &claim_id2,
        "running",
        orbit_types::task::TaskStatus::Blocked,
        "operator",
        "operator override despite fresh leaf observation",
        ("operator-recover", "direct-op"),
    )
    .expect("direct operator recovery is unaffected by leaf observation");
    assert_eq!(
        operator_recovered["phase"], "revoked",
        "{operator_recovered}"
    );
}

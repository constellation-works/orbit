//! A resident cycle holding `recover` recovers a claim only once the owner
//! can show it abandoned: its reservation expired and the claiming host
//! reports no live run. Before expiry it is refused as before. The cycle's
//! grant, ledger and the recovery itself are covered in the resident cycle
//! tests.

use orbit_core::app::review::{ClaimingHostRun, abandoned_claim_evidence, current_claim};

use super::*;

fn evidence(
    owner: &OrbitRuntime,
    claim_id: &str,
    now: chrono::DateTime<Utc>,
) -> Result<&'static str, OrbitError> {
    let claim = current_claim(owner.resolve_execution_claims()?, claim_id)?;
    let host = ClaimingHostRun::of(&claim, owner.automation_machine_identity(), |run_id| {
        owner.stores().jobs().get_job_run(run_id)
    })?;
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
    let owner = pair
        .wire
        .owner
        .clone()
        .with_automation_machine_identity(Some(executor));

    assert_eq!(
        evidence(&owner, &claim, after_reservation()).unwrap(),
        "bound_run_absent"
    );
}

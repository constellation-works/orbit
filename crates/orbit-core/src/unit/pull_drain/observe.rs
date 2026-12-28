//! A follower's report of a live claimed leaf to its owner.
//!
//! The owner holds no run row for a leaf on another machine. Without this it
//! cannot tell a leaf stalled on memory, or one that outlived its claim's
//! reservation, from a dead one. The clock sweep sends the report because it
//! runs outside the leaf's own throttled scope.

use chrono::{DateTime, TimeDelta, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{LEAF_REPORT_INTERVAL_MINUTES, LocalPullAdmission, LocalPullPhase};
use serde_json::json;
use std::collections::BTreeSet;

use crate::app::run::{RunOwnerLiveness, run_owner_liveness};
use crate::runtime::Run;
use crate::unit::distributed::is_owner_transport_failure;

const CLAIM_OBSERVE_TOOL: &str = "orbit.drain.claim.observe";

/// Tell each owner about the claimed leaves running here that it could
/// misjudge: one stalled on its memory limit, one it was last told is stalled,
/// and one whose reservation has run out or is about to. Each is repeated every
/// [`LEAF_REPORT_INTERVAL_MINUTES`] while that holds. Best-effort: a failure,
/// including an owner that predates the operation, is retried after the same
/// interval and changes nothing here.
pub fn report_live_claimed_leaves(rt: &Run, now: DateTime<Utc>) {
    let records = match rt
        .stored()
        .stores()
        .jobs()
        .unsettled_local_pull_admissions()
    {
        Ok(records) => records,
        Err(error) => {
            tracing::debug!(target: "orbit.core.pull", %error, "pull admissions unreadable");
            return;
        }
    };
    // One unreachable owner costs one timeout per pass, not one per leaf.
    let mut unreachable = BTreeSet::new();
    for record in records {
        let selector = &record.destination.selector;
        if unreachable.contains(selector) {
            continue;
        }
        if let Err(error) = report_leaf(rt, &record, now) {
            if is_owner_transport_failure(&error) {
                unreachable.insert(selector.clone());
            }
            tracing::debug!(
                target: "orbit.core.pull",
                owner = %selector,
                leaf = record.leaf_run_id.as_deref().unwrap_or("-"),
                %error,
                "live leaf not reported to its owner; a later pass retries",
            );
        }
    }
}

fn report_leaf(
    rt: &Run,
    record: &LocalPullAdmission,
    now: DateTime<Utc>,
) -> Result<(), OrbitError> {
    let (Some(run_id), Some(claim), Some(transport)) = (
        record.leaf_run_id.as_deref(),
        record
            .receipt
            .as_ref()
            .and_then(|receipt| receipt.claim.as_ref()),
        rt.drain_owner_transport(),
    ) else {
        return Ok(());
    };
    if !matches!(
        record.phase,
        LocalPullPhase::Launching | LocalPullPhase::Launched
    ) {
        return Ok(());
    }
    let interval = TimeDelta::minutes(LEAF_REPORT_INTERVAL_MINUTES);
    let stores = rt.stored().stores();
    let store = stores.host_store();
    let workspace_id = stores.jobs().workspace_id();
    let pressure = store
        .read()?
        .run_memory_pressure()
        .get(workspace_id, run_id)?
        .unwrap_or_default();
    if pressure
        .report_attempted_at
        .is_some_and(|attempted| (TimeDelta::zero()..interval).contains(&(now - attempted)))
    {
        return Ok(());
    }
    let stalled_since = pressure.stalled_at(now);
    // An unreadable expiry is treated as due: the report claims nothing about
    // the reservation.
    let reservation_due = DateTime::parse_from_rfc3339(&claim.reservation_expires_at)
        .map_or(true, |expiry| expiry.with_timezone(&Utc) <= now + interval);
    if stalled_since.is_none() && !pressure.reported_stall && !reservation_due {
        return Ok(());
    }
    let alive = stores.jobs().get_job_run(run_id)?.is_some_and(|run| {
        !run.state.is_terminal() && run_owner_liveness(&run) == RunOwnerLiveness::Alive
    });
    if !alive {
        return Ok(());
    }
    let mut input = json!({"claim_id": claim.claim_id, "run_id": run_id});
    if let Some(since) = stalled_since {
        input["memory_stalled_since"] = json!(since);
    }
    let answer = transport.call(&record.destination.selector, CLAIM_OBSERVE_TOOL, input);
    let accepted = answer.is_ok().then_some(stalled_since.is_some());
    store.write(|tx| {
        tx.run_memory_pressure()
            .record_report(workspace_id, run_id, now, accepted)
    })?;
    answer.map(|_| ())
}

//! A pass of a gracefully cancelled pull drain [ORB-13663].

use orbit_common::OrbitError;
use orbit_store::contract::{LocalPullAdmission, PullDestination};
use orbit_types::workflow::{DrainAdmissionPass, DrainCancelRequest};
use serde_json::{Value, json};
use std::fmt::Display;

use crate::app::run::DrainClaimedLeaf;
use crate::app::run::complete_graceful_drain_cancel;
use crate::runtime::Run;
use crate::unit::distributed::{OwnerAnswer, PullPassRecord};
use crate::unit::distributed::{
    pull_drain_admissions, pull_drain_claimed_leaves, record_pull_pass,
};
use crate::unit::pull_drain::drain::PullDrain;
use crate::unit::pull_drain::settle::reclaim_settled_leaf_build_output;

/// One pass of a gracefully cancelled drain: release what never launched,
/// settle what ended, wait for live leaves, and end the drain `cancelled`
/// once nothing it carries is unsettled.
pub(super) fn cancelling_pass(
    runtime: &Run,
    drain: &PullDrain<'_>,
    run_id: &str,
    destination: &PullDestination,
    cancel: &DrainCancelRequest,
    poll: u64,
) -> Result<Value, OrbitError> {
    let cause = cancel_cause(cancel);
    // Only what this drain carries: another live drain's work is its own.
    let mut error = None;
    let carried = carried_admissions(
        || pull_drain_admissions(runtime.stored(), run_id),
        &mut error,
    );
    let carries = |record: &LocalPullAdmission| {
        carried
            .iter()
            .any(|(to, id)| *to == record.destination && *id == record.request.request_id)
    };
    // Same bound as a live pass: only leaves settled before this cancel
    // releases work may be marked clear. A claim this pass settles stays
    // unmarked until the next one.
    let settled_before_pass = runtime
        .stored()
        .stores()
        .jobs()
        .settled_leaf_run_ids_pending_build_reclaim()
        .unwrap_or_else(|failure| {
            error.get_or_insert(failure.to_string());
            Vec::new()
        });
    if let Err(failure) = drain.release_pending(&carries, &cause) {
        error.get_or_insert(failure.to_string());
    }
    let reclaimed_build_bytes = reclaim_settled_leaf_build_output(runtime, &settled_before_pass);
    let unsettled = match pull_drain_admissions(runtime.stored(), run_id) {
        Ok(records) => Some(records.len()),
        Err(failure) => {
            error.get_or_insert(failure.to_string());
            None
        }
    };
    let waiting_leaves = waiting_leaves(
        || pull_drain_claimed_leaves(runtime.stored(), run_id),
        &mut error,
    );
    let mut done = unsettled == Some(0);
    if done && let Err(failure) = complete_graceful_drain_cancel(runtime, run_id) {
        // The drain stays running and the next pass tries again.
        error.get_or_insert(failure.to_string());
        done = false;
    }
    if let Some(message) = error.as_deref() {
        tracing::warn!(
            target: "orbit.core.pull",
            selector = %destination.selector,
            %message,
            "cancelling pull drain pass did not complete; retrying next iteration",
        );
    }
    let health = record_pull_pass(
        runtime.stored(),
        run_id,
        PullPassRecord {
            resource_throttle: None,
            admission_refusal: None,
            error: error.as_deref(),
            error_code: None,
            owner_answer: OwnerAnswer::None,
            observation: None,
        },
    )?;
    Ok(cancelling_answer(
        unsettled,
        reclaimed_build_bytes,
        error,
        &health,
        waiting_leaves,
        done,
        poll,
    ))
}

fn cancel_cause(cancel: &DrainCancelRequest) -> String {
    match cancel.reason.as_deref() {
        Some(reason) => format!("the drain was cancelled by {}: {reason}", cancel.actor),
        None => format!("the drain was cancelled by {}", cancel.actor),
    }
}

/// The admissions this drain carries, as destination and request id; an
/// unreadable list is kept as the pass's error.
fn carried_admissions<E: Display>(
    read: impl FnOnce() -> Result<Vec<LocalPullAdmission>, E>,
    error: &mut Option<String>,
) -> Vec<(PullDestination, String)> {
    read()
        .map(|records| {
            records
                .into_iter()
                .map(|record| (record.destination, record.request.request_id))
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|failure| {
            *error = Some(failure.to_string());
            Vec::new()
        })
}

/// The claimed leaves a cancelling drain still waits on; an unreadable list
/// is kept as the pass's error.
fn waiting_leaves<E: Display>(
    read: impl FnOnce() -> Result<Vec<DrainClaimedLeaf>, E>,
    error: &mut Option<String>,
) -> Vec<DrainClaimedLeaf> {
    match read() {
        Ok(leaves) => leaves,
        Err(failure) => {
            error.get_or_insert(failure.to_string());
            Vec::new()
        }
    }
}

/// What the engine reads of a cancelling pass.
fn cancelling_answer(
    unsettled: Option<usize>,
    reclaimed_build_bytes: u64,
    error: Option<String>,
    health: &DrainAdmissionPass,
    waiting_leaves: Vec<DrainClaimedLeaf>,
    done: bool,
    poll: u64,
) -> Value {
    json!({
        "admitted": 0,
        "unsettled": unsettled,
        "admitting": false,
        "refusal": Value::Null,
        "consecutive_failures": 0,
        "reclaimed_build_bytes": reclaimed_build_bytes,
        "error": error,
        "last_pass_error": health.last_pass_error,
        "consecutive_pass_failures": health.consecutive_pass_failures,
        "degraded": health.degraded,
        "host_shutdown": Value::Null,
        "resource_throttle": Value::Null,
        "resource_telemetry_unknown": [],
        "cancelling": true,
        "waiting_leaves": waiting_leaves,
        "done": done,
        "wait": !done,
        "sleep_seconds": if done { 0 } else { poll },
    })
}

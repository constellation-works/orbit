//! Runs that stopped without failing because their work was deferred, as
//! Incidents reads them [ORB-15517].
//!
//! A local provider capacity, usage-limit, unavailability or refusal hold,
//! a local upgrade-admission refusal (`upgrade_pending`),
//! a busy-footprint hold, an agent's Git object link escape, or a claimed leaf's usage limit,
//! ends `held`, and a CI sweep whose only
//! gaps were run-scoped retryable errors ends `success`.
//! Neither leaves a failed run behind, so each records one
//! [`RUN_DEFERRED_SURFACE`] audit row, which the incident classifier lists
//! as `deferred` rather than as a failure.

use orbit_store::contract::RUN_DEFERRED_SURFACE;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{HeldFailure, JobRun};
use serde_json::{Value, json};

use crate::app::run::log_best_effort;
use crate::runtime::Stored;

/// Record that `run_id` deferred its work for `reason`, explained by
/// `message`, with `detail` kept in the row's arguments. Best effort: the
/// run's outcome stands either way.
///
/// The row's status is `failure` only because Incidents reads non-success
/// rows; its surface is failure-only, so no tool's failure rate counts it.
/// Per-run specifics belong in `detail`, so repeated deferrals share one
/// message and collapse into one incident.
pub(crate) fn record_run_deferral(
    rt: &Stored,
    run_id: Option<&str>,
    reason: &str,
    message: &str,
    detail: Value,
) {
    let result = super::audit_record::record_pipeline_audit(
        rt,
        RUN_DEFERRED_SURFACE,
        run_id,
        None,
        AuditEventStatus::Failure,
        json!({ "run_id": run_id, "reason": reason, "detail": detail }),
        Some(message.to_string()),
    );
    log_best_effort("record run deferral", run_id.unwrap_or_default(), result);
}

/// Record deferrals for local provider conditions, upgrade refusals, busy
/// footprints and agent sandbox setup blocked on Git object links.
pub(crate) fn record_held_deferral(
    rt: &Stored,
    run: &JobRun,
    held: Option<HeldFailure>,
    message: &str,
) {
    if let Some(
        held @ (HeldFailure::ProviderCapacity
        | HeldFailure::ProviderLimit
        | HeldFailure::ProviderUnavailable
        | HeldFailure::ProviderRefusal
        | HeldFailure::UpgradePending
        | HeldFailure::GitObjectLinkEscape
        | HeldFailure::SourceInspectionFetchTimeout
        | HeldFailure::FootprintUnavailable),
    ) = held
    {
        record_run_deferral(
            rt,
            Some(&run.run_id),
            held.error_code(),
            message,
            Value::Null,
        );
    }
}

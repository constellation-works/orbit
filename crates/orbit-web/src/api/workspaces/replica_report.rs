//! `GET /api/workspaces/{id}/replica-readiness`: the replica readiness report
//! of one workspace checkout on this host [ORB-30350], the same JSON as
//! `orbit workspace readiness --json`. Another dashboard reads it through the
//! host forward, `/api/on-id/<machine-id>/workspaces/<id>/replica-readiness`,
//! addressed by machine ID so a reassigned alias cannot answer for another host.

use axum::extract::{Path as UrlPath, State};
use axum::response::{IntoResponse, Json, Response};
use orbit_core::app::workspace::{Command, Outcome, exec, refuse_non_replica};

use crate::api::{blocking_join, map_runtime_error};
use crate::state::DashboardState;

/// Answer the report, or a typed refusal (`not_replica_checkout`, with the
/// checkout's `role`) when the checkout is not a replica.
///
/// The report changes no durable state (STD-01 §R31): the registered role
/// refuses before any workspace opens, and a replica is read through the
/// cached runtime or a write-free open, never a cold writable one.
pub(in crate::api) async fn replica_readiness(
    State(state): State<DashboardState>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    let result = blocking_join("replica readiness", move || {
        let pinned = state.pin();
        let binding = match pinned.binding_for(&id) {
            Ok(binding) => binding,
            Err(rejection) => return rejection.into_response(),
        };
        if let Some(refusal) = refuse_non_replica(binding.checkout_role) {
            return map_runtime_error(refusal);
        }
        let core = match pinned.observational_core_for(&id) {
            Ok(core) => core,
            Err(rejection) => return rejection.into_response(),
        };
        let command = Command::Readiness {
            env: state.env().clone(),
            host: orbit_cmd::doctor_host(),
        };
        match exec(&core, command) {
            Ok(Outcome::Readiness(report)) => Json(report).into_response(),
            Ok(_) => map_runtime_error(orbit_common::OrbitError::Execution(
                "workspace readiness answered another outcome".to_string(),
            )),
            Err(error) => map_runtime_error(error),
        }
    })
    .await;
    result.unwrap_or_else(|response| *response)
}

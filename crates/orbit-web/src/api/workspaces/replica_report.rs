//! `GET /api/workspaces/{id}/replica-readiness`: the replica readiness report
//! of one workspace checkout on this host [ORB-30350], the same JSON as
//! `orbit workspace readiness --json`. Another dashboard reads it through the
//! host forward, `/api/on/<host>/workspaces/<id>/replica-readiness`.

use axum::extract::{Path as UrlPath, State};
use axum::response::{IntoResponse, Json, Response};
use orbit_core::app::workspace::{Command, Outcome, exec};

use crate::api::{blocking_join, map_runtime_error};
use crate::state::DashboardState;

/// Answer the report, or a typed refusal (`not_replica_checkout`, with the
/// checkout's `role`) when the checkout is not a replica.
pub(in crate::api) async fn replica_readiness(
    State(state): State<DashboardState>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    let result = blocking_join("replica readiness", move || {
        let core = match state.pin().core_for(&id) {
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

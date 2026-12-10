//! `GET /api/doctor`: the `orbit doctor` checks for the selected workspace,
//! read-only and cached (see [`crate::doctor_report`]); and the press of a
//! remediation that is one Orbit call (operator acts §9, stage 8).
//!
//! The rows carry the same fields as `orbit doctor --json`. A plain read
//! returns a recent cached report, running doctor only when there is none;
//! `?refresh=true` runs it again; `?cached=true` returns whatever is cached
//! and never runs it, which is what the dashboard's poll uses for the rail
//! count. Nothing here takes a repair or `--deep`: an unrecognised parameter
//! is refused rather than ignored, so a `fix_*` flag cannot look accepted.
//!
//! A row whose remediation is one Orbit call carries it as `call`.
//! `GET /api/doctor/remediations/{check}` reads that call's card as the check
//! reads now, and `POST /api/doctor/remediations/{check}/run` makes the call
//! once as the operator. The run is a governed dashboard write: core refuses
//! a session without the operator capability before anything runs, runs the
//! check's probe again, refuses a call that is not the one the card showed,
//! and makes the call through the tool entry an approved act's apply uses.
//! A `--fix-*` repair is not a registered call and stays a command.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use orbit_common::OrbitError;
use orbit_core::app::doctor;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;

use super::helpers::blocking_join;
use super::routines::dashboard_caller;
use super::{OptionalJson, bad_request, map_runtime_error};
use crate::doctor_report::DoctorRead;
use crate::state::{DashboardState, Ws, WsCore};

/// The refusal code of a remediation that cannot be shown or run now.
const REFUSED: &str = "remediation_refused";

/// Body of `POST /api/doctor/remediations/{check}/run`: the call the card
/// showed.
#[derive(Debug, Default, Deserialize)]
pub(super) struct RemediationRunBody {
    #[serde(default)]
    tool: String,
    #[serde(default)]
    input: Value,
}

/// `GET /api/doctor?workspace=<id>[&refresh=true|&cached=true]`.
pub(super) async fn doctor(
    State(state): State<DashboardState>,
    Ws(runtime): Ws,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let read = match doctor_read(&params) {
        Ok(read) => read,
        Err(message) => return bad_request(message),
    };
    match state
        .doctor_reports()
        .read(&runtime, state.env(), read)
        .await
    {
        Some((report, finished)) => Json(report.to_json(finished)).into_response(),
        None => Json(empty_report()).into_response(),
    }
}

/// `GET /api/doctor/remediations/{check}` — the card a press of the check's
/// remediation call shows, as the check reads now: the command it replaces,
/// the call field by field, what the registry declares about its tool, its
/// targets, a preview and the dry run.
pub(super) async fn remediation_card(
    State(state): State<DashboardState>,
    WsCore(core): WsCore,
    Path(check): Path<String>,
) -> Response {
    let env = state.env().clone();
    let result = blocking_join("doctor remediation card", move || {
        doctor::exec(
            &core,
            doctor::Command::RemediationCard {
                check,
                env,
                host: orbit_cmd::doctor_host(),
            },
        )
    })
    .await;
    remediation_response(result)
}

/// `POST /api/doctor/remediations/{check}/run` — make the check's
/// remediation call once as the operator, when the check still names the
/// call the card showed. Answers the call as made and the tool's answer; the
/// tool's refusal comes back as its message, unchanged.
pub(super) async fn run_remediation(
    State(state): State<DashboardState>,
    WsCore(core): WsCore,
    Path(check): Path<String>,
    body: Result<OptionalJson<RemediationRunBody>, Response>,
) -> Response {
    let OptionalJson(body) = match body {
        Ok(body) => body,
        Err(response) => return response,
    };
    let env = state.env().clone();
    let origin = dashboard_caller(&state, None, "");
    let result = blocking_join("doctor remediation run", move || {
        doctor::exec(
            &core,
            doctor::Command::RunRemediation {
                check,
                tool: body.tool,
                input: body.input,
                env,
                host: orbit_cmd::doctor_host(),
                origin,
            },
        )
    })
    .await;
    remediation_response(result)
}

fn remediation_response(
    result: Result<Result<doctor::Outcome, OrbitError>, Box<Response>>,
) -> Response {
    match result {
        Ok(Ok(doctor::Outcome::Remediation(answer))) => Json(answer).into_response(),
        Ok(Ok(_)) => map_runtime_error(OrbitError::Execution(
            "doctor answered another outcome".to_string(),
        )),
        Ok(Err(error)) => match error {
            OrbitError::InvalidInput(message) => (
                StatusCode::CONFLICT,
                Json(json!({ "error": message, "code": REFUSED })),
            )
                .into_response(),
            other => map_runtime_error(other),
        },
        Err(response) => *response,
    }
}

fn doctor_read(params: &HashMap<String, String>) -> Result<DoctorRead, String> {
    let mut refresh = false;
    let mut cached = false;
    for (name, value) in params {
        let flag = match name.as_str() {
            // Consumed by the `Ws` extractor.
            "workspace" => continue,
            "refresh" => &mut refresh,
            "cached" => &mut cached,
            other => {
                return Err(format!(
                    "unsupported parameter '{other}': the dashboard runs only the read-only \
                     doctor checks; run repairs and `--deep` with `orbit doctor` on the host"
                ));
            }
        };
        *flag = match value.as_str() {
            "true" => true,
            "false" => false,
            _ => return Err(format!("'{name}' must be true or false")),
        };
    }
    match (refresh, cached) {
        (true, true) => Err("'refresh' and 'cached' cannot both be true".to_string()),
        (true, false) => Ok(DoctorRead::Refresh),
        (false, true) => Ok(DoctorRead::Peek),
        (false, false) => Ok(DoctorRead::Recent),
    }
}

/// `?cached=true` before any run: no report yet, and nothing was run.
fn empty_report() -> Value {
    json!({
        "ran_at": null,
        "age_ms": null,
        "duration_ms": null,
        "failures": null,
        "warnings": null,
        "checks": null,
    })
}

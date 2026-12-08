//! Operator pilot admission and post-deploy records.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use orbit_core::Core;
use orbit_core::app::task::{DashboardAction, DashboardOperation, Outcome};
use orbit_core::app::task::{PostDeployOperatorRecord, PostDeployRecordRefusal};
use orbit_types::task::{PilotAdmissionOperatorRecord, PilotAdmissionRecordRefusal};
use orbit_types::workflow::PostDeployOutcome;
use serde_json::json;
use std::sync::Arc;

use super::DASHBOARD_ACTOR;
use super::lifecycle::recovery_refusal;
use super::request::{PilotAdmissionBody, PostDeployBody};
use super::writes::{WebTaskMutationMeta, governed_bad_request, run_audited_web_task_mutation};
use crate::api::helpers;
use crate::api::routines::dashboard_caller;
use crate::api::write_caller::WebWriteCaller;
use crate::api::{OptionalJson, bad_request, validate_id};
use crate::state::{DashboardState, WsCore};

fn evidence_required(code: &'static str, message: &'static str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": message, "code": code })),
    )
        .into_response()
}

/// `POST /tasks/:id/pilot-admission` — operator-gated record of a
/// task-pilot admission decision (`clear` or `approve-anyway`) with evidence.
/// Core normalizes the record and writes the human comment, so the hold
/// resolves exactly as the CLI comment does.
pub(in crate::api) async fn pilot_admission_task_action(
    State(state): State<DashboardState>,
    caller: WebWriteCaller,
    WsCore(core): WsCore,
    Path(id): Path<String>,
    body: Result<OptionalJson<PilotAdmissionBody>, Response>,
) -> Response {
    let OptionalJson(body) = match body {
        Ok(body) => body,
        Err(response) => {
            return governed_bad_request(
                &state,
                &core,
                DashboardOperation::PilotAdmission,
                &id,
                response,
            )
            .await;
        }
    };
    let id = match validate_id(&id) {
        Ok(id) => id.to_string(),
        Err(message) => {
            return governed_bad_request(
                &state,
                &core,
                DashboardOperation::PilotAdmission,
                &id,
                bad_request(message),
            )
            .await;
        }
    };
    let record = match PilotAdmissionOperatorRecord::from_operator_input(
        body.verdict.or(body.decision).or(body.action).as_deref(),
        body.evidence.or(body.reason).as_deref(),
    ) {
        Ok(record) => record,
        Err(PilotAdmissionRecordRefusal::VerdictInvalid) => {
            return governed_bad_request(
                &state,
                &core,
                DashboardOperation::PilotAdmission,
                &id,
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": "pilot admission needs a verdict of `clear` or `approve-anyway`",
                        "code": "pilot_admission_verdict_invalid"
                    })),
                )
                    .into_response(),
            )
            .await;
        }
        Err(PilotAdmissionRecordRefusal::EvidenceRequired) => {
            return governed_bad_request(
                &state,
                &core,
                DashboardOperation::PilotAdmission,
                &id,
                evidence_required(
                    "pilot_admission_evidence_required",
                    "pilot admission needs evidence; it is recorded with the decision",
                ),
            )
            .await;
        }
    };
    let verdict = record.verdict_label();
    let mut meta = WebTaskMutationMeta::new(
        caller,
        "pilot_admission",
        Some(id.clone()),
        json!({ "verdict": verdict }),
    );
    meta.role = Some(DASHBOARD_ACTOR.to_string());
    meta.origin = dashboard_caller(&state, None, "");
    let result = helpers::blocking_join("task pilot admission", move || {
        run_audited_web_task_mutation(
            &core,
            meta,
            DashboardAction::PilotAdmission {
                id,
                record,
                actor: DASHBOARD_ACTOR,
            },
        )
        .and_then(Outcome::into_task)
    })
    .await;
    match result {
        Ok(Ok(task)) => Json(json!({
            "id": task.id,
            "status": task.status,
            "verdict": verdict,
        }))
        .into_response(),
        Ok(Err(e)) => recovery_refusal(e, "pilot_admission_no_matching_hold"),
        Err(response) => *response,
    }
}

/// Shared implementation for the two post-deploy route shapes: core
/// normalizes the record and checks the owed criterion.
async fn record_post_deploy_met(
    state: DashboardState,
    caller: WebWriteCaller,
    core: Arc<Core>,
    id: String,
    criterion: Option<usize>,
    evidence: Option<String>,
) -> Response {
    let id = match validate_id(&id) {
        Ok(id) => id.to_string(),
        Err(message) => {
            return governed_bad_request(
                &state,
                &core,
                DashboardOperation::PostDeploy,
                &id,
                bad_request(message),
            )
            .await;
        }
    };
    let record = match PostDeployOperatorRecord::from_operator_input(
        criterion,
        PostDeployOutcome::Met,
        evidence.as_deref(),
    ) {
        Ok(record) => record,
        Err(PostDeployRecordRefusal::CriterionRequired) => {
            return governed_bad_request(
                &state,
                &core,
                DashboardOperation::PostDeploy,
                &id,
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": "post-deploy record needs a 1-based criterion index",
                        "code": "post_deploy_criterion_required"
                    })),
                )
                    .into_response(),
            )
            .await;
        }
        Err(PostDeployRecordRefusal::EvidenceRequired) => {
            return governed_bad_request(
                &state,
                &core,
                DashboardOperation::PostDeploy,
                &id,
                evidence_required(
                    "post_deploy_evidence_required",
                    "post-deploy record needs evidence; it is recorded with the measurement",
                ),
            )
            .await;
        }
    };
    let criterion = record.criterion();
    let mut meta = WebTaskMutationMeta::new(
        caller,
        "post_deploy",
        Some(id.clone()),
        json!({ "criterion": criterion }),
    );
    meta.role = Some(DASHBOARD_ACTOR.to_string());
    meta.origin = dashboard_caller(&state, None, "");
    let result = helpers::blocking_join("task post-deploy record", move || {
        run_audited_web_task_mutation(
            &core,
            meta,
            DashboardAction::PostDeploy {
                id,
                record,
                actor: DASHBOARD_ACTOR,
            },
        )
        .and_then(Outcome::into_task)
    })
    .await;
    match result {
        Ok(Ok(task)) => Json(json!({
            "id": task.id,
            "status": task.status,
            "criterion": criterion,
            "outcome": "met",
        }))
        .into_response(),
        Ok(Err(e)) => recovery_refusal(e, "post_deploy_criterion_not_owed"),
        Err(response) => *response,
    }
}

/// `POST /tasks/:id/post-deploy` — operator-gated `post-deploy: met <N>`
/// record with evidence, in the body.
pub(in crate::api) async fn post_deploy_task_action(
    State(state): State<DashboardState>,
    caller: WebWriteCaller,
    WsCore(core): WsCore,
    Path(id): Path<String>,
    body: Result<OptionalJson<PostDeployBody>, Response>,
) -> Response {
    let OptionalJson(body) = match body {
        Ok(body) => body,
        Err(response) => {
            return governed_bad_request(
                &state,
                &core,
                DashboardOperation::PostDeploy,
                &id,
                response,
            )
            .await;
        }
    };
    record_post_deploy_met(
        state,
        caller,
        core,
        id,
        body.criterion,
        body.evidence.or(body.reason),
    )
    .await
}

/// `POST /tasks/:id/post-deploy/:criterion/met` — same record, criterion in
/// the path.
pub(in crate::api) async fn post_deploy_met_task_action(
    State(state): State<DashboardState>,
    caller: WebWriteCaller,
    WsCore(core): WsCore,
    Path((id, criterion)): Path<(String, String)>,
    body: Result<OptionalJson<PostDeployBody>, Response>,
) -> Response {
    let OptionalJson(body) = match body {
        Ok(body) => body,
        Err(response) => {
            return governed_bad_request(
                &state,
                &core,
                DashboardOperation::PostDeploy,
                &id,
                response,
            )
            .await;
        }
    };
    // Parsed here rather than by the extractor, so the operator check runs
    // before a malformed index is refused.
    record_post_deploy_met(
        state,
        caller,
        core,
        id,
        criterion.parse().ok(),
        body.evidence.or(body.reason),
    )
    .await
}

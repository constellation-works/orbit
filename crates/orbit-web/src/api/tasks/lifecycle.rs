//! Task approval, rejection, recovery, settlement and archival.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use orbit_core::app::task::ExternalMergeSettlementProfile;
use orbit_core::app::task::{DashboardAction, DashboardClose, DashboardOperation, Outcome};
use serde_json::json;

use super::DASHBOARD_ACTOR;
use super::request::{ApproveBody, ArchiveBody, RejectBody, RequeueBody};
use super::writes::{self, WebTaskMutationMeta, run_audited_web_task_mutation};
use crate::api::helpers;
use crate::api::routines::dashboard_caller;
use crate::api::write_caller::WebWriteCaller;
use crate::api::{OptionalJson, bad_request, blocking, map_runtime_error, validate_id};
use crate::state::{DashboardState, WsCore};

pub(in crate::api) async fn approve_task_action(
    caller: WebWriteCaller,
    WsCore(core): WsCore,
    Path(id): Path<String>,
    OptionalJson(body): OptionalJson<ApproveBody>,
) -> Response {
    let id = match validate_id(&id) {
        Ok(id) => id,
        Err(message) => return bad_request(message),
    };
    let id = id.to_string();
    let meta = WebTaskMutationMeta::new(caller, "approve", Some(id.clone()), json!({}));
    writes::task_mutation_response(
        core,
        "task approval",
        meta,
        DashboardAction::Approve {
            id,
            note: body.note,
            comment: body.comment,
            lands_nothing: body.lands_nothing,
        },
    )
    .await
}

pub(in crate::api) async fn reject_task_action(
    caller: WebWriteCaller,
    WsCore(core): WsCore,
    Path(id): Path<String>,
    Json(body): Json<RejectBody>,
) -> Response {
    let id = match validate_id(&id) {
        Ok(id) => id,
        Err(message) => return bad_request(message),
    };
    let id = id.to_string();
    let meta = WebTaskMutationMeta::new(caller, "reject", Some(id.clone()), json!({}));
    writes::task_mutation_response(
        core,
        "task rejection",
        meta,
        DashboardAction::Reject {
            id,
            note: body.note,
            comment: body.comment,
        },
    )
    .await
}

/// Map a trusted human-write error onto the operator routes' refusal contract.
/// A missing task is 404 `task_not_found`; invalid input is 409 with `code`.
pub(super) fn recovery_refusal(error: orbit_common::OrbitError, code: &'static str) -> Response {
    match error {
        orbit_common::OrbitError::NotFound {
            kind: orbit_common::NotFoundKind::Task,
            id,
            guidance,
        } => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("task not found: {id}{}", guidance.as_deref().unwrap_or_default()), "code": "task_not_found" })),
        )
            .into_response(),
        orbit_common::OrbitError::RequeueReasonRequired => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": orbit_common::REQUEUE_REASON_REQUIRED_MESSAGE,
                "code": "requeue_reason_required"
            })),
        )
            .into_response(),
        orbit_common::OrbitError::InvalidInput(message)
        | orbit_common::OrbitError::ClaimRefused {
            kind: orbit_common::ClaimRefusalKind::FootprintOverlap,
            message,
        } => (
            StatusCode::CONFLICT,
            Json(json!({ "error": message, "code": code })),
        )
            .into_response(),
        other => map_runtime_error(other),
    }
}

/// `POST /tasks/:id/requeue` — operator-gated blocked requeue, or discard a
/// stopped candidate from any open task.
pub(in crate::api) async fn requeue_task_action(
    State(state): State<DashboardState>,
    caller: WebWriteCaller,
    WsCore(core): WsCore,
    Path(id): Path<String>,
    body: Result<OptionalJson<RequeueBody>, Response>,
) -> Response {
    let OptionalJson(body) = match body {
        Ok(body) => body,
        Err(response) => {
            return writes::governed_bad_request(
                &state,
                &core,
                DashboardOperation::Requeue,
                &id,
                response,
            )
            .await;
        }
    };
    let id = match validate_id(&id) {
        Ok(id) => id.to_string(),
        Err(message) => {
            return writes::governed_bad_request(
                &state,
                &core,
                DashboardOperation::Requeue,
                &id,
                bad_request(message),
            )
            .await;
        }
    };
    let reason = body.reason.unwrap_or_default();
    let discard = body.discard_candidate;
    let mut meta = WebTaskMutationMeta::new(
        caller,
        "requeue",
        Some(id.clone()),
        json!({ "discard_candidate": discard }),
    );
    meta.role = Some(DASHBOARD_ACTOR.to_string());
    meta.origin = dashboard_caller(&state, None, "");
    let result = helpers::blocking_join("task requeue", move || {
        run_audited_web_task_mutation(
            &core,
            meta,
            DashboardAction::Requeue {
                id,
                reason,
                discard_candidate: discard,
                actor: DASHBOARD_ACTOR,
            },
        )
        .and_then(Outcome::into_answer)
    })
    .await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(e)) => recovery_refusal(e, "requeue_refused"),
        Err(response) => *response,
    }
}

/// `POST /tasks/:id/settle-merged` — operator-gated settle from a merged PR.
pub(in crate::api) async fn settle_merged_task_action(
    State(state): State<DashboardState>,
    caller: WebWriteCaller,
    WsCore(core): WsCore,
    Path(id): Path<String>,
) -> Response {
    let id = match validate_id(&id) {
        Ok(id) => id.to_string(),
        Err(message) => {
            return writes::governed_bad_request(
                &state,
                &core,
                DashboardOperation::SettleMerged,
                &id,
                bad_request(message),
            )
            .await;
        }
    };
    let mut meta = WebTaskMutationMeta::new(caller, "settle_merged", Some(id.clone()), json!({}));
    meta.role = Some(DASHBOARD_ACTOR.to_string());
    meta.origin = dashboard_caller(&state, None, "");
    let result = helpers::blocking_join("task settle-merged", move || {
        run_audited_web_task_mutation(
            &core,
            meta,
            DashboardAction::SettleMerged {
                id,
                actor: DASHBOARD_ACTOR,
            },
        )
        .and_then(|outcome| {
            outcome.into_settled()?.pop().ok_or_else(|| {
                orbit_common::OrbitError::Execution(
                    "settle-merged answered no settlement".to_string(),
                )
            })
        })
    })
    .await;
    match result {
        Ok(Ok(settlement)) => {
            Json(settlement.settlement_json(ExternalMergeSettlementProfile::Http)).into_response()
        }
        Ok(Err(e)) => recovery_refusal(e, "settle_merged_refused"),
        Err(response) => *response,
    }
}

/// Preview or apply an operator's terminal task transition.
pub(in crate::api) async fn close_task_action(
    State(state): State<DashboardState>,
    caller: WebWriteCaller,
    WsCore(core): WsCore,
    Path(id): Path<String>,
    Json(request): Json<DashboardClose>,
) -> Response {
    let id = match validate_id(&id) {
        Ok(id) => id.to_string(),
        Err(message) => return bad_request(message),
    };
    let mut meta = WebTaskMutationMeta::new(
        caller,
        "close",
        Some(id.clone()),
        json!({
            "status": request.status,
            "confirmed_run_count": request.confirmed_runs.as_ref().map(Vec::len),
        }),
    );
    meta.origin = dashboard_caller(&state, None, "");
    match blocking("close task", move || {
        run_audited_web_task_mutation(&core, meta, DashboardAction::Close { id, request })
            .and_then(Outcome::into_answer)
    })
    .await
    {
        Ok(value) => Json(value).into_response(),
        Err(response) => *response,
    }
}

/// Take back a close the operator made here.
pub(in crate::api) async fn reopen_task_action(
    State(state): State<DashboardState>,
    caller: WebWriteCaller,
    WsCore(core): WsCore,
    Path(id): Path<String>,
) -> Response {
    let id = match validate_id(&id) {
        Ok(id) => id.to_string(),
        Err(message) => {
            return writes::governed_bad_request(
                &state,
                &core,
                DashboardOperation::Reopen,
                &id,
                bad_request(message),
            )
            .await;
        }
    };
    let mut meta = WebTaskMutationMeta::new(caller, "reopen", Some(id.clone()), json!({}));
    meta.origin = dashboard_caller(&state, None, "");
    let result = helpers::blocking_join("task reopening", move || {
        run_audited_web_task_mutation(&core, meta, DashboardAction::Reopen { id })
            .and_then(Outcome::into_answer)
    })
    .await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(e)) => recovery_refusal(e, "reopen_refused"),
        Err(response) => *response,
    }
}

pub(in crate::api) async fn archive_task_action(
    caller: WebWriteCaller,
    WsCore(core): WsCore,
    Path(id): Path<String>,
    OptionalJson(body): OptionalJson<ArchiveBody>,
) -> Response {
    let id = match validate_id(&id) {
        Ok(id) => id,
        Err(message) => return bad_request(message),
    };
    let archived_id = id.to_string();
    let force = body.force;
    let meta = WebTaskMutationMeta::new(
        caller,
        "archive",
        Some(archived_id.clone()),
        json!({ "force": force }),
    );
    match blocking("task archival", move || {
        run_audited_web_task_mutation(
            &core,
            meta,
            DashboardAction::Archive {
                id: archived_id,
                force,
            },
        )
    })
    .await
    {
        Ok(_) => Json(json!({ "ok": true, "id": id })).into_response(),
        Err(response) => *response,
    }
}

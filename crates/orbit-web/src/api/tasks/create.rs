//! Strict proposed-task capture. Legacy task creation remains independent.

use axum::extract::rejection::JsonRejection;
use axum::extract::{RawQuery, State};
use axum::response::{IntoResponse, Json, Response};
use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_core::app::task::{
    self, DashboardAction, DashboardOperation, Outcome, ProposedTaskInput,
};
use serde_json::{Value, json};

use crate::api::routines::dashboard_caller;
use crate::api::write_caller::WebWriteCaller;
use crate::api::{bad_request, blocking};
use crate::state::{DashboardState, WsCore, WsEntry};

/// Message and stable code for the environmental refusal when the frozen
/// destination is not an active registered workspace. This state can change
/// between attempts, so it is not a function of the frozen body: a retry of
/// an uncertain submission must not treat it as proof of no commit.
const WORKSPACE_UNAVAILABLE_MESSAGE: &str = "select an active registered workspace";

const WORKSPACE_UNAVAILABLE_CODE: &str = "workspace_unavailable";

/// Content identity of the exact registered destination, stable across server
/// restarts. Snapshot generation is checked separately within each request.
pub(in crate::api) fn binding_token(entry: &WsEntry) -> Option<String> {
    let binding = entry.binding.as_ref()?;
    let bytes = serde_json::to_vec(&json!({
        "workspace": binding.logical_workspace_id,
        "partition": binding.task_partition_id,
        "owner": binding.owner_machine_id,
        "role": binding.checkout_role,
        "repo_root": binding.repo_root,
        "orbit_dir": entry.orbit_dir,
        "ship_mode": binding.ship_mode,
        "base_branch": binding.base_branch,
    }))
    .ok()?;
    Some(sha256_hex(&bytes))
}

pub(in crate::api) async fn create_proposal(
    State(state): State<DashboardState>,
    caller: WebWriteCaller,
    RawQuery(query): RawQuery,
    body: Result<Json<ProposedTaskInput>, JsonRejection>,
) -> Response {
    if let Err(error) = task::admit_dashboard(state.session(), DashboardOperation::Propose) {
        return crate::api::map_runtime_error(error);
    }
    let Json(body) = match body {
        Ok(body) => body,
        Err(rejection) => return rejection.into_response(),
    };
    let selections: Vec<String> =
        url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes())
            .filter(|(key, _)| key == "workspace")
            .map(|(_, value)| value.into_owned())
            .collect();
    let [workspace] = selections.as_slice() else {
        return bad_request("select exactly one explicit workspace".into());
    };
    if workspace.trim().is_empty() {
        return bad_request("select exactly one explicit workspace".into());
    };
    let workspace = workspace.clone();
    let mut meta = super::writes::WebTaskMutationMeta::new(
        caller,
        "create_proposal",
        None,
        json!({ "workspace": workspace }),
    );
    meta.origin = dashboard_caller(&state, Some(workspace.as_str()), "");
    match blocking("create proposed task", move || {
        Ok((|| {
            let pinned = state.pin_for_write()?;
            let entry = pinned
                .entries()
                .iter()
                .find(|entry| entry.id == workspace && entry.active)
                .ok_or_else(|| OrbitError::InvalidInput(WORKSPACE_UNAVAILABLE_MESSAGE.into()))?;
            if binding_token(entry).as_deref() != Some(body.binding.as_str()) {
                return Err(OrbitError::PolicyDenied(
                    "workspace binding changed; the frozen submission cannot be retargeted".into(),
                ));
            }
            let runtime = pinned
                .runtime_for(&workspace)
                .map_err(|_| OrbitError::PolicyDenied("workspace unavailable".into()))?;
            // A runtime build may have waited while the registry changed. Recheck
            // generation before handing the write to the task app, which rechecks
            // caller authority and owner-host admission before any lookup or write.
            if !pinned.same_generation(&state.pin_for_write()?) {
                return Err(OrbitError::PolicyDenied(
                    "workspace generation changed; retry the frozen submission".into(),
                ));
            }
            let request_id = body.request_id.clone();
            let WsCore(core) = WsCore::over(&runtime, state.session());
            let id = super::writes::run_audited_web_task_mutation(
                &core,
                meta,
                DashboardAction::Propose(Box::new(body)),
            )
            .and_then(Outcome::into_created)?;
            Ok(json!({"id": id, "workspace_id": workspace, "request_id": request_id}))
        })())
    })
    .await
    {
        Ok(Ok(receipt)) => Json::<Value>(receipt).into_response(),
        Ok(Err(
            error @ (OrbitError::CapabilityDenied(_)
            | OrbitError::CapabilityRefused(_)
            | OrbitError::PolicyDenied(_)),
        )) => (
            axum::http::StatusCode::FORBIDDEN,
            Json(json!({"error": error.to_string()})),
        )
            .into_response(),
        Ok(Err(OrbitError::InvalidInput(message))) if message == WORKSPACE_UNAVAILABLE_MESSAGE => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({"error": message, "code": WORKSPACE_UNAVAILABLE_CODE})),
        )
            .into_response(),
        Ok(Err(error)) => crate::api::map_runtime_error(error),
        Err(response) => *response,
    }
}

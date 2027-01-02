//! `POST /api/workspaces`: register a checkout on this host as a replica of
//! another host's workspace [ORB-30351], through the operation
//! `orbit workspace init --role replica` runs. The Fleet view sends it
//! through the serving dashboard's machine-ID forward,
//! `/api/on-id/<target-machine-id>/workspaces`, which resolves the exact
//! target and posts this same request to it. The name-alias form,
//! `/api/on/<host>/workspaces`, reaches the same handler but resolves its
//! selector as a name or machine ID, so a moved alias can reach another host.

use axum::extract::{FromRequest, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use orbit_common::OrbitError;
use orbit_core::app::workspace::{
    DashboardRegistration, RegisterRefusal, RegisterReplicaError, ReplicaRegistration,
    ReplicaWorkspace, admit_register_replica, register_replica,
};
use serde::Deserialize;
use serde_json::json;

use crate::api::authorization_denied;
use crate::api::host::{host_origin, parse_body};
use crate::api::write_caller::WebWriteCaller;
use crate::state::{DashboardState, HostApiErrorCode};

/// The request. Nothing else is accepted: no `force` and none of init's
/// extras.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::api) struct RegisterBody {
    root: String,
    owner: String,
    workspace: WorkspaceBody,
    #[serde(default)]
    owner_ssh: Option<String>,
    #[serde(default)]
    dry_run: bool,
    /// Only `replica` is accepted.
    #[serde(default)]
    role: Option<String>,
}

/// The workspace as the owner records it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceBody {
    id: String,
    name: String,
    #[serde(default)]
    retired_names: Vec<String>,
    base_branch: String,
    ship_mode: String,
    git_remote: String,
}

/// Extract the request and render the answer. The workspace app admits the
/// session before the body is read and records the registration's row.
pub(in crate::api) async fn register_workspace(
    State(state): State<DashboardState>,
    WebWriteCaller(caller): WebWriteCaller,
    request: Request,
) -> Response {
    let audit = DashboardRegistration {
        session: state.session(),
        origin: host_origin(&state),
        caller,
    };
    let admitting = {
        let global_root = state.global_root().to_path_buf();
        let env = state.env().clone();
        crate::request_load::spawn_unlimited(move || {
            admit_register_replica(&global_root, &env, audit)
        })
    };
    let admitted = match admitting.await {
        Ok(Ok(admitted)) => admitted,
        Ok(Err(OrbitError::AuthorizationDenied(denial))) => return authorization_denied(*denial),
        Ok(Err(error)) => return host_failure(&error),
        Err(join) => {
            tracing::error!(%join, "workspace register admission panicked");
            return internal_failure(format!("workspace register admission panicked: {join}"));
        }
    };
    let body = match parse_body(Json::<RegisterBody>::from_request(request, &state).await) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let registration = ReplicaRegistration {
        root: body.root,
        owner: body.owner,
        workspace: ReplicaWorkspace {
            id: body.workspace.id,
            name: body.workspace.name,
            retired_names: body.workspace.retired_names,
            base_branch: body.workspace.base_branch,
            ship_mode: body.workspace.ship_mode,
            git_remote: body.workspace.git_remote,
        },
        owner_ssh: body
            .owner_ssh
            .map(|ssh| ssh.trim().to_string())
            .filter(|ssh| !ssh.is_empty()),
        dry_run: body.dry_run,
        role: body.role,
    };
    let joined = crate::request_load::spawn_unlimited(move || {
        register_replica(
            orbit_cmd::hosts::HostServices(state.env()).ports(),
            state.global_root(),
            state.env(),
            admitted,
            registration,
        )
    })
    .await;
    match joined {
        Ok(Ok(registered)) => {
            let status = if registered.outcome == "registered" {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            (status, Json(registered)).into_response()
        }
        Ok(Err(RegisterReplicaError::Refused {
            refusal: kind,
            message,
        })) => refusal(kind, message),
        Ok(Err(RegisterReplicaError::Failed(error))) => host_failure(&error),
        Err(join) => internal_failure(format!("workspace register panicked: {join}")),
    }
}

fn host_failure(error: &OrbitError) -> Response {
    if let Some(response) = crate::request_load::shortage_response(error) {
        return response;
    }
    let code = HostApiErrorCode::from_orbit_error(error);
    (
        code.http_status(),
        Json(json!({"error": error.to_string(), "code": code.as_str()})),
    )
        .into_response()
}

fn internal_failure(message: String) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"error": message, "code": "internal_error"})),
    )
        .into_response()
}

fn refusal(kind: RegisterRefusal, message: String) -> Response {
    let status = match kind {
        RegisterRefusal::InvalidInput | RegisterRefusal::RoleNotReplica => StatusCode::BAD_REQUEST,
        RegisterRefusal::PathRegistered
        | RegisterRefusal::WorkspaceRegistered
        | RegisterRefusal::IdentityConflict => StatusCode::CONFLICT,
        RegisterRefusal::RootMissing
        | RegisterRefusal::NotGitWorkTree
        | RegisterRefusal::OriginMissing
        | RegisterRefusal::OriginMismatch
        | RegisterRefusal::OwnerIsLocal => StatusCode::UNPROCESSABLE_ENTITY,
    };
    (status, Json(json!({"error": message, "code": kind.code()}))).into_response()
}

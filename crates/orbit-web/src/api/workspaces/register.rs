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
use orbit_common::governance::authorization::DASHBOARD_WORKSPACE_REGISTER;
use orbit_core::app::DashboardOrigin;
use orbit_core::app::workspace::{
    DashboardRegistration, RegisterRefusal, RegisterReplicaError, ReplicaRegistration,
    ReplicaWorkspace, record_register_denied, register_replica,
};
use serde::Deserialize;
use serde_json::json;
use std::ffi::OsStr;

use crate::api::host::parse_body;
use crate::api::routines::{authorization_denied, authorized_caller};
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

/// Refuse a session without the operator capability before the body is
/// read, and record it; otherwise run the registration, which records its
/// own row.
pub(in crate::api) async fn register_workspace(
    State(state): State<DashboardState>,
    WebWriteCaller(caller): WebWriteCaller,
    request: Request,
) -> Response {
    let origin = DashboardOrigin {
        host: state
            .env()
            .hostname()
            .and_then(OsStr::to_str)
            .map(str::to_string),
        session: Some(state.web_session_id().to_string()),
        ..Default::default()
    };
    let audit = DashboardRegistration {
        session: state.session(),
        origin,
        caller,
    };
    if let Err(denial) = authorized_caller(&DASHBOARD_WORKSPACE_REGISTER, state.operator_session())
    {
        let global_root = state.global_root().to_path_buf();
        let env = state.env().clone();
        let recorded = {
            let denial = denial.clone();
            tokio::task::spawn_blocking(move || {
                record_register_denied(&global_root, &env, audit, &denial);
            })
        };
        if let Err(join) = recorded.await {
            tracing::error!(%join, "workspace register denial audit panicked");
        }
        return authorization_denied(denial);
    }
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
    let joined = tokio::task::spawn_blocking(move || {
        register_replica(
            orbit_cmd::hosts::HostServices(state.env()).ports(),
            state.global_root(),
            state.env(),
            audit,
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
        Ok(Err(RegisterReplicaError::Failed(error))) => {
            let code = HostApiErrorCode::from_orbit_error(&error);
            (
                code.http_status(),
                Json(json!({"error": error.to_string(), "code": code.as_str()})),
            )
                .into_response()
        }
        Err(join) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": format!("workspace register panicked: {join}"),
                "code": "internal_error",
            })),
        )
            .into_response(),
    }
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

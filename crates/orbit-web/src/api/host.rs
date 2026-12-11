use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, Path as UrlPath, Query, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use orbit_common::governance::authorization::{DASHBOARD_HOST_EDIT, DASHBOARD_WORKSPACE_REGISTER};
use orbit_common::{HostRegistryCode, OrbitError};
use orbit_core::app::DashboardOrigin;
use orbit_core::app::host::{self, DashboardHostEdit};
use orbit_registry::hosts::validated_host_root;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::Path;

use super::blocking;
use super::routines::{action_capability, authorization_denied};
use crate::state::DashboardState;

// Compatibility shim. Retirement: callers import `crate::state::host_error_code`.
pub(crate) use crate::state::host_error_code;

#[derive(Debug, Deserialize)]
pub(super) struct HostListQuery {
    /// `false` lists cached fields only and opens no session.
    #[serde(default = "probe_by_default")]
    probe: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct HostRemoveQuery {
    #[serde(default)]
    force: bool,
}

/// Metadata needed to authorize and audit a host-edit request before reading its JSON body.
pub(super) trait HostEditRequest: DeserializeOwned + Send {
    const OPERATION: &'static str;

    fn target(request: &Request) -> String;
}

/// `orbit host add <ssh> [--name <name>]`. Nothing else is accepted: no
/// command, and no ssh options.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HostAddBody {
    ssh: String,
    #[serde(default)]
    name: Option<String>,
}

impl HostEditRequest for HostAddBody {
    const OPERATION: &'static str = "add";

    fn target(_request: &Request) -> String {
        "unread".to_string()
    }
}

/// `orbit host rename <host> <name>`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HostRenameBody {
    name: String,
}

impl HostEditRequest for HostRenameBody {
    const OPERATION: &'static str = "rename";

    fn target(request: &Request) -> String {
        request
            .uri()
            .path()
            .rsplit('/')
            .next()
            .filter(|segment| !segment.is_empty())
            .unwrap_or("unread")
            .to_string()
    }
}

/// A typed host-edit body that authorizes the caller before reading its body.
pub(super) struct AuthorizedHostJson<T>(pub(super) T);

impl<T> FromRequest<DashboardState> for AuthorizedHostJson<T>
where
    T: HostEditRequest,
{
    type Rejection = Response;

    async fn from_request(
        request: Request,
        state: &DashboardState,
    ) -> Result<Self, Self::Rejection> {
        let origin = host_origin(state);
        let target = T::target(&request);
        let state_cloned = state.clone();
        let admitted = tokio::task::spawn_blocking(move || {
            let root = validated_host_root(state_cloned.global_root())?;
            host::admit_dashboard_edit(
                &root,
                state_cloned.env(),
                state_cloned.session(),
                origin,
                T::OPERATION,
                &target,
            )
        })
        .await;
        match admitted {
            Ok(Ok(())) => {}
            Ok(Err(OrbitError::AuthorizationDenied(denial))) => {
                return Err(authorization_denied(*denial));
            }
            Ok(Err(error)) => {
                return Err(failure(host_error_code(&error), error.to_string(), None));
            }
            Err(join) => {
                return Err(failure(
                    "internal_error",
                    format!("host admission panicked: {join}"),
                    None,
                ));
            }
        }

        let body = Json::<T>::from_request(request, state).await;
        parse_body(body).map(Self).map_err(|response| *response)
    }
}

/// Always reports the serving host, without a workspace extractor or remote
/// routing. Beside the resource sample it carries `provider_limits`: the host's
/// live provider usage readings (readiness's shape), plus `provider_pressures`
/// and `crew_pressures`. Each is `null` when unavailable, so the top bar polls
/// resources and weekly pressure in one request.
pub(super) async fn resources(State(state): State<DashboardState>) -> Response {
    match blocking("host resource sampling", move || {
        host_resources_json(&state)
    })
    .await
    {
        Ok(body) => Json(body).into_response(),
        Err(response) => *response,
    }
}

/// The `/host/resources` body, which the change stream's `host.resources`
/// notice also carries. Samples the host, so call it off the request worker.
pub(super) fn host_resources_json(state: &DashboardState) -> Result<Value, OrbitError> {
    // One pin for both reads: each pin re-stats the registry file and every
    // registered checkout, so pinning twice taxed the poll per workspace.
    let pinned = state.pin();
    let status = state.host_resource_status_pinned(&pinned)?;
    let mut body = to_json(&status)?;
    if let Some(object) = body.as_object_mut() {
        if let Some(Value::Object(limits)) = state.host_provider_limits_pinned(&pinned) {
            object.extend(limits);
        } else {
            for key in ["provider_limits", "provider_pressures", "crew_pressures"] {
                object.insert(key.into(), Value::Null);
            }
        }
    }
    Ok(body)
}

// Settings › Hosts [ORB-14451]. Every route calls the operation `orbit host`
// calls, on the serving host's host file, and answers with the CLI's JSON
// shape and error codes. Probes and file reads run on the blocking pool, and
// each probe has its own federated budget, so an unreachable host never holds
// a worker or another panel. Mutations pass the router's origin guard and are
// governed: like a config write, a host-file edit needs the operator session.

fn probe_by_default() -> bool {
    true
}

/// `GET /api/hosts[?probe=false]`: `orbit host list --json`, read from the
/// last valid host file, plus the error of a newer file that failed to load
/// and whether this session may edit it.
pub(super) async fn list_hosts(
    State(state): State<DashboardState>,
    Query(query): Query<HostListQuery>,
) -> Response {
    host_blocking("host list", move || {
        let pinned = state.hosts();
        let Some(snapshot) = pinned.snapshot else {
            return Ok(match pinned.load_error {
                Some(error) => failure(&error.code, error.message, None),
                None => failure("internal_error", "host file not loaded".into(), None),
            });
        };
        let list = host::list_registered_hosts(
            orbit_cmd::hosts::ports(),
            &snapshot.registry,
            query.probe,
        )?;
        let mut body = to_json(&list)?;
        if let Some(object) = body.as_object_mut() {
            #[cfg(unix)]
            if let Some(path) = state.write_socket()
                && let Some(local) = object
                    .get_mut("hosts")
                    .and_then(Value::as_array_mut)
                    .and_then(|hosts| hosts.iter_mut().find(|row| row["local"] == true))
                    .and_then(Value::as_object_mut)
            {
                local.insert("write_socket".into(), json!(path));
            }
            object.insert("generation".into(), json!(snapshot.generation));
            object.insert("load_error".into(), json!(pinned.load_error));
            object.insert(
                "host_edit".into(),
                action_capability(&DASHBOARD_HOST_EDIT, state.operator_session()),
            );
            object.insert(
                "workspace_register".into(),
                action_capability(&DASHBOARD_WORKSPACE_REGISTER, state.operator_session()),
            );
        }
        Ok(Json(body).into_response())
    })
    .await
}

/// `GET /api/hosts/:host`: `orbit host show --json`, dependents included.
pub(super) async fn show_host(
    State(state): State<DashboardState>,
    UrlPath(host): UrlPath<String>,
) -> Response {
    host_blocking("host show", move || {
        let pinned = state.hosts();
        let Some(snapshot) = pinned.snapshot else {
            return Ok(match pinned.load_error {
                Some(error) => failure(&error.code, error.message, None),
                None => failure("internal_error", "host file not loaded".into(), None),
            });
        };
        let detail =
            host::show_registered_host(orbit_cmd::hosts::ports(), &snapshot.registry, &host)?;
        Ok(Json(to_json(&detail)?).into_response())
    })
    .await
}

fn host_origin(state: &DashboardState) -> DashboardOrigin {
    DashboardOrigin {
        host: state
            .env()
            .hostname()
            .and_then(OsStr::to_str)
            .map(str::to_string),
        session: Some(state.web_session_id().to_string()),
        ..Default::default()
    }
}

/// Run one host edit (authorizing `state.session()` in `host::dashboard_edit`)
/// and leave its `dashboard.operations` row.
fn audited_edit(
    state: &DashboardState,
    root: &Path,
    edit: DashboardHostEdit<'_>,
) -> Result<host::HostChange, OrbitError> {
    host::dashboard_edit(
        orbit_cmd::hosts::ports(),
        root,
        state.env(),
        state.session(),
        host_origin(state),
        edit,
    )
}

/// `POST /api/hosts`: `orbit host add`. The ssh target is validated before
/// any process starts and then only ever passed after `--`.
pub(super) async fn add_host(
    State(state): State<DashboardState>,
    AuthorizedHostJson(body): AuthorizedHostJson<HostAddBody>,
) -> Response {
    host_blocking("host add", move || {
        let root = validated_host_root(state.global_root())?;
        let name = body
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty());
        let change = audited_edit(
            &state,
            &root,
            DashboardHostEdit::Add {
                ssh: &body.ssh,
                name,
            },
        )?;
        Ok((StatusCode::CREATED, Json(to_json(&change)?)).into_response())
    })
    .await
}

/// `PATCH /api/hosts/:host`: `orbit host rename`.
pub(super) async fn rename_host(
    State(state): State<DashboardState>,
    UrlPath(host): UrlPath<String>,
    AuthorizedHostJson(body): AuthorizedHostJson<HostRenameBody>,
) -> Response {
    host_blocking("host rename", move || {
        let root = validated_host_root(state.global_root())?;
        let change = audited_edit(
            &state,
            &root,
            DashboardHostEdit::Rename {
                host: &host,
                name: &body.name,
            },
        )?;
        Ok(Json(to_json(&change)?).into_response())
    })
    .await
}

/// `DELETE /api/hosts/:host[?force=true]`: `orbit host remove [--force]`. A
/// `host_in_use` refusal carries the dependents it names, so the view can
/// list them beside its force confirmation.
pub(super) async fn remove_host(
    State(state): State<DashboardState>,
    UrlPath(host): UrlPath<String>,
    Query(query): Query<HostRemoveQuery>,
) -> Response {
    host_blocking("host remove", move || {
        let root = validated_host_root(state.global_root())?;
        let edit = DashboardHostEdit::Remove {
            host: &host,
            force: query.force,
        };
        match audited_edit(&state, &root, edit) {
            Ok(change) => Ok(Json(to_json(&change)?).into_response()),
            Err(error) if error.host_registry_code() == Some(HostRegistryCode::HostInUse) => {
                let dependents =
                    host::dependents_of(orbit_cmd::hosts::ports().pull_drains, &root, &host)
                        .ok()
                        .flatten()
                        .map(|dependents| to_json(&dependents))
                        .transpose()?;
                Ok(failure(
                    host_error_code(&error),
                    error.to_string(),
                    dependents.map(|dependents| ("dependents", dependents)),
                ))
            }
            Err(error) => Err(error),
        }
    })
    .await
}

pub(super) fn status_for(code: &str) -> StatusCode {
    match code {
        "invalid_input" => StatusCode::BAD_REQUEST,
        "forward_socket_unavailable" => StatusCode::FORBIDDEN,
        "unknown_host" => StatusCode::NOT_FOUND,
        "host_exists"
        | "host_name_conflict"
        | "task_prefix_conflict"
        | "host_is_local"
        | "host_in_use"
        | "host_file_conflict"
        | "host_identity_mismatch"
        | "host_too_old"
        | "ambiguous_destination" => StatusCode::CONFLICT,
        "unreachable_destination" | "outcome_unknown" | "process_timeout" => {
            StatusCode::BAD_GATEWAY
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// `{error, code}`, the CLI's `--json` error object, with the status its code implies.
fn failure(code: &str, message: String, extra: Option<(&str, Value)>) -> Response {
    let mut body = json!({ "error": message, "code": code });
    if let (Some((key, value)), Some(object)) = (extra, body.as_object_mut()) {
        object.insert(key.to_string(), value);
    }
    (status_for(code), Json(body)).into_response()
}

/// The body is deserialized by the extractor straight into the handler's
/// closed request type. A missing, mistyped or unknown field is the CLI's
/// `invalid_input`, not the framework's bare 422; any other rejection (bad
/// syntax, wrong content type, oversized body) keeps the framework's answer.
pub(super) fn parse_body<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, Box<Response>> {
    match body {
        Ok(Json(body)) => Ok(body),
        Err(rejection @ JsonRejection::JsonDataError(_)) => Err(Box::new(failure(
            "invalid_input",
            format!("invalid request body: {}", rejection.body_text()),
            None,
        ))),
        Err(rejection) => Err(Box::new(rejection.into_response())),
    }
}

fn to_json(value: &impl serde::Serialize) -> Result<Value, OrbitError> {
    serde_json::to_value(value)
        .map_err(|error| OrbitError::Execution(format!("serialize host report: {error}")))
}

/// Run a host operation on the blocking pool and answer its error the way
/// the CLI's `--json` does.
async fn host_blocking<F>(label: &'static str, op: F) -> Response
where
    F: FnOnce() -> Result<Response, OrbitError> + Send + 'static,
{
    match tokio::task::spawn_blocking(op).await {
        Ok(Ok(response)) => response,
        Ok(Err(OrbitError::AuthorizationDenied(denial))) => authorization_denied(*denial),
        Ok(Err(error)) => failure(host_error_code(&error), error.to_string(), None),
        Err(join) => failure("internal_error", format!("{label} panicked: {join}"), None),
    }
}

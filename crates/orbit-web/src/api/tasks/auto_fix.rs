//! `/tasks/:id/auto-fix`: the details panel's "Fix PR" action.

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use orbit_core::app::run::Command as RunCommand;
use orbit_core::app::run::TaskAutoFixError;
use serde_json::json;

use crate::api::helpers;
use crate::api::{bad_request, blocking, map_runtime_error, validate_id};
use crate::state::WsCore;
use crate::state::run_read;

/// Whether Fix PR would start a repair of this task's pull request now
/// (`GET /tasks/:id/auto-fix`), so the panel can enable the button or name
/// why it is disabled. Reads the forge once; starts nothing.
///
/// `authorized` reports the operator session's repair authority; without it
/// the forge is not read and `reason` is `not_authorized`.
pub(in crate::api) async fn task_auto_fix_readiness(
    WsCore(runtime): WsCore,
    Path(id): Path<String>,
) -> Response {
    let id = match validate_id(&id) {
        Ok(id) => id.to_string(),
        Err(message) => return bad_request(message),
    };
    match blocking("task auto-fix readiness", move || {
        run_read(&runtime, RunCommand::task_pr_auto_fix_readiness(&id))
    })
    .await
    {
        Ok(readiness) => Json(readiness).into_response(),
        Err(response) => *response,
    }
}

/// Start an out-of-run auto-fix of this task's pull request
/// (`POST /tasks/:id/auto-fix`): the repair an `orbit run auto --auto-fix`
/// drain would start for it, through the same runtime path, with no drain.
///
/// Requires the operator session's auto-fix authority, as `auto_fix` on a
/// dashboard drain does. The resumed delivery keeps its own completion
/// setting; one started with `--complete` is resumed only when the session
/// also holds completion authority. Every refusal is a `409` whose `code` is
/// `task_auto_fix_<reason>`; nothing is started.
pub(in crate::api) async fn start_task_auto_fix(
    WsCore(runtime): WsCore,
    Path(id): Path<String>,
) -> Response {
    let started = helpers::blocking_join("task auto-fix start", move || {
        run_read(
            &runtime,
            RunCommand::start_task_pr_auto_fix(validate_id(&id), Some("dashboard")),
        )
        .unwrap_or_else(|error| Err(TaskAutoFixError::Runtime(error)))
    })
    .await;
    match started {
        Ok(Ok(started)) => Json(started).into_response(),
        Ok(Err(TaskAutoFixError::Refused(refusal))) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": refusal.to_string(),
                "code": refusal.code(),
                "reason": refusal.reason(),
            })),
        )
            .into_response(),
        Ok(Err(TaskAutoFixError::Runtime(error))) => map_runtime_error(error),
        Err(response) => *response,
    }
}

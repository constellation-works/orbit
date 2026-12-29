//! What an open "For you" card says was checked about a held pull request.

use axum::extract::Path;
use axum::response::{IntoResponse, Json, Response};
use orbit_core::app::task::{self, Command, Outcome, Read};

use super::lifecycle::recovery_refusal;
use crate::api::{bad_request, helpers, validate_id};
use crate::state::WsCore;

/// `GET /api/tasks/{id}/awaited-approval` — whether only a person keeps the
/// task's pull request from landing: `awaited` names the pull request and the
/// head that the review accepted and the required checks passed on, or is null.
/// It asks the forge, so a page reads it for one open card and never for a list.
pub(in crate::api) async fn awaited_approval(
    WsCore(core): WsCore,
    Path(id): Path<String>,
) -> Response {
    let id = match validate_id(&id) {
        Ok(id) => id.to_string(),
        Err(message) => return bad_request(message),
    };
    let result = helpers::blocking_join("awaited approval", move || {
        task::exec(&core, Command::Read(Read::AwaitedApproval { id }))
            .and_then(Outcome::into_answer)
    })
    .await;
    match result {
        Ok(Ok(answer)) => Json(answer).into_response(),
        Ok(Err(error)) => recovery_refusal(error, "awaited_approval_unread"),
        Err(response) => *response,
    }
}

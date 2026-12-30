//! What an open "For you" card says was checked about a held pull request.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Json, Response};
use orbit_core::app::task::{self, Command, Outcome, Read};
use std::sync::Arc;

use super::lifecycle::recovery_refusal;
use crate::api::{bad_request, validate_id};
use crate::runtime_memo::AWAITED_APPROVAL_TTL;
use crate::state::{CachedWs, DashboardState};

/// `GET /api/tasks/{id}/awaited-approval` — whether only a person keeps the
/// task's pull request from landing: `awaited` names the pull request and the
/// head that the review accepted and the required checks passed on, or is null.
/// It asks the forge, so a page reads it for one open card and never for a list,
/// and reads that follow within [`AWAITED_APPROVAL_TTL`] share one answer, which
/// keeps the time it was taken at.
pub(in crate::api) async fn awaited_approval(
    State(state): State<DashboardState>,
    ws: CachedWs,
    Path(id): Path<String>,
) -> Response {
    let id = match validate_id(&id) {
        Ok(id) => id.to_string(),
        Err(message) => return bad_request(message),
    };
    let core = Arc::clone(&ws.core);
    let key = id.clone();
    let answer = state
        .awaited_approvals_memo()
        .get_or_compute(ws.runtime(), key, AWAITED_APPROVAL_TTL, move || {
            task::exec(&core, Command::Read(Read::AwaitedApproval { id }))
                .and_then(Outcome::into_answer)
        })
        .await;
    match answer {
        Ok(served) => (served.age_header(), Json(&*served.body)).into_response(),
        Err(error) => recovery_refusal(error, "awaited_approval_unread"),
    }
}

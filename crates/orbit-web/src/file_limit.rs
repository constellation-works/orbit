//! The response for a request that failed because the server ran out of file
//! descriptors. The raw error chain names internal reads a viewer cannot act
//! on, and the condition is the server's, not the view's, so the body says
//! so in plain words and the chain goes to the log.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use serde_json::json;

/// What a view shows in place of the error chain.
const MESSAGE: &str = "The server has too many files open to read this view";

/// The retry advice: descriptors free up as other reads finish.
const REMEDY: &str = "Wait a moment, then reload the page.";

/// `message` as a view may show it inside a larger answer: a short plain
/// reason when it reports a shortage of file descriptors, else unchanged.
pub(crate) fn plain(message: String) -> String {
    if !orbit_common::fs::descriptor::exhausted_in(&message) {
        return message;
    }
    tracing::warn!(
        error = %message,
        "part of a dashboard answer failed: the server is out of file descriptors"
    );
    orbit_common::fs::descriptor::SHORTAGE_REASON.to_string()
}

/// A 503 with a plain `error` and `remedy` when `message` reports that this
/// process or the system ran out of file descriptors (`EMFILE`, `ENFILE`),
/// or reports a refused database open while it still has none to spare;
/// `None` for any other failure. The cause reaches the dashboard only as
/// text: every layer between the failed open and the handler wraps it in
/// prose.
pub(crate) fn response(message: &str) -> Option<Response> {
    if !orbit_common::fs::descriptor::exhausted_in(message) {
        return None;
    }
    tracing::warn!(
        error = %message,
        "dashboard request failed: the server is out of file descriptors"
    );
    Some(
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": MESSAGE,
                "remedy": REMEDY,
                "code": "server_out_of_files",
            })),
        )
            .into_response(),
    )
}

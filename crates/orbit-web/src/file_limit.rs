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

/// A 503 with a plain `error` and `remedy` when `message` reports that this
/// process or the system ran out of file descriptors (`EMFILE`, `ENFILE`),
/// or reports a refused database open while it still has none to spare;
/// `None` for any other failure. The cause reaches the dashboard only as
/// text: every layer between the failed open and the handler wraps it in
/// prose.
pub(crate) fn response(message: &str) -> Option<Response> {
    let exhausted = message.contains("Too many open files")
        || message.contains("os error 24")
        || message.contains("os error 23")
        || (message.contains("unable to open database file") && exhausted_now());
    if !exhausted {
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

/// Whether this process cannot open a descriptor right now. SQLite reports a
/// refused open as `unable to open database file` and drops the errno, so
/// asking the process is the only way to tell an exhausted descriptor table
/// from a missing or unreadable database.
#[cfg(unix)]
fn exhausted_now() -> bool {
    std::fs::File::open("/dev/null")
        .is_err_and(|error| matches!(error.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)))
}

#[cfg(not(unix))]
fn exhausted_now() -> bool {
    false
}

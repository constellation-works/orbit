//! How much read work the dashboard runs at once, and for whom.
//!
//! A handler's work runs on a blocking thread, which nothing can stop once
//! started. Without a limit, a burst of page loads started more reads than the
//! store has database readers, and each kept its place in the reader queue
//! after its client had gone, so the server stayed busy for minutes with
//! answers nobody was waiting for. Two rules bound that:
//!
//! - [`admit`] lets [`MAX_CONCURRENT_READS`] API reads run at once. A further
//!   one waits up to [`ADMISSION_WAIT`] for a place, then gets the plain busy
//!   answer. A read keeps its place until its blocking work has ended, not
//!   just until its client leaves, so the limit counts real work.
//! - Work started through [`spawn_blocking`] learns when its client leaves:
//!   its next wait for a database reader or a shared lock fails at once
//!   ([`orbit_common::fs::lock_wait::while_wanted`]), which ends it.
//!
//! Writes are neither limited nor stopped: once accepted they run to their
//! end. Event and log streams have limits of their own, and a request
//! forwarded to another host is limited there.

use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Json, Response};
use orbit_common::OrbitError;
use orbit_common::fs::lock_wait;
use orbit_common::observability::trace::carry;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;

use crate::state::DashboardState;

/// API reads running at once: as many as the readers the store keeps open on
/// one database, so admitted reads seldom wait for one. A browser opens at
/// most six connections to a host, so one page load fits with room to spare.
pub(crate) const MAX_CONCURRENT_READS: usize = 16;

/// How long a read waits for a place before it is answered as busy.
const ADMISSION_WAIT: Duration = Duration::from_secs(2);

/// Stable code of the busy answer.
pub(crate) const SERVER_BUSY_CODE: &str = "server_busy";

tokio::task_local! {
    /// The admitted read this task is answering.
    static ADMITTED: AdmittedRead;
}

#[derive(Clone)]
struct AdmittedRead {
    /// Shared with the blocking work, so the place is free only after both.
    place: Arc<OwnedSemaphorePermit>,
    /// Set when the request future ends, answered or dropped.
    unwanted: Arc<AtomicBool>,
}

/// Marks the read unwanted when its request future ends. The server drops
/// that future when the client disconnects.
struct MarkUnwanted(Arc<AtomicBool>);

impl Drop for MarkUnwanted {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// The places [`admit`] hands out, one set per server.
pub(crate) fn read_places() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(MAX_CONCURRENT_READS))
}

/// Middleware: run an API read in one of the server's places, or answer busy.
pub(crate) async fn admit(
    State(state): State<DashboardState>,
    request: Request,
    next: Next,
) -> Response {
    // A handler that dispatches further reads through the router already has
    // a place; taking more could leave every place waiting for another.
    let nested = ADMITTED.try_with(|_| ()).is_ok();
    if nested || !is_limited(request.method(), request.uri().path()) {
        return next.run(request).await;
    }
    let places = Arc::clone(state.read_places());
    let Ok(Ok(place)) = tokio::time::timeout(ADMISSION_WAIT, places.acquire_owned()).await else {
        tracing::warn!(
            limit = MAX_CONCURRENT_READS,
            "dashboard read refused: every place for one stayed busy"
        );
        return busy_response();
    };
    let unwanted = Arc::new(AtomicBool::new(false));
    let _mark = MarkUnwanted(Arc::clone(&unwanted));
    let admitted = AdmittedRead {
        place: Arc::new(place),
        unwanted,
    };
    ADMITTED.scope(admitted, next.run(request)).await
}

/// `path` is relative to the API root.
fn is_limited(method: &Method, path: &str) -> bool {
    matches!(*method, Method::GET | Method::HEAD)
        && !matches!(path, "/log/stream" | "/events/stream")
        && !path.starts_with("/on/")
        && !path.starts_with("/on-id/")
}

/// Run a request's blocking work. For an admitted read it holds the read's
/// place until it ends and stops at its next wait once the client has left;
/// for any other request it is a plain blocking task.
pub(crate) fn spawn_blocking<T, F>(op: F) -> JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    match ADMITTED.try_with(Clone::clone) {
        Ok(AdmittedRead { place, unwanted }) => spawn_unlimited(move || {
            let _place = place;
            lock_wait::while_wanted(unwanted, op)
        }),
        Err(_) => spawn_unlimited(op),
    }
}

/// Run a request's blocking work outside the limit on reads, for work that
/// must run to its end or has a limit of its own. The work keeps the
/// request's trace, as all blocking work of a request must.
pub(crate) fn spawn_unlimited<T, F>(op: F) -> JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(carry(op))
}

/// The busy or out-of-files answer for `error`, when it is one of those: the
/// condition is the server's and passes, so the view says that rather than
/// naming the read that met it.
pub(crate) fn shortage_response(error: &OrbitError) -> Option<Response> {
    if matches!(error, OrbitError::StorageLockBusy { .. }) {
        tracing::warn!(%error, "dashboard request failed: the store is busy");
        return Some(busy_response());
    }
    crate::file_limit::response(&error.to_string())
}

/// A 503 that says the server is busy and when to try again.
pub(crate) fn busy_response() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, HeaderValue::from_static("2"))],
        Json(json!({
            "error": "The server is busy with other requests",
            "remedy": "Wait a moment, then reload the page.",
            "code": SERVER_BUSY_CODE,
        })),
    )
        .into_response()
}

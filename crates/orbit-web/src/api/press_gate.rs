//! The press gate and the ticket exchange.
//!
//! On a dashboard started with `--operator`, the gate checks every request
//! with an unsafe method for a press token. It sits beside the origin guard,
//! in front of every route but the exchange itself.
//!
//! The gate ships observing: it runs the check and refuses nothing, so no
//! browser loses its buttons before every way to enrol one exists. Only the
//! `test-support` hook makes it refuse. A write that arrived on the owner-only
//! forward socket (`AuthenticatedForward`) passes with no token.

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Json, Response};
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use super::helpers::{blocking, blocking_join};
use crate::press_binding::{PRESS_TOKEN_HEADER, PressKey};
use crate::state::DashboardState;

/// What a refusal tells the operator to run.
const REMEDY: &str =
    "Run `orbit web open` on the host that serves this dashboard to enrol this browser.";

/// Whether the gate refuses. Off in every shipped build: nothing but the
/// `test-support` hook sets it.
static ENFORCING: AtomicBool = AtomicBool::new(false);

/// The body of `POST /api/session`.
#[derive(Deserialize)]
pub(super) struct TicketTrade {
    ticket: String,
}

/// Why a write carries no valid press token.
#[derive(Clone, Copy)]
enum Unpressed {
    /// The request has no token header, or more than one.
    NoToken,
    /// The token was not minted under this host's press key.
    BadToken,
    /// This server has no readable press key, so no token can be valid.
    NoKey,
}

impl Unpressed {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoToken => "no_token",
            Self::BadToken => "bad_token",
            Self::NoKey => "no_key",
        }
    }
}

/// Make the gate refuse for the rest of this process.
#[cfg(feature = "test-support")]
pub(crate) fn enforce() {
    ENFORCING.store(true, Ordering::Relaxed);
}

/// Check an unsafe request to an operator dashboard for a press token.
pub(super) async fn require_press_token(
    State(state): State<DashboardState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if !state.operator_session()
        || !is_unsafe(request.method())
        || request
            .extensions()
            .get::<super::write_caller::AuthenticatedForward>()
            .is_some()
    {
        return next.run(request).await;
    }
    let Some(unpressed) = unpressed(&state, request.headers()).await else {
        return next.run(request).await;
    };
    if ENFORCING.load(Ordering::Relaxed) {
        return press_token_required();
    }
    tracing::debug!(
        method = %request.method(),
        path = request.uri().path(),
        reason = unpressed.as_str(),
        "press gate would refuse this write; it is not enforcing yet"
    );
    next.run(request).await
}

/// `POST /api/session`: trade a ticket for a press token. Behind the origin
/// guard and outside the press gate, since a browser has no token before it.
pub(super) async fn trade_ticket(
    State(state): State<DashboardState>,
    Json(trade): Json<TicketTrade>,
) -> Response {
    let Some(dir) = state.press_dir().map(PathBuf::from) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "this dashboard takes no press tokens",
                "code": "press_unavailable",
                "remedy": "Start the dashboard with `orbit web serve --operator`.",
            })),
        )
            .into_response();
    };
    let traded = blocking("press ticket trade", move || {
        let Some(key) = PressKey::load(&dir)? else {
            return Ok(None);
        };
        key.trade(&dir, &trade.ticket)
    })
    .await;
    match traded {
        Ok(Some(token)) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "token": token })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "this ticket is used, expired or not from this host",
                "code": "press_ticket_refused",
                "remedy": REMEDY,
            })),
        )
            .into_response(),
        Err(response) => *response,
    }
}

/// Why `headers` carry no valid press token, or `None` when they do. The key
/// is read for each check, so replacing it ends its tokens on a running
/// server.
async fn unpressed(state: &DashboardState, headers: &HeaderMap) -> Option<Unpressed> {
    let mut tokens = headers.get_all(PRESS_TOKEN_HEADER).iter();
    let (Some(token), None) = (tokens.next(), tokens.next()) else {
        return Some(Unpressed::NoToken);
    };
    let Ok(token) = token.to_str().map(str::to_owned) else {
        return Some(Unpressed::BadToken);
    };
    let Some(dir) = state.press_dir().map(PathBuf::from) else {
        return Some(Unpressed::NoKey);
    };
    let checked = blocking_join("press token check", move || {
        PressKey::load(&dir).map(|key| key.map(|key| key.admits_token(&token)))
    })
    .await;
    match checked {
        Ok(Ok(Some(true))) => None,
        Ok(Ok(Some(false))) => Some(Unpressed::BadToken),
        Ok(Ok(None)) => Some(Unpressed::NoKey),
        Ok(Err(error)) => {
            tracing::warn!(%error, "the press key is unreadable; no press token can be checked");
            Some(Unpressed::NoKey)
        }
        Err(_) => Some(Unpressed::NoKey),
    }
}

fn is_unsafe(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

fn press_token_required() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "error": "this browser is not enrolled to write on this dashboard: run \
                      `orbit web open` on the host that serves it",
            "code": "press_token_required",
            "remedy": REMEDY,
        })),
    )
        .into_response()
}

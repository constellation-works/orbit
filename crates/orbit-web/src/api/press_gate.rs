//! The press gate, the ticket exchange and "Add a browser".
//!
//! The gate refuses every request with an unsafe method that carries no valid
//! press token, on every dashboard: `--operator` decides what an enrolled
//! browser may do, never whether it must enrol. The gate sits beside the origin
//! guard, in front of every route but the exchange itself. A write that arrived
//! on the owner-only forward socket (`AuthenticatedForward`) passes with no
//! token.
//!
//! An enrolled browser mints a ticket for another one at
//! `POST /api/session/ticket`, behind the gate: a URL and the code a phone
//! scans for it.

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Json, Response};
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;

use super::helpers::{blocking, blocking_join};
use crate::press_binding::{PRESS_TOKEN_HEADER, PressKey, TICKET_LIFETIME_SECS};
use crate::state::DashboardState;

/// What a refusal tells the operator to do.
const REMEDY: &str = "Enrol this browser: run `orbit web open` on the host that serves this \
                      dashboard, or use Add a browser under Fleet › Remote access in a browser \
                      already enrolled.";

/// Modules of light margin around a scannable code, as the QR standard asks.
const QR_QUIET_ZONE: i32 = 4;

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
    /// This server cannot read its press key, so it cannot tell whether the
    /// token is valid. The write is refused, but the token stands.
    Unverifiable,
    /// This server started without a readable press key. It reads the key only
    /// at start, so it cannot check a token until it restarts. The token stands.
    UnverifiableUntilRestart,
}

impl Unpressed {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoToken => "no_token",
            Self::BadToken => "bad_token",
            Self::Unverifiable => "unverifiable",
            Self::UnverifiableUntilRestart => "unverifiable_until_restart",
        }
    }
}

/// Check an unsafe request for a press token.
pub(super) async fn require_press_token(
    State(state): State<DashboardState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if !is_unsafe(request.method())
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
    tracing::debug!(
        method = %request.method(),
        path = request.uri().path(),
        reason = unpressed.as_str(),
        "press gate refused a write"
    );
    match unpressed {
        Unpressed::Unverifiable => press_verification_unavailable(),
        Unpressed::UnverifiableUntilRestart => press_key_unreadable_at_start(),
        Unpressed::NoToken | Unpressed::BadToken => press_token_required(),
    }
}

/// `POST /api/session`: trade a ticket for a press token. Behind the origin
/// guard and outside the press gate, since a browser has no token before it.
pub(super) async fn trade_ticket(
    State(state): State<DashboardState>,
    Json(trade): Json<TicketTrade>,
) -> Response {
    let Some(dir) = state.press_dir().map(PathBuf::from) else {
        return press_unavailable();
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

/// `POST /api/session/ticket`: a ticket that enrols another browser, for an
/// enrolled one to show as a URL and as a code to scan. Behind the press
/// gate, so only an enrolled browser, or another host's dashboard over the
/// forward socket, gets one.
///
/// The URL names a trusted host: the one the request came through, or else
/// the first in `machine.web.trusted_hosts`. A host with none gets this
/// server's loopback address, which opens only on this machine.
pub(super) async fn mint_ticket(
    State(state): State<DashboardState>,
    headers: HeaderMap,
) -> Response {
    let Some(dir) = state.press_dir().map(PathBuf::from) else {
        return press_unavailable();
    };
    let requested = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .and_then(|host| host.parse::<axum::http::uri::Authority>().ok())
        .map(|authority| authority.host().to_ascii_lowercase());
    let minted = blocking("press ticket mint", move || {
        let Some((dashboard, trusted_host)) = ticket_origin(&state, requested) else {
            return Ok(None);
        };
        let key = PressKey::load(&dir)?.ok_or_else(|| {
            orbit_common::OrbitError::PolicyDenied("press key: this host has none".to_string())
        })?;
        let url = crate::browser_launch::ticket_url(&dashboard, &key.ticket()?);
        let code = qr_path(&url)?;
        Ok(Some((dashboard, trusted_host, url, code)))
    })
    .await;
    match minted {
        Ok(None) => press_unavailable(),
        Ok(Some((dashboard, trusted_host, url, (size, path)))) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "url": url,
                "dashboard": dashboard,
                "trusted_host": trusted_host,
                "expires_in_seconds": TICKET_LIFETIME_SECS,
                "qr": { "size": size, "path": path },
            })),
        )
            .into_response(),
        Err(response) => *response,
    }
}

/// The origin a minted ticket opens, and the trusted host it names: the
/// request's own Host when it is trusted, else the first trusted host, else
/// this server's loopback address with no trusted host.
fn ticket_origin(
    state: &DashboardState,
    requested: Option<String>,
) -> Option<(String, Option<String>)> {
    let access = state.remote_access();
    let trusted = access.trusted_hosts();
    let named = requested
        .filter(|name| trusted.admits_host(name))
        .or_else(|| trusted.hosts().next().map(str::to_owned));
    match named {
        Some(name) => Some((format!("https://{name}"), Some(name))),
        None => access
            .bound_addr()
            .map(|bound| (format!("http://{bound}"), None)),
    }
}

/// `text` as a QR code: its side in modules, quiet zone included, and an SVG
/// path that draws each run of dark modules as one rectangle.
fn qr_path(text: &str) -> Result<(i32, String), orbit_common::OrbitError> {
    let code =
        qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).map_err(|_| {
            orbit_common::OrbitError::InvalidInput(
                "the ticket URL is too long for a scannable code".to_string(),
            )
        })?;
    let size = code.size();
    let mut path = String::new();
    for y in 0..size {
        let mut x = 0;
        while x < size {
            if !code.get_module(x, y) {
                x += 1;
                continue;
            }
            let start = x;
            while x < size && code.get_module(x, y) {
                x += 1;
            }
            path.push_str(&format!(
                "M{} {}h{}v1h-{}z",
                start + QR_QUIET_ZONE,
                y + QR_QUIET_ZONE,
                x - start,
                x - start
            ));
        }
    }
    Ok((size + 2 * QR_QUIET_ZONE, path))
}

/// Why `headers` carry no valid press token, or `None` when they do. The key
/// is read for each check, so replacing it ends its tokens on a running
/// server. A key that cannot be read, or a check that fails to run, is
/// `Unverifiable`, not `BadToken`: the token was not found wanting.
async fn unpressed(state: &DashboardState, headers: &HeaderMap) -> Option<Unpressed> {
    let mut tokens = headers.get_all(PRESS_TOKEN_HEADER).iter();
    let (Some(token), None) = (tokens.next(), tokens.next()) else {
        return Some(Unpressed::NoToken);
    };
    let Ok(token) = token.to_str().map(str::to_owned) else {
        return Some(Unpressed::BadToken);
    };
    let Some(dir) = state.press_dir().map(PathBuf::from) else {
        // The press dir is set only at boot, and only when the key loaded.
        return Some(Unpressed::UnverifiableUntilRestart);
    };
    let checked = blocking_join("press token check", move || {
        PressKey::load(&dir).map(|key| key.map(|key| key.admits_token(&token)))
    })
    .await;
    match checked {
        Ok(Ok(Some(true))) => None,
        Ok(Ok(Some(false))) => Some(Unpressed::BadToken),
        Ok(Ok(None)) => Some(Unpressed::Unverifiable),
        Ok(Err(error)) => {
            tracing::warn!(%error, "the press key is unreadable; no press token can be checked");
            Some(Unpressed::Unverifiable)
        }
        Err(_) => Some(Unpressed::Unverifiable),
    }
}

fn is_unsafe(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

fn press_unavailable() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": "this dashboard cannot enrol a browser: it started without a readable \
                      press key",
            "code": "press_unavailable",
            "remedy": "Repair the press key under .orbit/run on the dashboard's host, or replace \
                       it with `orbit web open --reset` there, then restart the dashboard.",
        })),
    )
        .into_response()
}

fn press_token_required() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "error": "this browser is not enrolled to write here: run `orbit web open` on the \
                      dashboard's host, or use Add a browser from an enrolled one",
            "code": "press_token_required",
            "remedy": REMEDY,
        })),
    )
        .into_response()
}

/// The write is refused because this server cannot check the token, not
/// because the token is wrong. A distinct code and status keep the browser
/// from dropping an enrolment that works again once the key is readable.
fn press_verification_unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "error": "this dashboard cannot check press tokens right now: its press key is \
                      unreadable. Your enrolment is kept; try the write again shortly",
            "code": "press_verification_unavailable",
            "remedy": "Check the press key under .orbit/run on the dashboard's host, or run \
                       `orbit web open --reset` there and enrol again.",
        })),
    )
        .into_response()
}

/// The write is refused because this server started without a readable press
/// key. It reads the key only at start, so a retry cannot succeed until a
/// restart: the remedy says so. The code and status match
/// `press_verification_unavailable`, so the browser keeps its enrolment.
fn press_key_unreadable_at_start() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "error": "this dashboard cannot check press tokens: it started without a readable \
                      press key, and it reads that key only at start. Your enrolment is kept \
                      if the key is unchanged.",
            "code": "press_verification_unavailable",
            "remedy": "Repair the press key under .orbit/run on the dashboard's host, or replace \
                       it with `orbit web open --reset` there (this signs every browser out), \
                       then restart the dashboard.",
        })),
    )
        .into_response()
}

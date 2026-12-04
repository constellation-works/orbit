//! HTTP adapter for the audit denials report.

use axum::extract::Query;
use axum::response::{IntoResponse, Json, Response};
use orbit_core::app::audit::{Command, DenialKind, Outcome, exec};

use super::{DEFAULT_SUMMARY_WINDOW, DenialsQuery, bad_request, map_runtime_error};
use crate::parse::parse_since;
use crate::state::WsCore;

const DENIAL_SCAN_LIMIT: usize = 1000;

pub(super) async fn list_denials(WsCore(core): WsCore, Query(q): Query<DenialsQuery>) -> Response {
    let raw_since = q.since.as_deref().unwrap_or(DEFAULT_SUMMARY_WINDOW);
    let since = match parse_since(raw_since) {
        Ok(ts) => Some(ts),
        Err(e) => return map_runtime_error(e),
    };
    let kind = q
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let kind = match kind.as_deref() {
        None => None,
        Some("fs") => Some(DenialKind::Fs),
        Some("tool") => Some(DenialKind::Tool),
        Some(value) => {
            return bad_request(format!(
                "kind must be 'fs', 'tool', or omitted; got '{value}'"
            ));
        }
    };
    let profile_filter = q
        .profile
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let agent_filter = q
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    match super::blocking("denials listing", move || {
        let Outcome::Denials(report) = exec(
            &core,
            Command::Denials {
                since,
                kind,
                profile_filter,
                agent_filter,
                scan_limit: DENIAL_SCAN_LIMIT,
            },
        )?
        else {
            unreachable!("audit denials returned an unrelated outcome");
        };
        Ok(report)
    })
    .await
    {
        Ok(report) => Json(report).into_response(),
        Err(response) => *response,
    }
}

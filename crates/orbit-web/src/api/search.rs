//! Lexical search over the dashboard HTTP API.

use axum::extract::RawQuery;
use axum::response::{IntoResponse, Json, Response};
use orbit_common::OrbitError;
use orbit_core::Core;
use orbit_core::app::search::{
    self, Command, GlobalSearchKind, GlobalSearchResponse, Outcome, SearchRequest,
    SearchRequestProfile,
};
use std::str::FromStr;

use super::{bad_request, blocking, non_empty_string};
use crate::state::WsCore;

pub(super) async fn search(WsCore(runtime): WsCore, RawQuery(raw): RawQuery) -> Response {
    let request = match parse_search_query(raw.as_deref()) {
        Ok(request) => request,
        Err(message) => return bad_request(message),
    };
    match blocking("search", move || dashboard_search(&runtime, request)).await {
        Ok(response) => Json(response).into_response(),
        Err(response) => *response,
    }
}

pub(super) fn dashboard_search(
    core: &Core,
    request: SearchRequest,
) -> Result<GlobalSearchResponse, OrbitError> {
    let Outcome::DashboardSearch(response) = search::exec(core, Command::DashboardSearch(request))?
    else {
        return Err(OrbitError::Execution(
            "expected dashboard search results".into(),
        ));
    };
    Ok(response)
}

/// Decode the raw `/api/search` query string, accepting repeated and
/// comma-separated filters. Limit capping, defaults and the retired
/// `hybrid`/`semantic` refusal are the core Http profile's policy.
pub(super) fn parse_search_query(raw: Option<&str>) -> Result<SearchRequest, String> {
    let mut request = SearchRequest::default();

    for (key, value) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
        if let Some(message) = SearchRequestProfile::Http.http_retired_parameter(key.as_ref()) {
            return Err(message);
        }
        match key.as_ref() {
            "query" | "q" => request.query = non_empty_string(&value),
            "kind" => {
                request.kind = GlobalSearchKind::from_str(&value)?;
            }
            "limit" => {
                request.limit = Some(value.parse::<usize>().map_err(|_| {
                    format!("invalid limit `{value}`; expected a non-negative integer")
                })?);
            }
            "tag" | "tags" => append_csv(&mut request.tags, &value),
            "all" => request.all = parse_bool("all", &value)?,
            "status" | "statuses" => append_csv(&mut request.status, &value),
            "path" => request.path = non_empty_string(&value),
            "scope" => request.scope = non_empty_string(&value),
            "origin" => request.origin = non_empty_string(&value),
            "applies_to" => request.applies_to = non_empty_string(&value),
            "offset" => {
                request.offset = value.parse().map_err(|_| {
                    format!("invalid offset `{value}`; expected a non-negative integer")
                })?
            }
            // `workspace` is consumed by the Ws extractor. Ignore unknown
            // query keys like the other dashboard GET endpoints do.
            _ => {}
        }
    }

    Ok(request)
}

fn append_csv(target: &mut Vec<String>, raw: &str) {
    target.extend(
        raw.split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned),
    );
}

fn parse_bool(field: &str, raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(format!(
            "invalid {field} `{raw}`; expected true, false, 1, or 0"
        )),
    }
}

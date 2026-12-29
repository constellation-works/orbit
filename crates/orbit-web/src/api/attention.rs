//! Dashboard Attention API (operator acts §9, stage 6):
//!
//! - `GET /api/attention?workspace=<id|all>[&awaits=<party>]` runs the same
//!   `orbit.attention` read as the CLI — including federated fan-out to every other registered
//!   host via [`orbit_cmd::hosts::attention_read`] — and returns the exact
//!   envelope (`items`, `counts`, `hosts`, `degraded`, `acknowledged`,
//!   `message`) with each item's `next` (and `also`) annotated with
//!   `writes: true | false` from this host's tool registry. With `awaits` it
//!   returns that party's items, up to the largest page, and summarizes the
//!   `others`.
//! - `GET /api/attention/items/{id}/next?kind=<kind>[&also=<index>]` derives
//!   the single workspace + single kind fresh and returns the §3.1 card of
//!   the item's write call.
//! - `POST /api/attention/items/{id}/next/run` is the governed dashboard
//!   operation `attention.next_run` (operator session required): core derives
//!   the item fresh, refuses any call that changed since the card was read,
//!   fills `needs`, and makes the call once as the operator through the same
//!   guarded tool entry an approved act's apply uses.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use orbit_common::OrbitError;
use orbit_core::Core;
use orbit_core::app::attention;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

use super::helpers::blocking_join;
use super::routines::dashboard_caller;
use super::{OptionalJson, bad_request, map_runtime_error, validate_id};
use crate::state::{DashboardState, WsCore};

/// The refusal code of an attention next step that cannot be shown or run now.
const REFUSED: &str = "attention_next_refused";

/// Query string of `GET /api/attention`.
#[derive(Debug, Default, Deserialize)]
pub(super) struct AttentionListQuery {
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    awaits: Option<String>,
}

/// Query string of `GET /api/attention/items/{id}/next`.
#[derive(Debug, Default, Deserialize)]
pub(super) struct AttentionNextCardQuery {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    also: Option<usize>,
}

/// Body of `POST /api/attention/items/{id}/next/run`: the call the card
/// showed, plus the inputs the step `needs`, typed at the press.
#[derive(Debug, Default, Deserialize)]
pub(super) struct AttentionNextRunBody {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    also: Option<usize>,
    #[serde(default)]
    tool: String,
    #[serde(default)]
    input: Value,
    #[serde(default)]
    values: BTreeMap<String, String>,
}

/// Pick one active local [`Core`] from `state` to read the tool registry
/// when annotating `writes` on the returned attention envelope.
fn registry_core(state: &DashboardState, workspace: Option<&str>) -> Option<Arc<Core>> {
    let pinned = state.pin();
    if let Some(id) = workspace.filter(|id| !id.is_empty() && *id != "all")
        && let Ok(core) = pinned.core_for(id)
    {
        return Some(core);
    }
    if let Some(default_id) = pinned.default_workspace()
        && let Ok(core) = pinned.core_for(default_id)
    {
        return Some(core);
    }
    for entry in pinned.entries() {
        if entry.active
            && let Ok(core) = pinned.core_for(&entry.id)
        {
            return Some(core);
        }
    }
    None
}

/// `GET /api/attention?workspace=<id|all>` — run `orbit.attention` for the
/// selected workspace or all workspaces, including other registered hosts.
pub(super) async fn list_attention(
    State(state): State<DashboardState>,
    Query(query): Query<AttentionListQuery>,
) -> Response {
    let global_root = state.global_root().to_path_buf();
    let env = state.env().clone();
    let operator = state.operator_session();
    let workspace = query
        .workspace
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let awaits = query.awaits;
    let result = blocking_join("attention read", move || {
        let mut envelope = orbit_cmd::hosts::attention_read(
            &global_root,
            &env,
            workspace.as_deref(),
            awaits.as_deref(),
            operator,
        )?;
        if let Some(core) = registry_core(&state, workspace.as_deref()) {
            attention::annotate_next_writes(&core, &mut envelope)?;
        }
        Ok(envelope)
    })
    .await;
    match result {
        Ok(Ok(envelope)) => Json(envelope).into_response(),
        Ok(Err(error)) => map_runtime_error(error),
        Err(response) => *response,
    }
}

/// `GET /api/attention/items/{id}/next?kind=<kind>[&also=<index>]` — the §3.1
/// card of the item's write call as it reads now.
pub(super) async fn next_card(
    WsCore(core): WsCore,
    Path(id): Path<String>,
    Query(query): Query<AttentionNextCardQuery>,
) -> Response {
    let id = match validate_id(&id) {
        Ok(id) => id.to_string(),
        Err(message) => return bad_request(message),
    };
    let Some(kind) = query
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
    else {
        return bad_request("query parameter `kind` is required".to_string());
    };
    let also = query.also;
    let result = blocking_join("attention next card", move || {
        attention::exec(
            &core,
            attention::Command::NextCard {
                item_id: id,
                kind,
                also,
            },
        )
    })
    .await;
    next_press_response(result)
}

/// `POST /api/attention/items/{id}/next/run` — make the item's next-step
/// write call once as the operator when it still matches the card shown.
pub(super) async fn run_next(
    State(state): State<DashboardState>,
    WsCore(core): WsCore,
    Path(id): Path<String>,
    body: Result<OptionalJson<AttentionNextRunBody>, Response>,
) -> Response {
    let OptionalJson(body) = match body {
        Ok(body) => body,
        Err(response) => return response,
    };
    let id = match validate_id(&id) {
        Ok(id) => id.to_string(),
        Err(message) => return bad_request(message),
    };
    let origin = dashboard_caller(&state, None, "");
    let result = blocking_join("attention next run", move || {
        attention::exec(
            &core,
            attention::Command::RunNext {
                item_id: id,
                kind: body.kind,
                also: body.also,
                tool: body.tool,
                input: body.input,
                values: body.values,
                origin,
            },
        )
    })
    .await;
    next_press_response(result)
}

fn next_press_response(
    result: Result<Result<attention::Outcome, OrbitError>, Box<Response>>,
) -> Response {
    match result {
        Ok(Ok(attention::Outcome::NextPress(answer))) => Json(answer).into_response(),
        Ok(Ok(_)) => map_runtime_error(OrbitError::Execution(
            "attention answered another outcome".to_string(),
        )),
        Ok(Err(error)) => match error {
            OrbitError::InvalidInput(message) => (
                StatusCode::CONFLICT,
                Json(json!({ "error": message, "code": REFUSED })),
            )
                .into_response(),
            other => map_runtime_error(other),
        },
        Err(response) => *response,
    }
}

//! Human decision requests: the workspace's request list, one request's
//! read, and the operator's answer action.
//!
//! Listing mirrors `orbit.decision` action `list`; answering goes through the same
//! core apply step as `orbit decision answer`
//! (`answer_decision_request_as_human`), so a dashboard click and a CLI
//! answer land identically — as the human writer, with the request then
//! reading `answered`. A stale answer is refused by core and changes
//! nothing.

use crate::state::run_read;
use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Json, Response};
use orbit_common::OrbitError;
use orbit_common::governance::authorization::{
    DASHBOARD_PLUGIN_PAGE_ACTION, DASHBOARD_RESIDENT_WRITE, DASHBOARD_SCRIPT_GRANT,
};
use orbit_core::app::run::Command as RunCommand;
use orbit_core::app::task::{DashboardAction, DecisionListQuery, Outcome};
use orbit_types::task::DecisionGate;
use serde::Deserialize;
use serde_json::json;

use super::routines::{authorization_denied, authorized_caller};
use super::tasks::human_comment_author;
use super::{bad_request, blocking, non_empty_string, server_error};
use crate::state::{DashboardState, Ws, WsCore};

/// Body of `POST /api/decisions/:id/answer`.
#[derive(Debug, Default, Deserialize)]
pub(super) struct DecisionAnswerBody {
    /// The chosen answer id, one of the request's allowed answers.
    #[serde(default)]
    answer: Option<String>,
    /// Evidence or note kept with the answer.
    #[serde(default)]
    note: Option<String>,
    /// Requested human author label; sanitized like a comment author.
    #[serde(default)]
    author: Option<String>,
}

/// Parse the query string of `GET /api/decisions`: `state` and `gate`
/// repeat or comma-separate, `task_id`, `topic`, `q`, `projection`,
/// `limit`, `offset` and `include_closed` take one value, and other keys
/// (such as `workspace`) are ignored. Value checks are core's.
fn decision_list_query(raw: Option<&str>) -> Result<DecisionListQuery, String> {
    let mut query = DecisionListQuery::default();
    let count = |key: &str, value: &str| {
        value
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("{key} must be a non-negative integer"))
    };
    let text = |value: &str| Some(value.trim().to_string()).filter(|value| !value.is_empty());
    for (key, value) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
        let list = || {
            value
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        match key.as_ref() {
            "state" => query.states.extend(list()),
            "gate" => query.gates.extend(list()),
            "task_id" => query.task_id = text(&value),
            "topic" => query.topic = text(&value),
            "q" => query.q = text(&value),
            "projection" => query.projection = text(&value),
            "limit" => query.limit = Some(count("limit", &value)?),
            "offset" => query.offset = Some(count("offset", &value)?),
            "include_closed" => {
                query.include_closed = match value.trim() {
                    "true" => true,
                    "false" | "" => false,
                    _ => return Err("include_closed must be true or false".to_string()),
                }
            }
            _ => {}
        }
    }
    Ok(query)
}

/// `GET /api/decisions` — decision requests across the workspace, with the
/// filters, paging and projection of `orbit.decision` action `list`.
pub(super) async fn list_decisions(Ws(runtime): Ws, RawQuery(raw): RawQuery) -> Response {
    let query = match decision_list_query(raw.as_deref()) {
        Ok(query) => query,
        Err(message) => return bad_request(message),
    };
    match blocking("decision list", move || {
        run_read(&runtime, RunCommand::decision_requests(query))
    })
    .await
    {
        Ok(value) => Json(value).into_response(),
        Err(response) => *response,
    }
}

/// `GET /api/decisions/{id}` — one request as `orbit.decision` action `show`
/// serves it: the record, its effective state and its resolution. Read-only;
/// an unknown id is a 404.
pub(super) async fn show_decision(Ws(runtime): Ws, Path(id): Path<String>) -> Response {
    match blocking("decision show", move || {
        run_read(&runtime, RunCommand::decision_request_shown(&id))
    })
    .await
    {
        Ok(value) => Json(value).into_response(),
        Err(response) => *response,
    }
}

/// `POST /api/decisions/:id/answer` — apply one allowed answer as the
/// human operator. A `script_grant` answer writes a script grant and a
/// `resident_authority` answer widens a resident, so each takes the same
/// operator session as the Scripts or Residents view's own action. A
/// `plugin_request` answer runs the plugin's apply tool at operator ceiling,
/// so it takes the operator session a plugin page action does.
pub(super) async fn answer_decision(
    State(state): State<DashboardState>,
    headers: axum::http::HeaderMap,
    Ws(runtime): Ws,
    Path(id): Path<String>,
    Json(body): Json<DecisionAnswerBody>,
) -> Response {
    let Some(answer) = body.answer.as_deref().and_then(non_empty_string) else {
        return bad_request("answer must not be empty".to_string());
    };
    let note = body.note.as_deref().and_then(non_empty_string);
    let author = human_comment_author(body.author.as_deref());
    let reader = std::sync::Arc::clone(&runtime);
    let lookup = id.clone();
    let (gate, existing_task_id) = match blocking("decision lookup", move || {
        Ok(run_read(&reader, RunCommand::decision_request(&lookup))?
            .map(|request| (Some(request.gate), Some(request.task_id)))
            .unwrap_or((None, None)))
    })
    .await
    {
        Ok(found) => found,
        Err(response) => return *response,
    };
    // An answer that writes authority takes the operator session of the
    // view that grants it: a script grant, or a resident's widening. A
    // plugin request's answer runs a plugin tool with the operator's
    // authority, like a plugin page action.
    let governed = match gate {
        Some(DecisionGate::ScriptGrant) => Some(&DASHBOARD_SCRIPT_GRANT),
        Some(DecisionGate::ResidentAuthority) => Some(&DASHBOARD_RESIDENT_WRITE),
        Some(DecisionGate::PluginRequest) => Some(&DASHBOARD_PLUGIN_PAGE_ACTION),
        _ => None,
    };
    if let Some(governed) = governed
        && let Err(denial) = authorized_caller(governed, state.operator_session())
    {
        return authorization_denied(denial);
    }
    let mut meta = super::tasks::WebTaskMutationMeta::new(
        &state,
        &headers,
        "decision_answer",
        existing_task_id,
        json!({ "decision_id": id, "answer": answer }),
    );
    meta.role = Some(author.clone());
    let WsCore(core) = WsCore::over(&runtime, state.session());
    match blocking("decision answer", move || {
        super::tasks::run_audited_web_task_mutation(
            &core,
            meta,
            DashboardAction::AnswerDecision {
                id,
                answer,
                note,
                author,
            },
        )
        .and_then(Outcome::into_decision_request)
    })
    .await
    {
        Ok(request) => match serde_json::to_value(&request) {
            Ok(value) => Json(json!({ "request": value })).into_response(),
            Err(error) => server_error(OrbitError::Execution(format!(
                "serialize decision request: {error}"
            ))),
        },
        Err(response) => *response,
    }
}

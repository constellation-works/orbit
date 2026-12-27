//! Human decision requests: the workspace's request list, one request's
//! read, and the operator's answer action.
//!
//! Listing mirrors `orbit.decision` action `list`; answering goes through the same
//! core apply step as `orbit decision answer`
//! (`answer_decision_request_as_human`), so a dashboard click and a CLI
//! answer land identically — as the human writer, with the request then
//! reading `answered`. A stale answer is refused by core and changes
//! nothing.

use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Json, Response};
use orbit_common::OrbitError;
use orbit_core::app::run::Command as RunCommand;
use orbit_core::app::task::{
    DashboardAction, DecisionListQuery, Outcome, dashboard_answer_operation,
};
use orbit_types::task::DecisionGate;
use serde::Deserialize;
use serde_json::{Value, json};

use super::routines::action_capability;
use super::tasks::human_comment_author;
use super::{bad_request, blocking, non_empty_string, server_error};
use crate::state::run_read;
use crate::state::{CachedWs, DashboardState, Ws};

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

/// Parse the query string of `GET /api/decisions`.
///
/// `state` and `gate` repeat or comma-separate, and a blank entry is
/// refused so an empty filter cannot widen the list. `task_id`, `topic`,
/// `q`, `projection`, `limit`, `offset` and `include_closed` take one
/// value: a blank or a repeat is refused, so a blank `task_id` is not read
/// as the whole workspace and a blank `include_closed` is not false.
/// Other keys, such as `workspace`, are ignored. Named values are checked
/// in core.
fn decision_list_query(raw: Option<&str>) -> Result<DecisionListQuery, String> {
    let mut query = DecisionListQuery::default();
    let mut seen_task_id = false;
    let mut seen_topic = false;
    let mut seen_q = false;
    let mut seen_projection = false;
    let mut seen_limit = false;
    let mut seen_offset = false;
    let mut seen_include_closed = false;
    for (key, value) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
        match key.as_ref() {
            "state" => query.states.extend(list_entries("state", &value)?),
            "gate" => query.gates.extend(list_entries("gate", &value)?),
            "task_id" => query.task_id = Some(scalar_text(&mut seen_task_id, "task_id", &value)?),
            "topic" => query.topic = Some(scalar_text(&mut seen_topic, "topic", &value)?),
            "q" => query.q = Some(scalar_text(&mut seen_q, "q", &value)?),
            "projection" => {
                query.projection = Some(scalar_text(&mut seen_projection, "projection", &value)?)
            }
            "limit" => query.limit = Some(scalar_count(&mut seen_limit, "limit", &value)?),
            "offset" => query.offset = Some(scalar_count(&mut seen_offset, "offset", &value)?),
            "include_closed" => {
                query.include_closed = include_closed_value(&mut seen_include_closed, &value)?;
            }
            _ => {}
        }
    }
    Ok(query)
}

/// One scalar query key. A second occurrence is refused.
fn claim_scalar(seen: &mut bool, key: &str) -> Result<(), String> {
    if *seen {
        return Err(format!("{key} must appear once"));
    }
    *seen = true;
    Ok(())
}

/// A trimmed scalar. Blank is refused, not treated as absent.
fn scalar_text(seen: &mut bool, key: &str, value: &str) -> Result<String, String> {
    claim_scalar(seen, key)?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{key} must not be empty"));
    }
    Ok(trimmed.to_string())
}

fn scalar_count(seen: &mut bool, key: &str, value: &str) -> Result<usize, String> {
    claim_scalar(seen, key)?;
    value
        .trim()
        .parse::<usize>()
        .map_err(|_| format!("{key} must be a non-negative integer"))
}

fn include_closed_value(seen: &mut bool, value: &str) -> Result<bool, String> {
    claim_scalar(seen, "include_closed")?;
    match value.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err("include_closed must be true or false".to_string()),
    }
}

/// Comma-separated entries. An empty token is refused rather than dropped.
fn list_entries(key: &str, value: &str) -> Result<Vec<String>, String> {
    let entries = value
        .split(',')
        .map(str::trim)
        .map(str::to_string)
        .collect::<Vec<_>>();
    if entries.iter().any(String::is_empty) {
        return Err(format!("{key} must not be empty"));
    }
    Ok(entries)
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
/// serves it: the record, its effective state and its resolution, with the
/// answers currently eligible. Read-only; an unknown id is a 404. An
/// optional `task_id` names the task the caller's row showed it on; the
/// owner verifies it and otherwise finds the request itself. This is the
/// dashboard's explicit decision read: board rows carry only summaries.
/// `capabilities.decision_answer` says whether this session may answer it,
/// by the rule [`answer_decision`] enforces.
pub(super) async fn show_decision(
    State(state): State<DashboardState>,
    Ws(runtime): Ws,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
) -> Response {
    let task_hint = match decision_task_hint(raw.as_deref()) {
        Ok(hint) => hint,
        Err(message) => return bad_request(message),
    };
    match blocking("decision show", move || {
        run_read(
            &runtime,
            RunCommand::decision_request_shown(&id, task_hint.as_deref()),
        )
    })
    .await
    {
        Ok(value) => with_answer_capability(value, state.operator_session()),
        Err(response) => *response,
    }
}

/// The shown request with this session's right to answer its gate.
fn with_answer_capability(mut request: Value, operator_session: bool) -> Response {
    let gate = match serde_json::from_value::<DecisionGate>(request["gate"].clone()) {
        Ok(gate) => gate,
        Err(error) => {
            return server_error(OrbitError::Execution(format!(
                "read the decision request's gate: {error}"
            )));
        }
    };
    request["capabilities"] = json!({
        "decision_answer": action_capability(dashboard_answer_operation(gate), operator_session),
    });
    Json(request).into_response()
}

/// The optional `task_id` of `GET /api/decisions/{id}`: once, not blank.
/// Other keys, such as `workspace`, are ignored.
fn decision_task_hint(raw: Option<&str>) -> Result<Option<String>, String> {
    let mut seen = false;
    let mut hint = None;
    for (key, value) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
        if key == "task_id" {
            hint = Some(scalar_text(&mut seen, "task_id", &value)?);
        }
    }
    Ok(hint)
}

/// `POST /api/decisions/:id/answer` — apply one allowed answer as the
/// human operator. The answer is recorded and applied as that person's
/// decision, so every gate takes the operator session; core judges it for the
/// request's gate before anything is written.
pub(super) async fn answer_decision(
    caller: super::write_caller::WebWriteCaller,
    ws: CachedWs,
    Path(id): Path<String>,
    Json(body): Json<DecisionAnswerBody>,
) -> Response {
    let Some(answer) = body.answer.as_deref().and_then(non_empty_string) else {
        return bad_request("answer must not be empty".to_string());
    };
    let note = body.note.as_deref().and_then(non_empty_string);
    let author = human_comment_author(body.author.as_deref());
    let mut meta = super::tasks::WebTaskMutationMeta::new(
        caller,
        "decision_answer",
        None,
        json!({ "decision_id": id, "answer": answer }),
    );
    meta.role = Some(author.clone());
    let core = ws.core;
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

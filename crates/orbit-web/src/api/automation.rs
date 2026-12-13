//! Compact automation diagnostics and on-demand state and coverage evidence.

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use orbit_core::app::automation::{Command, Consumer, Outcome, exec};
use serde_json::json;

use super::routines::OperationsQuery;
use super::{bad_request, blocking, not_found};
use crate::state::DashboardState;

pub(super) use orbit_core::app::automation::automation_summary as summary;

enum EvidenceLookup {
    Body(Vec<u8>),
    Missing,
    UnknownWorkspace(String),
}

/// Full persisted membership is a read-only, explicitly requested resource.
pub(super) async fn full_state(
    State(state): State<DashboardState>,
    Query(query): Query<OperationsQuery>,
    Path((kind, name)): Path<(String, String)>,
) -> Response {
    let Some(workspace) = query
        .workspace
        .filter(|workspace| !workspace.trim().is_empty())
    else {
        return bad_request("select a workspace".into());
    };
    if !matches!(kind.as_str(), "auto-task" | "routine") {
        return not_found("automation state not found".into());
    }
    match blocking("automation state", move || {
        let core = match super::auto_tasks::resolve_workspace(&state, &workspace) {
            Ok((_, core)) => core,
            Err(reason) => return Ok(Err(reason)),
        };
        Ok(Ok(
            match exec(&core, Command::State(Consumer { kind, name }))? {
                Outcome::State(state) => state,
                Outcome::Value(_) | Outcome::Evidence(_) => None,
            },
        ))
    })
    .await
    {
        Ok(Ok(Some(state))) => axum::Json(json!({"state": state})).into_response(),
        Ok(Ok(None)) => not_found("automation state not found".into()),
        Ok(Err(reason)) => not_found(reason),
        Err(response) => *response,
    }
}

pub(super) async fn accepted_evidence(
    State(state): State<DashboardState>,
    Query(query): Query<OperationsQuery>,
    Path((kind, name, batch)): Path<(String, String, String)>,
) -> Response {
    let Some(workspace) = query
        .workspace
        .as_deref()
        .map(str::trim)
        .filter(|workspace| !workspace.is_empty())
    else {
        return bad_request("select a workspace".to_string());
    };
    if !matches!(kind.as_str(), "auto-task" | "routine") {
        return not_found("coverage evidence not found".to_string());
    }
    let workspace = workspace.to_string();
    match blocking("coverage evidence", move || {
        let core = match super::auto_tasks::resolve_workspace(&state, &workspace) {
            Ok((_, core)) => core,
            Err(reason) => return Ok(EvidenceLookup::UnknownWorkspace(reason)),
        };
        let consumer = Consumer { kind, name };
        Ok(match exec(&core, Command::Evidence { consumer, batch })? {
            Outcome::Evidence(Some(evidence)) => EvidenceLookup::Body(evidence),
            Outcome::Evidence(None) | Outcome::Value(_) | Outcome::State(_) => {
                EvidenceLookup::Missing
            }
        })
    })
    .await
    {
        Ok(EvidenceLookup::Body(evidence)) => (
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            evidence,
        )
            .into_response(),
        Ok(EvidenceLookup::Missing) => not_found("coverage evidence not found".to_string()),
        Ok(EvidenceLookup::UnknownWorkspace(reason)) => not_found(reason),
        Err(response) => *response,
    }
}

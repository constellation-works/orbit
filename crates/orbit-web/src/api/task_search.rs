//! Compact all-status task matches for the shared dashboard search.

use axum::extract::{RawQuery, State};
use axum::response::{IntoResponse, Json, Response};
use orbit_core::app::run::Command as RunCommand;
use orbit_core::app::search::{GlobalSearchKind, SearchRequest, SearchRequestProfile};
use orbit_core::app::task::TaskListFilter;
use serde_json::json;

use super::{bad_request, blocking_join, workspaces};
use crate::state::DashboardState;
use crate::state::run_read;

const SEARCH_RESULT_LIMIT: usize = 8;

/// Answered decision requests the shared search lists after the task matches.
const SEARCH_DECISION_LIMIT: usize = 4;

/// `GET /api/tasks/search?q=…`: ID/title substring matches from every status
/// in every owned workspace, whatever workspace the board shows. Ranked by ID
/// prefix, then the optional `prefer` workspace before the others, then update
/// time descending (ID breaks ties). The response includes the exact match
/// count and names every workspace that could not be read, without failing.
/// `decisions` lists up to four answered decision requests whose text holds
/// every term, newest first within each workspace and the `prefer` workspace
/// first; each opens `#knowledge/decisions/<id>` in its workspace.
pub(super) async fn search_dashboard_tasks(
    State(state): State<DashboardState>,
    RawQuery(raw): RawQuery,
) -> Response {
    let mut query = String::new();
    let mut prefer = None;
    for (key, value) in url::form_urlencoded::parse(raw.as_deref().unwrap_or_default().as_bytes()) {
        match key.as_ref() {
            "q" => query = value.trim().to_lowercase(),
            "prefer" => prefer = Some(value.into_owned()),
            _ => {}
        }
    }
    if query.is_empty() {
        return Json(json!({ "items": [], "decisions": [], "total": 0, "unavailable": [] }))
            .into_response();
    }
    if query.len() > 512 {
        return bad_request("Search must be at most 512 bytes".to_string());
    }
    match blocking_join("dashboard task search", move || {
        let pinned = state.pin();
        let entries = pinned
            .entries()
            .iter()
            .filter(|entry| workspaces::entry_is_owned(entry));
        let filter = TaskListFilter {
            search: Some(query.clone()),
            ..Default::default()
        };
        let mut matches = Vec::new();
        let mut total = 0;
        let mut decisions = Vec::new();
        let mut unavailable = Vec::new();
        for entry in entries {
            let runtime = match pinned.runtime_for(&entry.id) {
                Ok(runtime) => runtime,
                Err(_) => {
                    unavailable.push(json!({
                        "workspace_id": entry.id, "workspace_name": entry.name,
                        "error": "Workspace unavailable",
                    }));
                    continue;
                }
            };
            let mut candidates = match run_read(
                &runtime,
                RunCommand::task_candidates(&filter, usize::MAX),
            ) {
                Ok(page) => page.items,
                Err(error) => {
                    tracing::warn!(workspace = %entry.id, %error, "dashboard search skipped a workspace");
                    unavailable.push(json!({
                        "workspace_id": entry.id, "workspace_name": entry.name,
                        "error": "Could not read tasks",
                    }));
                    continue;
                }
            };
            total += candidates.len();
            let elsewhere = prefer.as_deref().is_some_and(|id| id != entry.id);
            let request = SearchRequest {
                query: Some(query.clone()),
                kind: GlobalSearchKind::Decision,
                limit: Some(SEARCH_DECISION_LIMIT),
                ..SearchRequest::default()
            };
            match run_read(&runtime, RunCommand::search(SearchRequestProfile::Http, request)) {
                Ok(found) => decisions.extend(found.results.into_iter().filter_map(|hit| {
                    Some((elsewhere, json!({
                        "kind": "decision", "id": hit.id?, "title": hit.title,
                        "status": hit.status,
                        "workspace_id": entry.id, "workspace_name": entry.name,
                    })))
                })),
                Err(error) => {
                    tracing::warn!(workspace = %entry.id, %error, "search skipped decisions");
                }
            }
            // Rank before bounding: a recently edited old task and an ID-prefix
            // match must remain reachable even beyond the board's first page.
            candidates.sort_by_key(|task| {
                (
                    !task.id.to_lowercase().starts_with(&query),
                    std::cmp::Reverse(task.updated_at),
                    task.id.clone(),
                )
            });
            matches.extend(candidates.into_iter().take(SEARCH_RESULT_LIMIT).map(|task| {
                (
                    !task.id.to_lowercase().starts_with(&query),
                    elsewhere,
                    std::cmp::Reverse(task.updated_at),
                    task.id,
                    task.title,
                    task.status,
                    entry.id.clone(),
                    entry.name.clone(),
                )
            }));
        }
        matches.sort_by(|a, b| {
            (&a.0, &a.1, &a.2, &a.3, &a.6).cmp(&(&b.0, &b.1, &b.2, &b.3, &b.6))
        });
        let items = matches.into_iter().take(SEARCH_RESULT_LIMIT).map(
            |(_, _, _, id, title, status, workspace_id, workspace_name)| {
                json!({ "id": id, "title": title, "status": status.cli_name(),
                    "workspace_id": workspace_id, "workspace_name": workspace_name })
            },
        ).collect::<Vec<_>>();
        decisions.sort_by_key(|(elsewhere, _)| *elsewhere);
        let decisions = decisions
            .into_iter()
            .map(|(_, item)| item)
            .take(SEARCH_DECISION_LIMIT)
            .collect::<Vec<_>>();
        Json(json!({
            "items": items, "decisions": decisions,
            "total": total, "unavailable": unavailable,
        }))
        .into_response()
    })
    .await
    {
        Ok(response) => response,
        Err(response) => *response,
    }
}

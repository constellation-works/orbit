//! `GET /api/job-runs/all`: a bounded job-run list across every workspace.

use axum::extract::State;
use axum::response::{IntoResponse, Json, Response};
use orbit_core::app::run::RunStateSelector;
use orbit_core::app::run::{Command, exec};
use orbit_core::app::workspace::{available_workers, fan_out};
use orbit_types::workflow::JobRun;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

use super::super::{HISTORY_DEFAULT_LIMIT, bad_request, blocking, bounded_limit};
use super::MAX_AGGREGATE_FAN_OUT;
use super::fan_out::read_opened;
use super::list::entry_is_owned;
use crate::api::jobs::{
    JobRunScope, job_run_list_params, parse_dashboard_state, resolve_job_run_scope,
};
use crate::state::DashboardState;

#[derive(Deserialize, Default)]
pub(in crate::api) struct AllJobRunsQuery {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    job_id: Option<String>,
    #[serde(default)]
    task_id: Option<String>,
    /// Duration (`24h`) or timestamp. Empty and `all` mean no time bound.
    #[serde(default)]
    since: Option<String>,
}

/// `GET /api/job-runs/all` — a bounded run list across every visible workspace.
///
/// Run ids are workspace-local, so every item carries its workspace identity.
/// Unavailable sources remain in the response instead of being represented as
/// an empty workspace, allowing the dashboard to distinguish partial data from
/// a genuine zero-run result. `total` sums every available workspace's
/// matching runs, independent of `limit`, so a count (the Jobs rail) can ask
/// for a one-item page.
///
/// Each per-workspace query already asks the store to order and truncate by
/// the dashboard profile's recency order — the same [`JobRun::recency_at`]
/// this handler later merge-sorts by — so an old, long-running run that only
/// just finished cannot be dropped by a workspace's `limit` before its
/// recency ever gets compared (ORB-11251). An index over that recency expression bounds each
/// workspace's read to its page.
///
/// The listing is observational: it never runs the stale-run reconciliation
/// that operator reads (`/api/job-runs`, `orbit job runs`) and workspace open
/// perform, so a dashboard poll costs reads only.
pub(in crate::api) async fn list_all_job_runs(
    State(state): State<DashboardState>,
    axum::extract::Query(query): axum::extract::Query<AllJobRunsQuery>,
) -> Response {
    let limit = bounded_limit(query.limit, HISTORY_DEFAULT_LIMIT);
    let state_filter = match parse_dashboard_state(query.state.as_deref()) {
        Ok(filter) => filter,
        Err(message) => return bad_request(message),
    };
    let scope = match resolve_job_run_scope(
        query.job_id.as_deref(),
        query.task_id.as_deref(),
        query.since.as_deref(),
    ) {
        Ok(scope) => scope,
        Err(message) => return bad_request(message),
    };
    match blocking("aggregate job run list", move || {
        all_job_runs_json(&state, limit, state_filter, &scope)
    })
    .await
    {
        Ok(value) => Json(value).into_response(),
        Err(response) => *response,
    }
}

pub(super) fn all_job_runs_json(
    state: &DashboardState,
    limit: usize,
    state_filter: RunStateSelector,
    scope: &JobRunScope,
) -> Result<Value, orbit_common::OrbitError> {
    let pinned = state.pin();
    let entries: Vec<&crate::state::WsEntry> = pinned
        .entries()
        .iter()
        .filter(|entry| entry_is_owned(entry))
        .collect();
    // Per workspace, read only its bounded page (at most `limit` runs), its
    // exact count and its page's task titles. Each workspace's reads are
    // independent (its own runtime, run store and task store, whose title
    // read takes that partition's task-commit lock), so they run
    // concurrently and the request waits for the slowest workspace instead
    // of the sum of twelve lock-and-read round trips; the fold below runs in
    // pinned entry order, so totals and `unavailable` keep their serial
    // order. The expensive
    // projection — reading each candidate's pipeline state and lineage —
    // is deferred until after the global merge below: only runs that
    // survive `truncate(limit)` are projected, so a one-item page pays
    // that cost for one run rather than for every workspace's candidate.
    // Phase tracing on a 13-workspace fixture showed that discarded
    // candidates' state reads, not the index-covered page or count,
    // dominated the failed-runs tail.
    let opened = fan_out(
        entries.len(),
        available_workers(MAX_AGGREGATE_FAN_OUT),
        |index| {
            let entry = &entries[index];
            if !entry.active {
                return Err("workspace is unavailable".to_string());
            }
            pinned
                .core_for(&entry.id)
                .map_err(|_| "failed to open workspace".to_string())
        },
    );
    let params = job_run_list_params(scope, state_filter, Some(limit));
    let selections = read_opened(opened, |first, others| {
        exec(first, Command::fleet_candidates(params, others)).map(|outcome| outcome.value)
    })?;

    let mut candidates: Vec<(JobRun, usize)> = Vec::new();
    let mut projections = BTreeMap::new();
    let mut unavailable = Vec::new();
    let mut total = 0_u64;
    for (index, (entry, selection)) in entries.iter().zip(selections).enumerate() {
        match selection {
            Ok(page) => {
                total = total.saturating_add(page.total);
                projections.insert(index, page.projection);
                candidates.extend(page.runs.into_iter().map(|run| (run, index)));
            }
            Err(error) => unavailable.push(json!({
                "workspace_id": entry.id,
                "workspace_name": entry.name,
                "error": error,
            })),
        }
    }

    candidates.sort_by(|(left, left_index), (right, right_index)| {
        right
            .recency_at()
            .cmp(&left.recency_at())
            .then_with(|| entries[*left_index].id.cmp(&entries[*right_index].id))
            .then_with(|| left.run_id.cmp(&right.run_id))
    });
    candidates.truncate(limit);

    // Project only the surviving page, grouped by owning workspace so each
    // workspace's pipeline states are read once for its returned runs.
    let mut values: Vec<Option<Value>> = candidates.iter().map(|_| None).collect();
    let mut positions_by_workspace: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (position, (_, index)) in candidates.iter().enumerate() {
        positions_by_workspace
            .entry(*index)
            .or_default()
            .push(position);
    }
    for (index, positions) in &positions_by_workspace {
        let Some(projection) = projections.get(index) else {
            continue;
        };
        let runs = positions
            .iter()
            .map(|position| candidates[*position].0.clone())
            .collect::<Vec<_>>();
        let rows = projection.rows(&runs);
        for (position, value) in positions.iter().zip(rows) {
            values[*position] = Some(value);
        }
    }
    let mut candidates = candidates
        .into_iter()
        .zip(values)
        .map(|((run, index), value)| {
            (
                run,
                entries[index].id.clone(),
                entries[index].name.clone(),
                // `run_list_rows` returns one row per run; the fallback only
                // covers a projection map miss, which cannot happen for a
                // workspace that produced candidates.
                value.unwrap_or_else(|| json!({})),
            )
        })
        .collect::<Vec<_>>();

    let present: HashSet<(String, String)> = candidates
        .iter()
        .map(|(run, workspace_id, _, _)| (workspace_id.clone(), run.run_id.clone()))
        .collect();
    for (_, workspace_id, _, value) in &mut candidates {
        if let Some(parent) = value.get("parent_run_id").and_then(Value::as_str)
            && !present.contains(&(workspace_id.clone(), parent.to_string()))
        {
            value["parent_run_id"] = Value::Null;
        }
    }
    let truncated = total > candidates.len() as u64;
    let items = candidates
        .into_iter()
        .map(|(_, workspace_id, workspace_name, mut value)| {
            if let Value::Object(map) = &mut value {
                map.insert("workspace_id".to_string(), json!(workspace_id));
                map.insert("workspace_name".to_string(), json!(workspace_name));
            }
            value
        })
        .collect::<Vec<_>>();

    Ok(json!({
        "items": items,
        "limit": limit,
        "state": state_filter.token(),
        "total": total,
        "truncated": truncated,
        "unavailable": unavailable,
    }))
}

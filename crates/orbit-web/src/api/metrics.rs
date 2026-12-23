//! `/metrics/*` parity endpoints for the retired CLI metrics views.

use axum::extract::{Path, Query};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use chrono::{DateTime, Utc};
use orbit_core::app::audit::{InvocationInsertParams, InvocationQuery};
use orbit_core::app::run::{Command, exec};
use serde::Deserialize;

use super::{
    HISTORY_MAX_LIMIT, LimitQuery, blocking, bounded_limit, map_runtime_error, non_empty_string,
};
use crate::state::run_read;
use crate::state::{Ws, WsCore};

/// Response header carrying the JSON population, counted and excluded records
/// of a figure whose body is a bare array of rows.
const FIGURE_COVERAGE_HEADER: &str = "x-figure-coverage";

const INVOCATIONS_DEFAULT_LIMIT: usize = 20;

#[derive(Debug, Default, Deserialize)]
pub(super) struct MetricsInvocationsQuery {
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    until: Option<String>,
    #[serde(default)]
    job_run_id: Option<String>,
    #[serde(default)]
    activity_id: Option<String>,
    #[serde(default)]
    task_id: Option<String>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    tool_name: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

impl MetricsInvocationsQuery {
    fn into_invocation_query(self) -> Result<InvocationQuery, orbit_common::OrbitError> {
        Ok(InvocationQuery {
            succeeded_candidate_only: false,
            since: parse_rfc3339_opt(self.since, "since")?,
            until: parse_rfc3339_opt(self.until, "until")?,
            workspace_id: None,
            job_run_id: optional_query_string(self.job_run_id),
            activity_id: optional_query_string(self.activity_id),
            task_id: optional_query_string(self.task_id),
            agent: optional_query_string(self.agent),
            model: optional_query_string(self.model),
            tool_name: optional_query_string(self.tool_name),
            limit: bounded_limit(self.limit, INVOCATIONS_DEFAULT_LIMIT),
            skip_tool_calls: false,
        })
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct OrchestratorMetricsQuery {
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    until: Option<String>,
}

/// Aggregates the most recent runs. An omitted `limit` covers the widest
/// window the history endpoints allow rather than every run ever recorded.
pub(super) async fn knowledge_metrics(
    WsCore(core): WsCore,
    Query(q): Query<LimitQuery>,
) -> Response {
    let limit = bounded_limit(q.limit, HISTORY_MAX_LIMIT);
    match blocking("knowledge metrics", move || {
        exec(&core, Command::knowledge_metrics(limit)).map(|outcome| outcome.value)
    })
    .await
    {
        Ok(summary) => Json(summary).into_response(),
        Err(response) => *response,
    }
}

pub(super) async fn activity_metrics(Ws(runtime): Ws) -> Response {
    match blocking("activity metrics", move || {
        run_read(&runtime, Command::activity_metrics())
    })
    .await
    {
        Ok(metrics) => {
            let mut response = Json(metrics.rows).into_response();
            match serde_json::to_string(&metrics.coverage)
                .ok()
                .and_then(|coverage| HeaderValue::from_str(&coverage).ok())
            {
                Some(coverage) => {
                    response
                        .headers_mut()
                        .insert(FIGURE_COVERAGE_HEADER, coverage);
                    response
                }
                None => map_runtime_error(orbit_common::OrbitError::Execution(
                    "encode activity metrics coverage".to_string(),
                )),
            }
        }
        Err(response) => *response,
    }
}

pub(super) async fn tool_metrics(Ws(runtime): Ws) -> Response {
    match blocking("tool metrics", move || {
        run_read(&runtime, Command::tool_metrics())
    })
    .await
    {
        Ok(rows) => Json(rows).into_response(),
        Err(response) => *response,
    }
}

pub(super) async fn task_metrics(Ws(runtime): Ws, Path(id): Path<String>) -> Response {
    match blocking("task metrics", move || {
        run_read(&runtime, Command::task_metrics(&id))
    })
    .await
    {
        Ok(row) => Json(row).into_response(),
        Err(response) => *response,
    }
}

/// Returns managed-execution invocation accounting grouped by the explicit
/// orchestrator ownership on canonical tasks. Direct provider sessions that
/// do not write managed invocation rows are outside this metric.
pub(super) async fn orchestrator_metrics(
    Ws(runtime): Ws,
    Query(q): Query<OrchestratorMetricsQuery>,
) -> Response {
    let since = match parse_rfc3339_opt(q.since, "since") {
        Ok(value) => value,
        Err(error) => return map_runtime_error(error),
    };
    let until = match parse_rfc3339_opt(q.until, "until") {
        Ok(value) => value,
        Err(error) => return map_runtime_error(error),
    };
    match blocking("orchestrator metrics", move || {
        run_read(&runtime, Command::orchestrator_metrics(since, until))
    })
    .await
    {
        Ok(metrics) => Json(metrics).into_response(),
        Err(response) => *response,
    }
}

pub(super) async fn invocation_metrics(
    Ws(runtime): Ws,
    Query(q): Query<MetricsInvocationsQuery>,
) -> Response {
    let query = match q.into_invocation_query() {
        Ok(query) => query,
        Err(e) => return map_runtime_error(e),
    };
    match blocking("invocation metrics", move || {
        run_read(&runtime, Command::invocations(query))
    })
    .await
    {
        Ok(rows) => Json(rows).into_response(),
        Err(response) => *response,
    }
}

pub(super) async fn ingest_invocation(
    Ws(runtime): Ws,
    Json(params): Json<InvocationInsertParams>,
) -> Response {
    match blocking("ingest invocation", move || {
        run_read(&runtime, Command::ingest_invocation(&params))
    })
    .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(response) => *response,
    }
}

fn parse_rfc3339_opt(
    value: Option<String>,
    field_name: &str,
) -> Result<Option<DateTime<Utc>>, orbit_common::OrbitError> {
    match optional_query_string(value) {
        Some(raw) => DateTime::parse_from_rfc3339(&raw)
            .map(|dt| Some(dt.with_timezone(&Utc)))
            .map_err(|error| {
                orbit_common::OrbitError::InvalidInput(format!("invalid {field_name}: {error}"))
            }),
        None => Ok(None),
    }
}

fn optional_query_string(value: Option<String>) -> Option<String> {
    value.as_deref().and_then(non_empty_string)
}

//! Crew registry handlers.

use axum::extract::{RawQuery, State};
use axum::response::{IntoResponse, Json, Response};
use orbit_core::app::run::Command as RunCommand;
use orbit_core::app::workspace::{available_workers, fan_out};
use serde_json::json;

use crate::state::run_read;
use crate::state::{DashboardState, Ws};

pub(super) async fn list_crews(Ws(runtime): Ws) -> Response {
    match super::blocking_join("crew registry", move || {
        run_read(&runtime, RunCommand::crew_registry())
    })
    .await
    {
        Ok(Ok(registry)) => Json(registry).into_response(),
        Ok(Err(error)) => super::helpers::server_error(error),
        Err(response) => *response,
    }
}

/// Read crew registries from the same pinned workspace generation.
pub(super) async fn list_all_crews(
    State(state): State<DashboardState>,
    RawQuery(query): RawQuery,
) -> Response {
    let requested: std::collections::HashSet<String> =
        url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes())
            .filter_map(|(key, value)| (key == "workspaces").then(|| value.into_owned()))
            .collect();
    match super::blocking("aggregate crew registries", move || {
        let pinned = state.pin();
        let entries = pinned
            .entries()
            .iter()
            .filter(|entry| requested.contains(&entry.id))
            .collect::<Vec<_>>();
        let registries = fan_out(
            entries.len(),
            available_workers(super::workspaces::MAX_AGGREGATE_FAN_OUT),
            |index| {
                let entry = entries[index];
                let runtime = pinned.runtime_for(&entry.id).ok()?;
                Some((
                    entry.id.clone(),
                    run_read(&runtime, RunCommand::crew_registry()).ok()?,
                ))
            },
        )
        .into_iter()
        .flatten()
        .collect::<std::collections::BTreeMap<_, _>>();
        Ok(json!({ "workspaces": registries }))
    })
    .await
    {
        Ok(value) => Json(value).into_response(),
        Err(response) => *response,
    }
}

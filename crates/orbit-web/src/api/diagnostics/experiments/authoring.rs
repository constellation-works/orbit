//! Operator authoring on Analytics › Experiments: `POST /diagnostics/experiments`
//! defines a draft, `PATCH /diagnostics/experiments/{id}` edits one and
//! `POST /diagnostics/experiments/{id}/start` starts it, and `.../pause` and
//! `.../resume` pause and resume it. The experiment app authorizes and audits
//! each write; a malformed body is first admitted through the app so a
//! non-operator is refused before it is called bad. Each calls the same core
//! lifecycle function as `orbit.experiment.create`, `update`, `start`, `pause`
//! and `resume`, so
//! core's validation, refusals and the event it records (actor `dashboard`,
//! with the submitted reason) are the CLI's.

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use orbit_common::governance::authorization::{
    DASHBOARD_EXPERIMENT_CREATE, DASHBOARD_EXPERIMENT_PAUSE, DASHBOARD_EXPERIMENT_RESUME,
    DASHBOARD_EXPERIMENT_START, DASHBOARD_EXPERIMENT_UPDATE, GovernedOperation,
};
use orbit_core::Core;
use orbit_core::app::DashboardOrigin;
use orbit_core::app::experiment::{
    self, Command, DashboardChange, DashboardOperation, EXPERIMENT_COMPLEXITIES, ExperimentActor,
    ExperimentDefinitionInput, ExperimentView, Outcome, experiment_metric_names,
    step_local_metric_names,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::api::OptionalJson;
use crate::api::routines::dashboard_caller;
use crate::state::{DashboardState, WsCore};

/// The actor every dashboard experiment event records, as conclude does.
const DASHBOARD_ACTOR: &str = "dashboard";

/// A create or edit body: the fields `orbit.experiment.create` and `update`
/// take, plus the reason the event records. An absent field is left as it is.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::api) struct ExperimentDefinitionBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    hypothesis: Option<String>,
    #[serde(default)]
    arms: Option<Value>,
    #[serde(default)]
    population: Option<Value>,
    #[serde(default)]
    primary_metric: Option<String>,
    #[serde(default)]
    guardrails: Option<Value>,
    #[serde(default)]
    min_sample: Option<usize>,
    #[serde(default)]
    max_days: Option<usize>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

impl ExperimentDefinitionBody {
    /// The core input and the actor; `name` is the rename an edit carries.
    fn into_input(self, name: Option<String>) -> (ExperimentDefinitionInput, ExperimentActor) {
        let input = ExperimentDefinitionInput {
            name,
            hypothesis: self.hypothesis,
            arms: self.arms,
            population: self.population,
            primary_metric: self.primary_metric,
            guardrails: self.guardrails,
            min_sample: self.min_sample,
            max_days: self.max_days,
            mode: self.mode,
        };
        (input, dashboard_actor(self.reason))
    }
}

/// The optional body of a lifecycle change (start, pause, resume): the reason
/// the event records. An empty body is a change with no reason.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(in crate::api) struct ExperimentReasonBody {
    #[serde(default)]
    reason: Option<String>,
}

/// What the New experiment form and the draft actions need: whether this
/// session may create, edit and start, the workspace's `[experiments]`
/// settings, the metric and complexity names core accepts and the configured
/// crews a crew pool may name.
pub(super) fn experiment_authoring(
    runtime: &Core,
    operator_session: bool,
) -> Result<Value, orbit_common::OrbitError> {
    let capability = |operation: &'static GovernedOperation| {
        crate::api::routines::action_capability(operation, operator_session)
    };
    let (settings, registry) =
        experiment::exec(runtime, Command::experiment_authoring())?.into_value();
    let crews = registry
        .crews
        .into_iter()
        .map(|crew| json!({ "name": crew.name, "enabled": crew.enabled }))
        .collect::<Vec<_>>();
    Ok(json!({
        "create": capability(&DASHBOARD_EXPERIMENT_CREATE),
        "update": capability(&DASHBOARD_EXPERIMENT_UPDATE),
        "start": capability(&DASHBOARD_EXPERIMENT_START),
        "pause": capability(&DASHBOARD_EXPERIMENT_PAUSE),
        "resume": capability(&DASHBOARD_EXPERIMENT_RESUME),
        "enabled": settings.enabled,
        "max_running": orbit_core::app::experiment::EXPERIMENTS_MAX_RUNNING,
        "config_keys": settings.config_keys,
        "metrics": experiment_metric_names().collect::<Vec<_>>(),
        "step_local_metrics": step_local_metric_names().collect::<Vec<_>>(),
        "complexities": EXPERIMENT_COMPLEXITIES,
        "crews": crews,
    }))
}

fn dashboard_actor(reason: Option<String>) -> ExperimentActor {
    ExperimentActor {
        actor: DASHBOARD_ACTOR.into(),
        reason: reason
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty()),
    }
}

/// `POST /diagnostics/experiments` — define a draft through
/// `create_experiment`.
pub(in crate::api) async fn diagnostics_experiment_create(
    State(state): State<DashboardState>,
    WsCore(core): WsCore,
    body: Result<Json<ExperimentDefinitionBody>, JsonRejection>,
) -> Response {
    let origin = dashboard_caller(&state, None, "");
    let Json(mut body) = match body {
        Ok(body) => body,
        Err(rejection) => {
            return governed_bad_request(
                &core,
                DashboardOperation::Create,
                String::new(),
                origin,
                rejection.into_response(),
            )
            .await;
        }
    };
    // Core validates the name, so a missing one is its refusal, not ours.
    let name = body.name.take().unwrap_or_default();
    let (input, by) = body.into_input(None);
    experiment_write(core, "experiment create", move |core| {
        experiment::exec(core, Command::create_experiment(&name, input, by, origin))
            .map(Outcome::into_value)
    })
    .await
}

/// `PATCH /diagnostics/experiments/{id}` — edit a draft through
/// `update_experiment`, which refuses a started experiment.
pub(in crate::api) async fn diagnostics_experiment_update(
    State(state): State<DashboardState>,
    WsCore(core): WsCore,
    Path(id): Path<String>,
    body: Result<Json<ExperimentDefinitionBody>, JsonRejection>,
) -> Response {
    let origin = dashboard_caller(&state, None, "");
    let Json(mut body) = match body {
        Ok(body) => body,
        Err(rejection) => {
            return governed_bad_request(
                &core,
                DashboardOperation::Update,
                id,
                origin,
                rejection.into_response(),
            )
            .await;
        }
    };
    let name = body.name.take();
    let (input, by) = body.into_input(name);
    experiment_write(core, "experiment update", move |core| {
        experiment::exec(core, Command::update_experiment(&id, input, by, origin))
            .map(Outcome::into_value)
    })
    .await
}

/// `POST /diagnostics/experiments/{id}/start` — start a draft through
/// `change_experiment`.
pub(in crate::api) async fn diagnostics_experiment_start(
    State(state): State<DashboardState>,
    WsCore(core): WsCore,
    Path(id): Path<String>,
    body: Result<OptionalJson<ExperimentReasonBody>, Response>,
) -> Response {
    experiment_lifecycle(
        &state,
        core,
        id,
        body,
        "experiment start",
        DashboardChange::Start,
    )
    .await
}

/// `POST /diagnostics/experiments/{id}/pause` — pause a running experiment
/// through `change_experiment`, as `orbit experiment pause` does.
pub(in crate::api) async fn diagnostics_experiment_pause(
    State(state): State<DashboardState>,
    WsCore(core): WsCore,
    Path(id): Path<String>,
    body: Result<OptionalJson<ExperimentReasonBody>, Response>,
) -> Response {
    experiment_lifecycle(
        &state,
        core,
        id,
        body,
        "experiment pause",
        DashboardChange::Pause,
    )
    .await
}

/// `POST /diagnostics/experiments/{id}/resume` — resume a paused experiment
/// through `change_experiment`, as `orbit experiment resume` does.
pub(in crate::api) async fn diagnostics_experiment_resume(
    State(state): State<DashboardState>,
    WsCore(core): WsCore,
    Path(id): Path<String>,
    body: Result<OptionalJson<ExperimentReasonBody>, Response>,
) -> Response {
    experiment_lifecycle(
        &state,
        core,
        id,
        body,
        "experiment resume",
        DashboardChange::Resume,
    )
    .await
}

/// One lifecycle change: `change_experiment` with the dashboard actor and the
/// body's reason. The body may be empty. The experiment app authorizes the
/// write; a malformed body is refused to a non-operator first.
async fn experiment_lifecycle(
    state: &DashboardState,
    core: Arc<Core>,
    id: String,
    body: Result<OptionalJson<ExperimentReasonBody>, Response>,
    label: &'static str,
    change: DashboardChange,
) -> Response {
    let origin = dashboard_caller(state, None, "");
    let OptionalJson(body) = match body {
        Ok(body) => body,
        Err(rejection) => {
            return governed_bad_request(&core, change.operation(), id, origin, rejection).await;
        }
    };
    let by = dashboard_actor(body.reason);
    experiment_write(core, label, move |core| {
        experiment::exec(core, Command::change_experiment(&id, change, by, origin))
            .map(Outcome::into_value)
    })
    .await
}

/// Refuse a malformed request to a governed experiment route: the experiment
/// app's early session admission runs first, so a non-operator gets 403 (and a
/// denied audit row) before 400.
pub(super) async fn governed_bad_request(
    core: &Arc<Core>,
    operation: DashboardOperation,
    target: String,
    origin: DashboardOrigin,
    response: Response,
) -> Response {
    let core = Arc::clone(core);
    match crate::api::helpers::blocking_join("experiment malformed request admission", move || {
        experiment::admit_malformed_dashboard(&core, operation, target, origin)
    })
    .await
    {
        Ok(Ok(())) => response,
        Ok(Err(error)) => crate::api::map_runtime_error(error),
        Err(error) => *error,
    }
}

/// Run one core write and answer its view. A workspace policy refusal
/// (`experiments.enabled` false, three experiments already running) is a 409
/// carrying core's message; every other refusal maps as elsewhere, keeping
/// core's text.
async fn experiment_write<F>(runtime: Arc<Core>, label: &'static str, write: F) -> Response
where
    F: FnOnce(&Core) -> Result<ExperimentView, orbit_common::OrbitError> + Send + 'static,
{
    match crate::api::blocking(label, move || Ok(write(&runtime))).await {
        Ok(Ok(view)) => Json(view).into_response(),
        Ok(Err(orbit_common::OrbitError::PolicyDenied(message))) => (
            StatusCode::CONFLICT,
            Json(json!({ "error": message, "code": "experiment_policy_denied" })),
        )
            .into_response(),
        Ok(Err(error)) => crate::api::map_runtime_error(error),
        Err(response) => *response,
    }
}

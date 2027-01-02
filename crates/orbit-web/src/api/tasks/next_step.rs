//! A blocked task's next step, run from the "why stuck" panel (operator acts
//! §9, stage 6): the card a press shows, and the run its confirm makes.
//!
//! The card is a read. The run is a governed dashboard write: core refuses a
//! session without the operator capability before anything runs, derives the
//! step again, refuses a call that is not the one the card showed, and makes
//! the call through the tool entry an approved act's apply uses.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Json, Response};
use orbit_core::app::task::{self, Command, DashboardAction, DashboardOperation, Outcome, Read};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::DASHBOARD_ACTOR;
use super::lifecycle::recovery_refusal;
use super::writes::{WebTaskMutationMeta, governed_bad_request, run_audited_web_task_mutation};
use crate::api::helpers;
use crate::api::routines::dashboard_caller;
use crate::api::write_caller::WebWriteCaller;
use crate::api::{OptionalJson, bad_request, validate_id};
use crate::state::{DashboardState, WsCore};

/// The refusal code of a step that cannot be shown or run now.
const REFUSED: &str = "next_step_refused";

/// Body of `POST /api/tasks/{id}/next-steps/{step}/run`: the call the card
/// showed, and the inputs the step needs, typed at the press.
#[derive(Debug, Default, Deserialize)]
pub(in crate::api) struct NextStepRunBody {
    #[serde(default)]
    tool: Option<String>,
    #[serde(default)]
    input: Option<Value>,
    #[serde(default)]
    values: BTreeMap<String, String>,
}

/// `GET /api/tasks/{id}/next-steps/{step}` — the card a press of the step
/// shows, as the step reads now: the call field by field, what the registry
/// declares about its tool, its targets, a preview and the dry run.
pub(in crate::api) async fn next_step_card(
    WsCore(core): WsCore,
    Path((id, step)): Path<(String, String)>,
) -> Response {
    let id = match validate_id(&id) {
        Ok(id) => id.to_string(),
        Err(message) => return bad_request(message),
    };
    let result = helpers::blocking_join("task next-step card", move || {
        task::exec(&core, Command::Read(Read::NextStep { id, step })).and_then(Outcome::into_answer)
    })
    .await;
    match result {
        Ok(Ok(card)) => Json(card).into_response(),
        Ok(Err(error)) => recovery_refusal(error, REFUSED),
        Err(response) => *response,
    }
}

/// `POST /api/tasks/{id}/next-steps/{step}/run` — run the step's call once
/// as the operator, when it is still the call the card showed. Answers the
/// call as made and the tool's answer; the tool's refusal comes back as its
/// message, unchanged.
pub(in crate::api) async fn run_next_step(
    State(state): State<DashboardState>,
    caller: WebWriteCaller,
    WsCore(core): WsCore,
    Path((id, step)): Path<(String, String)>,
    body: Result<OptionalJson<NextStepRunBody>, Response>,
) -> Response {
    let OptionalJson(body) = match body {
        Ok(body) => body,
        Err(response) => {
            return governed_bad_request(
                &state,
                &core,
                DashboardOperation::NextStepRun,
                &id,
                response,
            )
            .await;
        }
    };
    let id = match validate_id(&id) {
        Ok(id) => id.to_string(),
        Err(message) => {
            return governed_bad_request(
                &state,
                &core,
                DashboardOperation::NextStepRun,
                &id,
                bad_request(message),
            )
            .await;
        }
    };
    let (Some(tool), Some(input)) = (body.tool, body.input) else {
        return governed_bad_request(
            &state,
            &core,
            DashboardOperation::NextStepRun,
            &id,
            bad_request("a next-step run names the `tool` and `input` its card showed".to_string()),
        )
        .await;
    };
    let mut meta = WebTaskMutationMeta::new(
        caller,
        "next_step_run",
        Some(id.clone()),
        // The app adds what it could verify of the sent step and tool.
        json!({}),
    );
    meta.role = Some(DASHBOARD_ACTOR.to_string());
    meta.origin = dashboard_caller(&state, None, "");
    let result = helpers::blocking_join("task next-step run", move || {
        run_audited_web_task_mutation(
            &core,
            meta,
            DashboardAction::RunNextStep {
                id,
                step,
                tool,
                input,
                values: body.values,
            },
        )
        .and_then(Outcome::into_answer)
    })
    .await;
    match result {
        Ok(Ok(answer)) => Json(answer).into_response(),
        Ok(Err(error)) => recovery_refusal(error, REFUSED),
        Err(response) => *response,
    }
}

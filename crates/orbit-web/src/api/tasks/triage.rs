//! `POST /tasks/:id/triage`: the details panel's "Triage" action.

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use orbit_core::app::run::Command as RunCommand;
use orbit_core::app::run::{EscalationTriageSubmitError, PipelineSubmissionProfile};
use serde_json::json;

use crate::api::helpers;
use crate::api::{map_runtime_error, validate_id};
use crate::state::WsCore;
use crate::state::run_read;

/// Submit `escalation_triage_pipeline` in explicit mode for this one task,
/// through the same submission `orbit run job escalation_triage_pipeline
/// --input 'task_ids=[...]'` makes, with the `pilot_warning` subject for a
/// proposed task held by pilot warnings. The run only proposes; it never
/// approves, promotes, clears a hold or edits the task itself.
///
/// Requires the operator session, like every dashboard run submission. A
/// task that does not currently qualify, or a replica checkout, is a `409`
/// whose `code` names the reason; nothing is submitted. A referenced pilot
/// audit that cannot be loaded is a runtime error, not a refusal; a
/// recognized malformed inline receipt on an otherwise readable `proposed`
/// task is instead a `409` `task_triage_not_held` refusal, because its
/// parse error leaves no warning audit to hold. A task qualifies while
/// it is `proposed` and its latest task-pilot assessment holds on a warning
/// finding, unless that assessment already has its triage marker, an
/// operator's task-pilot admission decision on it, or a live triage run
/// holds the task. Ordinary operator comments and edits do not disqualify
/// it. A blocked task is not triaged: final recovery decides it.
pub(in crate::api) async fn triage_task_action(
    WsCore(runtime): WsCore,
    Path(id): Path<String>,
) -> Response {
    let task_id = id.clone();
    let submitted = helpers::blocking_join("task triage submission", move || {
        run_read(
            &runtime,
            RunCommand::submit_escalation_triage(
                validate_id(&id),
                Some("dashboard"),
                orbit_types::workflow::JobRunTrigger::dashboard(),
            ),
        )
        .unwrap_or_else(|error| Err(EscalationTriageSubmitError::Runtime(error)))
    })
    .await;
    match submitted {
        Ok(Ok(invoke)) => {
            let mut receipt = invoke
                .receipt(PipelineSubmissionProfile::HttpCatalog)
                .fields();
            receipt.shift_insert(0, "task_id".into(), json!(task_id));
            Json(receipt).into_response()
        }
        Ok(Err(EscalationTriageSubmitError::Refused(refusal))) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": refusal.to_string(),
                "code": refusal.code(),
                "reason": refusal.reason(),
            })),
        )
            .into_response(),
        Ok(Err(EscalationTriageSubmitError::Runtime(error))) => map_runtime_error(error),
        Err(response) => *response,
    }
}

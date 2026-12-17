//! `POST /tasks/:id/pilot`: the details panel's "Run pilot" action.

use axum::extract::Path;
use axum::response::{IntoResponse, Json, Response};
use orbit_core::app::run::Command as RunCommand;

use crate::api::helpers;
use crate::api::{map_runtime_error, validate_id};
use crate::state::WsCore;
use crate::state::run_read;

/// Submit `task_pilot_pipeline` in explicit mode for this one task, through the
/// same submission `orbit run job task_pilot_pipeline --input 'task_ids=[...]'`
/// makes. The run assesses the task; it never promotes or dispatches it.
///
/// Requires the operator session, like every dashboard run submission. A task
/// the pipeline's explicit mode would refuse (outside `proposed`/`backlog`,
/// admitted, already held by a pilot run) or a replica checkout is a `409`
/// whose `code` names the reason; nothing is submitted. The dashboard has no
/// full re-pilot control, so this never requests a full assessment.
pub(in crate::api) async fn pilot_task_action(
    WsCore(runtime): WsCore,
    Path(id): Path<String>,
) -> Response {
    let submitted = helpers::blocking_join("task pilot submission", move || {
        run_read(
            &runtime,
            RunCommand::submit_task_pilot(
                validate_id(&id),
                Some("dashboard"),
                orbit_types::workflow::JobRunTrigger::dashboard(),
            ),
        )
        .and_then(|submitted| submitted.map_err(Into::into))
    })
    .await;
    match submitted {
        Ok(Ok(submission)) => Json(submission.dashboard_view()).into_response(),
        Ok(Err(error)) => map_runtime_error(error),
        Err(response) => *response,
    }
}

use orbit_common::governance::operation::OperationInput;
use orbit_common::{NotFoundKind, OrbitError, RemoteToolCode};
use orbit_types::task::TASK_SHOW_DELIVERY_FIELD;
use serde_json::{Value, json};

use super::json::{serialize_task_show, task_fields_to_json_from_row};
use super::lifecycle::delivery;
use super::listing::projection_fields;
use crate::OrbitRuntime;
use crate::app::task;
use crate::app::task::TaskRow;
use crate::runtime::Stored;
use crate::runtime::stored::task_access::ListedRow;

/// `orbit.task.show`: the full record, a field projection, or the delivery
/// observation.
pub(super) fn show(runtime: &OrbitRuntime, input: &OperationInput) -> Result<Value, OrbitError> {
    let id = input.required_string("id")?;
    let fields = projection_fields(input)?;
    if fields.as_ref().is_some_and(|projection| {
        projection
            .fields
            .iter()
            .any(|field| field == TASK_SHOW_DELIVERY_FIELD)
    }) {
        return delivery(
            runtime,
            &id,
            fields
                .as_ref()
                .map_or(&[][..], |projection| projection.fields.as_slice()),
            input,
        );
    }
    if input.as_value().get("run_id").is_some() {
        return Err(OrbitError::InvalidInput(format!(
            "`run_id` selects a delivery run and requires `field: \"{TASK_SHOW_DELIVERY_FIELD}\"`"
        )));
    }
    let row = show_task_row(runtime.stored(), &id)?;
    match fields {
        Some(projection) => {
            let projected = task_fields_to_json_from_row(
                runtime,
                &row,
                &projection.fields,
                projection.keyed_single,
            )?;
            Ok(
                if projection.fields.as_slice() == ["terminal"] && !projection.keyed_single {
                    json!({ "terminal": projected })
                } else {
                    projected
                },
            )
        }
        None => serialize_task_show(runtime, &row),
    }
}

/// One show's task row, through this process's task access.
///
/// The row is read once. A missing id returns that error with no second
/// read. Any other failure to read the task falls back to one lightweight
/// listed row, and only when that row reports an unavailable pilot
/// assessment. A worker's rows are the owner's projections: the task access
/// assembles the row from them, and a corrupt bundle asks the owner for
/// `listed_task`.
fn show_task_row(runtime: &Stored, id: &str) -> Result<TaskRow, OrbitError> {
    runtime.task().row_or(id, |error| {
        if is_show_not_found(&error) {
            return Err(error);
        }
        match task::listed_task_row(runtime, id)? {
            ListedRow::Row(row) if pilot_assessment_unavailable(runtime, &row) => Ok(*row),
            ListedRow::Unserved(projected) if unknown_worker_read_projection(&projected) => {
                legacy_listed_show_row(runtime, id, error)
            }
            ListedRow::Row(_) | ListedRow::Absent | ListedRow::Unserved(_) => Err(error),
        }
    })
}

/// Owners that predate the `listed_task` projection still serve the readout
/// through the workspace list. A current owner never takes this path.
// compat-until: 2026-12-14 (50d3058e6175, ORB-24400)
fn legacy_listed_show_row(
    runtime: &Stored,
    id: &str,
    error: OrbitError,
) -> Result<TaskRow, OrbitError> {
    let Some(task) = task::list_tasks(runtime)?
        .into_iter()
        .find(|task| task.id == id)
    else {
        return Err(error);
    };
    let comments = task::get_task_comments(runtime, id)?;
    let row = TaskRow {
        task,
        comments,
        history: task::get_task_history(runtime, id)?,
        artifacts: task::get_task_artifact_manifest(runtime, id)?,
    };
    if pilot_assessment_unavailable(runtime, &row) {
        Ok(row)
    } else {
        Err(error)
    }
}

fn pilot_assessment_unavailable(runtime: &Stored, row: &TaskRow) -> bool {
    crate::app::task::pilot::task_pilot_warning_findings(runtime, &row.task, &row.comments, &|_| {
        false
    })
    .iter()
    .any(|finding| finding.kind == "pilot_assessment_unavailable")
}

fn is_show_not_found(error: &OrbitError) -> bool {
    matches!(
        error,
        OrbitError::NotFound {
            kind: NotFoundKind::Task,
            ..
        } | OrbitError::RemoteTool {
            code: RemoteToolCode::NotFound,
            ..
        }
    )
}

fn unknown_worker_read_projection(error: &OrbitError) -> bool {
    error.to_string().contains("unknown worker read projection")
}

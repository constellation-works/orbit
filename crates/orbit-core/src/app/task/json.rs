use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use orbit_common::OrbitError;
use orbit_types::task::{
    ArtifactPresentation, Task, TaskArtifact, TaskComment, artifact_presentation,
    history_note_summary,
};
use serde_json::{Map, Value, json};

use super::{
    TaskLintReport, TaskRow, task_fields_response_json_projected_hydrated, task_record_json,
    task_reference_status_index, task_row_with_sidecars, task_show_json,
};
use crate::app::tool_fields::serialize_error;
use crate::runtime::Run;

/// How many history rows an unprojected `orbit.task.show` answer holds.
const SHOW_HISTORY_ROWS: usize = 20;

/// How many comments an unprojected `orbit.task.show` answer holds.
const SHOW_COMMENT_ROWS: usize = 20;

/// The longest JSON history note, in characters, an unprojected answer carries
/// whole.
const SHOW_NOTE_MAX_CHARS: usize = 1_000;

/// Beside `history` when rows are left out: how many.
const SHOW_HISTORY_OMITTED: &str = "history_omitted";

/// Beside `comments` when entries are left out: how many.
const SHOW_COMMENTS_OMITTED: &str = "comments_omitted";

/// On a history row whose `note` is a summary of the stored one.
const SHOW_NOTE_SUMMARIZED: &str = "note_summarized";

/// The sidecars an unprojected answer shortens.
const SHOW_BOUNDED_SIDECARS: [&str; 2] = ["history", "comments"];

pub(crate) fn serialize_task(runtime: &Run, task: &Task) -> Result<Value, OrbitError> {
    let status_by_id = task_reference_status_index(runtime.stored(), task)?;
    let row = task_row_with_sidecars(runtime.stored(), task.clone())?;
    task_record_json(runtime, &row, &status_by_id).map(Value::Object)
}

/// The unprojected `orbit.task.show` answer: [`task_show_json`], with the
/// append-heavy sidecars bounded. `history` keeps its newest
/// [`SHOW_HISTORY_ROWS`] rows and `comments` its newest [`SHOW_COMMENT_ROWS`],
/// a JSON history note over [`SHOW_NOTE_MAX_CHARS`] is summarized, and a
/// task-pilot receipt that names an assessment artifact carries its summary as
/// `message`. A `fields` projection reads all of these as stored.
pub(crate) fn serialize_task_show(runtime: &Run, row: &TaskRow) -> Result<Value, OrbitError> {
    let status_by_id = task_reference_status_index(runtime.stored(), &row.task)?;
    let mut object = task_show_json(runtime, row, &status_by_id)?;
    keep_newest(
        &mut object,
        "history",
        SHOW_HISTORY_ROWS,
        SHOW_HISTORY_OMITTED,
    );
    summarize_history_notes(&mut object);
    // Receipts pair with `row.comments` by position, so summarize before
    // dropping the oldest.
    summarize_pilot_receipts(&mut object, &row.comments);
    keep_newest(
        &mut object,
        "comments",
        SHOW_COMMENT_ROWS,
        SHOW_COMMENTS_OMITTED,
    );
    Ok(Value::Object(object))
}

/// Keep the newest `keep` entries of the `field` sidecar, in stored order, and
/// count any left out under `omitted_key`.
fn keep_newest(object: &mut Map<String, Value>, field: &str, keep: usize, omitted_key: &str) {
    let Some(Value::Array(entries)) = object.get_mut(field) else {
        return;
    };
    let omitted = entries.len().saturating_sub(keep);
    if omitted > 0 {
        entries.drain(..omitted);
        object.insert(omitted_key.into(), json!(omitted));
    }
}

/// Replace each long JSON history note with its one-line summary and mark the
/// row. A note that is not a JSON record summarizes to itself and stays whole.
fn summarize_history_notes(object: &mut Map<String, Value>) {
    let Some(Value::Array(rows)) = object.get_mut("history") else {
        return;
    };
    for row in rows.iter_mut().filter_map(Value::as_object_mut) {
        let Some(summary) = row
            .get("note")
            .and_then(Value::as_str)
            .filter(|note| note.chars().count() > SHOW_NOTE_MAX_CHARS)
            .and_then(|note| Some(history_note_summary(note)).filter(|summary| summary != note))
        else {
            continue;
        };
        row.insert("note".into(), Value::String(summary));
        row.insert(SHOW_NOTE_SUMMARIZED.into(), Value::Bool(true));
    }
}

/// State each artifact-backed pilot receipt once: the summary becomes the
/// `message`, and the artifact path, digest and operation id stay beside it.
/// `comments` are the records `object` serialized, in the same order. A
/// receipt holding its assessment inline keeps its `message`, as no artifact
/// has that text.
fn summarize_pilot_receipts(object: &mut Map<String, Value>, comments: &[TaskComment]) {
    let Some(Value::Array(values)) = object.get_mut("comments") else {
        return;
    };
    for (value, comment) in values.iter_mut().zip(comments) {
        let Some(view) = comment
            .pilot_comment_view()
            .filter(|view| view.assessment_artifact.is_some())
        else {
            continue;
        };
        let Some(value) = value.as_object_mut() else {
            continue;
        };
        value.insert("message".into(), Value::String(view.summary));
        if let Some(Value::Object(pilot)) = value.get_mut("pilot") {
            pilot.shift_remove("summary");
        }
        // An older receipt names its operation only inside the message.
        if let Some(receipt) = comment.receipt() {
            value
                .entry("operation_id")
                .or_insert_with(|| receipt.operation_id.into());
        }
    }
}

/// Whether [`serialize_task_show`] shortened anything in `answer`. An answer
/// from a host that serves the whole record says no.
fn is_bounded_show(answer: &Value) -> bool {
    let entries = |field| {
        answer
            .get(field)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    };
    answer.get(SHOW_HISTORY_OMITTED).is_some()
        || answer.get(SHOW_COMMENTS_OMITTED).is_some()
        || entries("history").any(|row| row.get(SHOW_NOTE_SUMMARIZED).is_some())
        || entries("comments").any(|comment| {
            comment.get("pilot").is_some_and(|pilot| {
                pilot.get("assessment_artifact").is_some() && pilot.get("summary").is_none()
            })
        })
}

/// Give a surface that shows the whole record the stored `history` and
/// `comments` of an unprojected `orbit.task.show` answer. When the answer was
/// shortened, `read` makes the same call again with `input` narrowed to those
/// two fields, over whichever route answered the first.
pub fn complete_task_show(
    mut answer: Value,
    input: &Value,
    read: impl FnOnce(Value) -> Result<Value, OrbitError>,
) -> Result<Value, OrbitError> {
    if !is_bounded_show(&answer) {
        return Ok(answer);
    }
    let mut projection = input.clone();
    if let Some(projection) = projection.as_object_mut() {
        projection.insert("fields".into(), json!(SHOW_BOUNDED_SIDECARS));
    }
    let mut stored = read(projection)?;
    let Some(object) = answer.as_object_mut() else {
        return Ok(answer);
    };
    for field in SHOW_BOUNDED_SIDECARS {
        let value = stored.get_mut(field).map(Value::take).ok_or_else(|| {
            OrbitError::Execution(format!("task show answered without `{field}`"))
        })?;
        object.insert(field.into(), value);
    }
    object.shift_remove(SHOW_HISTORY_OMITTED);
    object.shift_remove(SHOW_COMMENTS_OMITTED);
    Ok(answer)
}

pub(crate) fn serialize_task_lint_report(report: &TaskLintReport) -> Result<Value, OrbitError> {
    serde_json::to_value(report).map_err(serialize_error("serialize task lint report"))
}

/// One task reduced to the requested show fields, over the row
/// `orbit.task.show` already hydrated,
/// so its sidecar fields do not re-read the store.
pub(crate) fn task_fields_to_json_from_row(
    runtime: &Run,
    row: &TaskRow,
    fields: &[String],
    keyed_single: bool,
) -> Result<Value, OrbitError> {
    task_fields_response_json_projected_hydrated(
        runtime,
        &row.task,
        Some(row),
        fields,
        keyed_single,
        None,
    )
}

/// Project one stored artifact into the read payload returned by
/// `orbit.task.artifact.get`.
///
/// The bytes are carried in exactly one field so a caller never has to guess
/// which to trust: `content` for UTF-8 text, `content_base64` otherwise.
/// `presentation` states whether the payload may be rendered, and is the same
/// classification the dashboard applies, so the two surfaces cannot disagree
/// about whether something is a safe image.
///
/// Bounded by the shared attach limit. An oversize artifact is a clear error
/// rather than a truncated payload, because a partial image is indistinguishable
/// from a corrupt one; the dashboard download route still serves it whole.
pub(crate) fn serialize_task_artifact_read(
    task_id: &str,
    artifact: &TaskArtifact,
) -> Result<Value, OrbitError> {
    let size = artifact.content.len();
    artifact.validate_inline_size(task_id)?;

    let presentation = artifact_presentation(&artifact.media_type, &artifact.content);
    let mut object = Map::new();
    object.insert("id".to_string(), Value::String(task_id.to_string()));
    object.insert("path".to_string(), Value::String(artifact.path.clone()));
    object.insert(
        "media_type".to_string(),
        Value::String(artifact.media_type.clone()),
    );
    object.insert("size".to_string(), Value::Number(size.into()));
    if let Some(created_by) = &artifact.created_by {
        object.insert("created_by".to_string(), Value::String(created_by.clone()));
    }
    object.insert(
        "presentation".to_string(),
        Value::String(presentation.as_str().to_string()),
    );
    match presentation {
        ArtifactPresentation::Text => {
            let content = artifact.text_content().ok_or_else(|| {
                OrbitError::Execution(format!(
                    "artifact '{}' on task '{task_id}' classified as text but is not UTF-8",
                    artifact.path
                ))
            })?;
            object.insert("encoding".to_string(), Value::String("utf8".to_string()));
            object.insert("content".to_string(), Value::String(content.to_string()));
        }
        ArtifactPresentation::Image | ArtifactPresentation::Opaque => {
            object.insert("encoding".to_string(), Value::String("base64".to_string()));
            object.insert(
                "content_base64".to_string(),
                Value::String(BASE64_STANDARD.encode(&artifact.content)),
            );
        }
    }
    Ok(Value::Object(object))
}

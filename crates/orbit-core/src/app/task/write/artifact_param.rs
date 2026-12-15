//! The artifact put handler, the update parameter parsers and the write response helpers.

use orbit_common::OrbitError;
use orbit_common::protocol::tool_input::{
    optional_csv_or_string_list_alias, optional_raw_string, optional_string,
    optional_string_list_alias, required_string,
};
use orbit_types::task::{
    TaskArtifact, TaskHoldInput, TaskHoldText, TaskStatus, canonical_artifact_path,
    is_task_show_projection_field, unknown_task_show_field_message,
};
use serde_json::{Map, Value, json};
#[cfg(feature = "test-support")]
use std::cell::RefCell;
use std::collections::HashMap;

use super::add_update::{TaskWriteOutput, write_screen};
use super::response::STORED_ARTIFACTS_KEY;
use crate::app::task::ToolCaller;
use crate::app::task::input::{
    parse_artifacts, parse_assessed_task_complexity, parse_optional_not_before,
    parse_optional_task_origin, parse_relations, parse_task_type,
};
use crate::app::task::{self};
use crate::app::task::{ContextCreationAuthorization, TaskUpdateParams};
use crate::app::task::{
    ScreenedTaskWrite, TaskFieldProjection, TaskUpdateAuthority, TaskWriteResponsePolicy,
    screened_task_write_response_json,
};
use crate::app::tool_fields::{empty_string_to_none, optional_bool_alias, parse_task_priority};
use crate::runtime::Run;

#[cfg(feature = "test-support")]
type ArtifactPutAfterWriteHook = Box<dyn FnOnce()>;

#[cfg(feature = "test-support")]
thread_local! {
    static ARTIFACT_PUT_AFTER_WRITE_HOOK: RefCell<Option<ArtifactPutAfterWriteHook>> =
        const { RefCell::new(None) };
}

/// `orbit.task.artifact.put`: store a prepared artifact payload through the
/// task update write.
pub(in crate::app::task) fn artifact_put(
    runtime: &Run,
    caller: ToolCaller<'_>,
    input: &Value,
    operator: bool,
) -> Result<TaskWriteOutput, OrbitError> {
    let origin = runtime.stored().artifact_origin(caller.session_context);
    let id = required_string(input, &["id"], "id")?;
    let upserts = parse_artifacts(input)?;
    let stored_artifacts = stored_artifact_receipts(&upserts)?;
    let params = TaskUpdateParams {
        trusted_artifact_origin: origin,
        upsert_artifacts: upserts,
        ..TaskUpdateParams::default()
    };
    // Preserve the authenticated native operator decision, using the same
    // screened lifecycle write as `task update --artifact`. A transport or
    // worker call keeps the owner-aware tool path even on a human host.
    // The shared writer classifier still refuses agent identities/envelopes;
    // labels, omitted models and operator overrides cannot erase them.
    let native_operator = operator
        && !runtime.base().environment().agent_context_declared
        && caller.session_context.transport.is_none()
        && caller.session_context.worker_invocation.is_none();
    let screen = write_screen(
        runtime.base().env(),
        native_operator,
        false,
        caller.reservation_owner,
    );
    let written = if native_operator {
        task::update_task_screened(
            runtime,
            &id,
            params,
            &screen,
            TaskUpdateAuthority::Lifecycle,
            caller.agent,
            caller.model,
        )?
    } else {
        task::update_task_screened_for_tool(
            runtime,
            &id,
            params,
            &screen,
            caller.agent,
            caller.model,
            None,
        )?
    };
    #[cfg(feature = "test-support")]
    run_artifact_put_after_write_hook();
    let mut output = screened_write_response(runtime, &written, None)?;
    insert_stored_artifacts(&stored_artifacts, &mut output.response);
    if let Some(attachment) = &written.resident_mandate_attachment {
        attachment.insert_artifact_put_fields(&mut output.response);
    }
    Ok(output)
}

/// Capture the metadata the store will publish from the exact upserts. If a
/// batch names one canonical path more than once, retain the last entry's
/// metadata for each occurrence, matching the final manifest contents.
fn stored_artifact_receipts(upserts: &[TaskArtifact]) -> Result<Vec<Value>, OrbitError> {
    let mut paths = Vec::with_capacity(upserts.len());
    let mut receipts_by_path = HashMap::with_capacity(upserts.len());
    for artifact in upserts {
        let path = canonical_artifact_path(&artifact.path)?;
        paths.push(path.clone());
        receipts_by_path.insert(
            path.clone(),
            json!({
                "path": path,
                "size": artifact.content.len(),
                "media_type": artifact.media_type,
            }),
        );
    }
    Ok(paths
        .iter()
        .filter_map(|path| receipts_by_path.get(path).cloned())
        .collect())
}

/// Name the artifacts a put stored, as they are stored: canonical `path`,
/// `size` in bytes and `media_type`, so one call confirms the attach.
fn insert_stored_artifacts(stored_artifacts: &[Value], response: &mut Value) {
    let Some(object) = response.as_object_mut() else {
        return;
    };
    object.insert(
        STORED_ARTIFACTS_KEY.to_string(),
        Value::Array(stored_artifacts.to_vec()),
    );
}

/// The write response in the tool host's compact/projected profile:
/// the shared projection plus, only when non-empty, the write's
/// `warnings` and `context_files_unverified` selectors.
pub(super) fn screened_write_response(
    runtime: &Run,
    written: &ScreenedTaskWrite,
    fields: Option<&TaskFieldProjection>,
) -> Result<TaskWriteOutput, OrbitError> {
    let persisted_id = written.task.id.clone();
    let response = screened_task_write_response_json(
        runtime,
        written,
        &TaskWriteResponsePolicy::from_fields(fields),
    )?;
    Ok(TaskWriteOutput {
        response,
        persisted_id,
    })
}

pub(super) fn update_object_fields(input: &Value) -> Result<&Map<String, Value>, OrbitError> {
    input.as_object().ok_or_else(|| {
        OrbitError::InvalidInput("orbit.task.update input must be an object".to_string())
    })
}

fn optional_plan(input: &Value) -> Result<Option<String>, OrbitError> {
    match input.get("plan") {
        None => Ok(None),
        Some(Value::String(raw)) => Ok(Some(raw.to_string())),
        Some(_) => Err(OrbitError::InvalidInput(
            "`plan` must be a string".to_string(),
        )),
    }
}

pub(super) fn parse_hold(input: &Value) -> Result<Option<TaskHoldInput>, OrbitError> {
    let Some(hold) = input.get("hold") else {
        return Ok(None);
    };
    if hold.as_object().is_some_and(Map::is_empty) {
        return Ok(Some(TaskHoldInput::Release));
    }
    let text: TaskHoldText = serde_json::from_value(hold.clone()).map_err(|_| {
        OrbitError::InvalidInput(
            "hold must be an object with string fields reason and until".into(),
        )
    })?;
    text.validate()?;
    Ok(Some(TaskHoldInput::Set(text)))
}

pub(in crate::app::task) fn task_update_params_from_input(
    input: &Value,
    status: Option<TaskStatus>,
) -> Result<TaskUpdateParams, OrbitError> {
    Ok(TaskUpdateParams {
        trusted_artifact_origin: None,
        title: optional_string(input, "title")?,
        description: input
            .get("description")
            .map(|value| {
                value.as_str().map(ToOwned::to_owned).ok_or_else(|| {
                    OrbitError::InvalidInput("`description` must be a string".to_string())
                })
            })
            .transpose()?,
        acceptance_criteria: optional_string_list_alias(input, &["acceptance_criteria"])?,
        dependencies: optional_csv_or_string_list_alias(input, &["dependencies"])?,
        relations: parse_relations(input)?,
        tags: optional_csv_or_string_list_alias(input, &["tags"])?,
        hold: parse_hold(input)?,
        granted_tools: optional_csv_or_string_list_alias(input, &["granted_tools"])?,
        requires_labels: optional_csv_or_string_list_alias(input, &["requires_labels"])?,
        not_before: parse_optional_not_before(input)?,
        plan: optional_plan(input)?,
        execution_summary: optional_raw_string(input, "execution_summary")?,
        comment: optional_string(input, "comment")?,
        review_settlement: None,
        status,
        priority: optional_string(input, "priority")?
            .map(|value| parse_task_priority("priority", &value))
            .transpose()?,
        complexity: optional_string(input, "complexity")?
            .map(|value| parse_assessed_task_complexity("complexity", &value))
            .transpose()?,
        task_type: optional_string(input, "type")?
            .map(|value| parse_task_type("type", &value))
            .transpose()?,
        source_task_id: optional_raw_string(input, "source_task_id")?.map(empty_string_to_none),
        planned_by: optional_raw_string(input, "planned_by")?.map(empty_string_to_none),
        implemented_by: optional_raw_string(input, "implemented_by")?.map(empty_string_to_none),
        pr_status: optional_raw_string(input, "pr_status")?.map(empty_string_to_none),
        job_run_id: optional_raw_string(input, "job_run_id")?.map(empty_string_to_none),
        crew: optional_raw_string(input, "crew")?.map(empty_string_to_none),
        orchestrator: optional_raw_string(input, "orchestrator")?.map(empty_string_to_none),
        origin: parse_optional_task_origin(input, "origin")?,
        context_files: optional_csv_or_string_list_alias(input, &["context_files"])?,
        // Derived from the core's selector screening, never from tool input.
        context_creation: ContextCreationAuthorization::default(),
        // Inline artifacts come only from the CLI's options and the artifact
        // put; the tool refuses an `artifacts` field.
        upsert_artifacts: Vec::new(),
        // Discarding a preserved candidate is an operator decision taken
        // from the CLI (`orbit task update --discard-candidate`).
        discard_candidate: false,
        // Accepting findings is recorded only by the derived decision answer,
        // never from task-update input.
        finding_acceptance: None,
        // Set only by a resident cycle's locked completion audit.
        shortfall_acceptance: None,
        allow_drop_system_tags: optional_bool_alias(input, &["allow_drop_system_tags"])?
            .unwrap_or(false),
    })
}

/// Whether the caller explicitly declared that missing `context_files`
/// selectors are targets the task will create. Internal callers never reach
/// these handlers, so the declaration is the only way for an agent to record
/// a target the task is about to create; it is recorded as durable creation
/// intent rather than skipping validation.
pub(super) fn allows_missing_context(input: &Value) -> Result<bool, OrbitError> {
    Ok(optional_bool_alias(input, &["allow_missing_context"])?.unwrap_or(false))
}

/// Read-only projection controls are accepted by mutating task tools solely
/// for shaping their response. In particular, `comments` and `history` are
/// omitted from the default write response and can be requested explicitly.
/// A `fields` array keeps even one field keyed by name; the `field` alias
/// answers that field's bare value.
pub(in crate::app::task) fn write_response_fields(
    input: &Value,
) -> Result<Option<TaskFieldProjection>, OrbitError> {
    let keyed_single = input.get("fields").is_some();
    let fields = optional_csv_or_string_list_alias(input, &["fields", "field"])?;
    if let Some(fields) = &fields
        && let Some(unknown) = fields
            .iter()
            .find(|field| !is_task_show_projection_field(field))
    {
        return Err(OrbitError::InvalidInput(unknown_task_show_field_message(
            unknown,
        )));
    }
    Ok(fields.map(|fields| TaskFieldProjection::new(fields, keyed_single)))
}

/// Run an operation with a one-shot hook after an artifact put commits and
/// before it projects the response. The previous hook is restored on return
/// or unwind.
#[cfg(feature = "test-support")]
pub fn with_artifact_put_after_write_hook<T>(
    hook: impl FnOnce() + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<ArtifactPutAfterWriteHook>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ARTIFACT_PUT_AFTER_WRITE_HOOK.with(|slot| slot.replace(self.0.take()));
        }
    }

    let _restore =
        Restore(ARTIFACT_PUT_AFTER_WRITE_HOOK.with(|slot| slot.replace(Some(Box::new(hook)))));
    operation()
}

#[cfg(feature = "test-support")]
fn run_artifact_put_after_write_hook() {
    let hook = ARTIFACT_PUT_AFTER_WRITE_HOOK.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

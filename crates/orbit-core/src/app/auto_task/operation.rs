//! The auto-task flows.
//!
//! Every surface reaches these flows through the tool: MCP, `orbit tool
//! run`, and the `orbit auto-task` CLI, whose flags the CLI composes into the
//! structured fields read here. The tool entry checked the input against the
//! verb's spec, so the flows read canonical names and keep only content rules.

use orbit_common::OrbitError;
use orbit_common::governance::auto_task::AutoTaskVerb;
use orbit_common::governance::operation::{OperationInput, OperationVerb};
use orbit_types::task::{TaskComplexity, TaskPriority, TaskStatus, TaskType};
use orbit_types::workflow::automation::WaiveBatchRequest;
use orbit_types::workflow::automation::recovery::{RecoveryRequest, ResetRequest};
use orbit_types::workflow::{AutoTaskDefinition, AutoTaskSchedule, AutoTaskTemplate, DedupePolicy};
use serde::Deserialize;
use serde_json::{Value, json};

use super::delete::{self, AutoTaskDeleteProfile};
use super::mint::{self, AutoTaskMintAdmission, AutoTaskMintProfile};
use super::projection::{self, AutoTaskListingProfile};
use super::review_stop;
use super::{
    AutoTaskAddParams, AutoTaskDeleteParams, AutoTaskTemplatePatch, AutoTaskUpdateParams,
    cursor_state_path, cursor_store,
};
use crate::Core;
use crate::app::automation;
use crate::app::automation::auto_task_enable_preview;
use crate::app::automation::evaluate_auto_task;
use crate::app::automation::inspect_auto_task;
use crate::app::automation::recover_auto_task;
use crate::app::automation::reset_auto_task;
use crate::app::automation::review_crew_overrides_definition;
use crate::app::task;
use crate::app::tool_call::Caller;
use crate::runtime::Base;
use crate::runtime::Run;

/// A field-scoped template edit: absent fields are unchanged and present
/// lists replace the stored ones.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TemplatePatchInput {
    title: Option<String>,
    description: Option<String>,
    acceptance_criteria: Option<Vec<String>>,
    task_type: Option<TaskType>,
    tags: Option<Vec<String>>,
    required_tools: Option<Vec<String>>,
    priority: Option<TaskPriority>,
    complexity: Option<TaskComplexity>,
    crew: Option<String>,
    status: Option<TaskStatus>,
}

impl From<TemplatePatchInput> for AutoTaskTemplatePatch {
    fn from(patch: TemplatePatchInput) -> Self {
        AutoTaskTemplatePatch {
            title: patch.title,
            description: patch.description,
            acceptance_criteria: patch.acceptance_criteria,
            task_type: patch.task_type,
            tags: patch.tags,
            required_tools: patch.required_tools,
            context_files: None,
            priority: patch.priority,
            complexity: patch.complexity.map(Some),
            crew: patch.crew.map(Some),
            status: patch.status,
        }
    }
}

/// Run one auto-task verb. The exhaustive `match` is what makes a spec
/// without a flow a compile error.
pub(super) fn dispatch(
    core: &Core,
    verb: AutoTaskVerb,
    input: &OperationInput,
    caller: &Caller,
) -> Result<Value, OrbitError> {
    let runtime = core.run()?;
    match verb {
        AutoTaskVerb::Add => {
            review_stop::admit_add(runtime, caller, &input.required_string("name")?)?;
            add(runtime, input, None)
        }
        AutoTaskVerb::List => list(runtime, input),
        AutoTaskVerb::Show => show(runtime, input),
        AutoTaskVerb::Update => update(runtime, input, caller),
        AutoTaskVerb::Toggle => toggle(runtime, input, caller),
        AutoTaskVerb::Delete => {
            review_stop::admit_delete(runtime, caller, &input.required_string("name")?)?;
            delete(runtime, input)
        }
        AutoTaskVerb::Restore => to_json(&super::delete::auto_task_restore(
            runtime.stored(),
            &input.required_string("name")?,
        )?),
        AutoTaskVerb::Mint => mint(core, input),
        AutoTaskVerb::Recover => recover(runtime, input),
        AutoTaskVerb::Reset => reset(runtime, input),
    }
}

/// Create from the structured auto-task add fields with an optional initial
/// enabled state. The dashboard operation admits an operator before this
/// runs, since the fields can include tool grants.
pub(super) fn create_from_fields(
    runtime: &Run,
    fields: Value,
    enabled: Option<bool>,
) -> Result<Value, OrbitError> {
    let input = AutoTaskVerb::Add.spec().parse_input(fields)?;
    add(runtime, &input, enabled)
}

fn add(runtime: &Run, input: &OperationInput, enabled: Option<bool>) -> Result<Value, OrbitError> {
    let name = input.required_string("name")?;
    let description = input
        .optional_raw_string("description")?
        .unwrap_or_default();
    let schedule: AutoTaskSchedule = parse_field(input, "schedule", true)?
        .ok_or_else(|| OrbitError::InvalidInput("missing `schedule`".to_string()))?;
    let template: AutoTaskTemplate = parse_field(input, "template", true)?
        .ok_or_else(|| OrbitError::InvalidInput("missing `template`".to_string()))?;
    let dedupe: DedupePolicy = parse_field(input, "dedupe", false)?.unwrap_or_default();

    // Validate before the write, so an ungrantable tool leaves nothing behind.
    let warnings = task::validate_required_tools(runtime, &template.required_tools)?;
    let definition = super::crud::write_new_auto_task(
        runtime,
        AutoTaskAddParams {
            name,
            description,
            schedule,
            template,
            dedupe,
        },
        input
            .optional_string_list("granted_tools")?
            .unwrap_or_default(),
        enabled,
    )?;
    with_warnings(to_json(&definition)?, warnings)
}

/// Definitions whose seeding plugin is off in this workspace are omitted
/// unless `include_inactive_plugins` is true; then each is marked with the
/// plugin and the reason it never fires. A delivery definition this host can
/// never admit carries that reason too. Passing `name` returns that single
/// full definition instead of compact rows.
fn list(runtime: &Run, input: &OperationInput) -> Result<Value, OrbitError> {
    if let Some(name) = input.optional_string("name")? {
        let definition = existing_definition(runtime.base(), &name)?;
        let row =
            super::listing::auto_task_listing_row(runtime.host(), definition, chrono::Utc::now());
        return projection::project_auto_task_listing_row(
            runtime,
            &row,
            AutoTaskListingProfile::Full,
        );
    }
    let include_inactive_plugins = input
        .optional_bool("include_inactive_plugins")?
        .unwrap_or(false);
    list_rows(
        runtime,
        include_inactive_plugins,
        AutoTaskListingProfile::Tool,
    )
}

/// Project every listed definition under `profile`. The CLI uses this with
/// [`AutoTaskListingProfile::Cli`] to retain full definitions.
pub(super) fn list_rows(
    runtime: &Run,
    include_inactive_plugins: bool,
    profile: AutoTaskListingProfile<'_>,
) -> Result<Value, OrbitError> {
    let array = super::listing::auto_task_listing_state(
        runtime.host(),
        include_inactive_plugins,
        chrono::Utc::now(),
    )?
    .rows
    .iter()
    .map(|row| projection::project_auto_task_listing_row(runtime, row, profile))
    .collect::<Result<Vec<Value>, OrbitError>>()?;
    Ok(Value::Array(array))
}

/// One definition with the diagnostics that explain why it did or did not
/// mint: where it is defined, how its settings layer over a bundled body, the
/// host-local scheduler cursor, and a delivery definition's automation state.
fn show(runtime: &Run, input: &OperationInput) -> Result<Value, OrbitError> {
    let name = input.required_string("name")?;
    let definition = existing_definition(runtime.base(), &name)?;
    // A definition listings hide still resolves here, marked inactive.
    let listed = super::scheduler::listed_auto_task(runtime.host(), definition);
    let mut value = projection::auto_task_definition_document(
        &listed,
        automation::auto_task_enabled(runtime.base(), &listed.definition),
        listed.skipped_reason.as_deref(),
    )?;
    let (definition_root, definition_path) =
        super::read::auto_task_read_source(runtime.base(), &name)?
            .ok_or_else(|| super::read::auto_task_missing(runtime.base(), &name, true))?;
    value["definition_source"] = json!({
        "root": definition_root,
        "path": definition_path,
    });
    match super::setting::auto_task_layering(runtime.base(), &name) {
        Ok(layering) => value["layering"] = json!(layering),
        Err(error) => value["layering_error"] = json!(error.to_string()),
    }
    // An unreadable cursor file is reported, never rendered as "never
    // observed".
    match cursor_store(&cursor_state_path(&runtime.base().paths().state_dir))
        .read()
        .auto_task()
        .get()
    {
        Ok(state) => {
            value["cursor"] = match state.definitions.get(&name) {
                Some(cursor) => serde_json::to_value(cursor)
                    .map_err(|error| OrbitError::Io(format!("encode cursor: {error}")))?,
                None => Value::Null,
            };
        }
        Err(error) => value["cursor_state_error"] = json!(error.to_string()),
    }
    let definition = listed.definition;
    if let Some(note) = review_crew_overrides_definition(runtime.base(), &definition) {
        value["crew_overridden"] = json!(note);
    }
    if let Some(condition) = projection::auto_task_condition_document(runtime.host(), &definition) {
        value["condition"] = condition;
    }
    if matches!(definition.schedule, AutoTaskSchedule::Deliveries { .. }) {
        let diagnostic = if input.optional_bool("preview")?.unwrap_or(false) {
            evaluate_auto_task(runtime, &definition, true, chrono::Utc::now())?
        } else {
            inspect_auto_task(runtime, &definition, chrono::Utc::now())?
        };
        value["automation"] = serde_json::to_value(&diagnostic)
            .map_err(|e| OrbitError::InvalidInput(e.to_string()))?;
    }
    Ok(value)
}

fn update(runtime: &Run, input: &OperationInput, caller: &Caller) -> Result<Value, OrbitError> {
    let name = input.required_string("name")?;
    // The tool's `template` is a full replacement, including defaults for
    // omitted fields. `template_patch`, which the CLI composes from its flags,
    // changes only the fields it names, merged under the edit lock.
    let template = match (
        parse_field::<AutoTaskTemplate>(input, "template", false)?,
        parse_field::<TemplatePatchInput>(input, "template_patch", false)?,
    ) {
        (Some(_), Some(_)) => {
            return Err(OrbitError::InvalidInput(
                "`template` and `template_patch` are mutually exclusive".to_string(),
            ));
        }
        (Some(template), None) => Some(template.into()),
        (None, Some(patch)) => Some(patch.into()),
        (None, None) => None,
    };
    let params = AutoTaskUpdateParams {
        waive_batch: parse_field::<WaiveBatchRequest>(input, "waive_batch", false)?,
        description: input.optional_raw_string("description")?,
        schedule: parse_field(input, "schedule", false)?,
        dedupe: parse_field(input, "dedupe", false)?,
        template,
        enabled: input.optional_bool("enabled")?,
        granted_tools: input.optional_string_list("granted_tools")?,
        adopt_bundled_contract: input
            .optional_bool("adopt_bundled_contract")?
            .unwrap_or(false),
    };
    if let Some(waiver) = &params.waive_batch {
        review_stop::admit_batch_waiver(runtime, caller, &name, &waiver.batch_id)?;
    }
    if params.enabled == Some(false) {
        review_stop::admit_switch_off(runtime, caller, &name)?;
    }
    let waived = params.waive_batch.is_some();
    let (definition, forked) =
        super::crud::auto_task_update_with_fork(runtime, &name, params, |before, after| {
            review_stop::admit_edit(runtime, caller, before, after)
        })?;
    let mut response = to_json(&definition)?;
    response["effective_enabled"] =
        json!(automation::auto_task_enabled(runtime.base(), &definition));
    if let Some(forked) = forked {
        response["forked"] = json!(forked);
    }
    let mut warnings = super::crud::auto_task_update_tool_warnings(runtime, &definition, waived)?;
    // An edited crew the review pool replaces would otherwise read as applied.
    warnings.extend(review_crew_overrides_definition(
        runtime.base(),
        &definition,
    ));
    with_warnings(response, warnings)
}

fn toggle(runtime: &Run, input: &OperationInput, caller: &Caller) -> Result<Value, OrbitError> {
    let name = input.required_string("name")?;
    let enabled = match input.required_string("state")?.as_str() {
        "on" => true,
        "off" => false,
        other => {
            return Err(OrbitError::InvalidInput(format!(
                "`state` must be `on` or `off`, not `{other}`"
            )));
        }
    };
    let condition = super::crud::auto_task_show(runtime.base(), &name)?.is_some_and(|definition| {
        matches!(definition.schedule, AutoTaskSchedule::Condition { .. })
    });
    if input.optional_bool("dry_run")?.unwrap_or(false) {
        if !enabled {
            return Err(OrbitError::InvalidInput(
                "--dry-run previews enabling a condition definition; use `on`".into(),
            ));
        }
        let preview = auto_task_enable_preview(runtime, &name)?;
        return serde_json::to_value(&preview)
            .map_err(|error| OrbitError::Io(format!("encode enable preview: {error}")));
    }
    if !enabled {
        review_stop::admit_switch_off(runtime, caller, &name)?;
    }
    // Enabling a condition runs its dry run first; the write refuses
    // `too_many_matches` itself, and the preview says what the enable did.
    let preview = (enabled && condition)
        .then(|| auto_task_enable_preview(runtime, &name))
        .transpose()?;
    let mut value = to_json(&super::toggle::auto_task_toggle(runtime, &name, enabled)?)?;
    if let Some(preview) = preview {
        value["enable_preview"] = serde_json::to_value(&preview)
            .map_err(|error| OrbitError::Io(format!("encode enable preview: {error}")))?;
    }
    Ok(value)
}

fn delete(runtime: &Run, input: &OperationInput) -> Result<Value, OrbitError> {
    let report = super::delete::auto_task_delete(
        runtime,
        AutoTaskDeleteParams {
            name: input.required_string("name")?,
            reason: input.optional_string("reason")?,
            force: input.optional_bool("force")?.unwrap_or(false),
        },
    )?;
    delete::project_auto_task_delete_receipt(&report, AutoTaskDeleteProfile::Tool)
}

/// Mint one task from a definition on demand. `mint::auto_task_mint_command`
/// owns the admission rule and delegates creation to `crud::auto_task_mint`.
fn mint(core: &Core, input: &OperationInput) -> Result<Value, OrbitError> {
    let report = mint::auto_task_mint_command(
        core,
        &input.required_string("name")?,
        AutoTaskMintAdmission::Unconditional,
    )?;
    mint::project_auto_task_mint_receipt(core, &report, AutoTaskMintProfile::Tool)
}

/// Recover a delivery consumer stalled by settings or rebased history.
/// Without an applying request this is a read-only preview.
fn recover(runtime: &Run, input: &OperationInput) -> Result<Value, OrbitError> {
    let name = input.required_string("name")?;
    let request = RecoveryRequest {
        adopt_settings: input.optional_bool("adopt_settings")?.unwrap_or(false),
        reissue_action: input.optional_bool("reissue_action")?.unwrap_or(false),
        replay_history: input.optional_bool("replay_history")?.unwrap_or(false),
        reason: input.optional_string("reason")?.unwrap_or_default(),
    };
    if request.replay_history && (request.adopt_settings || request.reissue_action) {
        return Err(OrbitError::InvalidInput(
            "`replay_history` cannot be combined with `adopt_settings` or `reissue_action`"
                .to_string(),
        ));
    }
    let definition = if request.mutates() {
        super::crud::require_local_auto_task(runtime.base(), &name)?
    } else {
        existing_definition(runtime.base(), &name)?
    };
    let preview = recover_auto_task(runtime, &definition, &request, chrono::Utc::now())?;
    serde_json::to_value(&preview).map_err(|error| OrbitError::InvalidInput(error.to_string()))
}

/// Forget one delivery consumer's coverage debt and re-baseline it. Without a
/// `reason` this only previews what would be forgotten.
fn reset(runtime: &Run, input: &OperationInput) -> Result<Value, OrbitError> {
    let name = input.required_string("name")?;
    let request = ResetRequest {
        reason: input.optional_string("reason")?.unwrap_or_default(),
        force: input.optional_bool("force")?.unwrap_or(false),
    };
    let definition = if request.mutates() {
        super::crud::require_local_auto_task(runtime.base(), &name)?
    } else {
        existing_definition(runtime.base(), &name)?
    };
    let preview = reset_auto_task(runtime, &definition, &request, chrono::Utc::now())?;
    serde_json::to_value(&preview).map_err(|error| OrbitError::InvalidInput(error.to_string()))
}

fn existing_definition(runtime: &Base, name: &str) -> Result<AutoTaskDefinition, OrbitError> {
    super::crud::auto_task_show(runtime, name)?
        .ok_or_else(|| super::read::auto_task_missing(runtime, name, true))
}

fn with_warnings(mut response: Value, warnings: Vec<String>) -> Result<Value, OrbitError> {
    if !warnings.is_empty()
        && let Some(object) = response.as_object_mut()
    {
        object.insert("warnings".to_string(), json!(warnings));
    }
    Ok(response)
}

/// Deserialize a structured field into a typed value. `required` only
/// affects the error when the field is present-but-malformed; an absent field
/// always yields `Ok(None)`.
fn parse_field<T: serde::de::DeserializeOwned>(
    input: &OperationInput,
    field: &str,
    required: bool,
) -> Result<Option<T>, OrbitError> {
    match input.as_value().get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => serde_json::from_value(value.clone())
            .map(Some)
            .map_err(|error| {
                let context = if required { "required " } else { "" };
                OrbitError::InvalidInput(format!("invalid {context}`{field}`: {error}"))
            }),
    }
}

fn to_json(definition: &AutoTaskDefinition) -> Result<Value, OrbitError> {
    serde_json::to_value(definition)
        .map_err(|error| OrbitError::Io(format!("encode auto-task: {error}")))
}

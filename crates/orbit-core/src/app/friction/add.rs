//! `add`: append a friction report.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::governance::friction::{normalize_friction_tag_aliases, normalize_title};
use orbit_common::governance::operation::OperationInput;
use orbit_store::contract::FrictionAddParams;
use serde_json::Value;

use super::record::record_to_json_with_tag_normalizations;
use crate::app::task::record_actor::write_provenance;
use crate::runtime::Stored;
use crate::runtime::stored::friction::WorkspaceFrictions;
use crate::runtime::stored::friction::store_for;
use crate::unit::friction::identify;
use crate::unit::friction::render_applicability;
use crate::unit::friction::workspace_names;

pub(super) fn add(
    runtime: &Stored,
    input: &OperationInput,
    model: Option<String>,
) -> Result<Value, OrbitError> {
    // Ordinary MCP sessions (including federated destinations) have no
    // execution model. Match task writes by using the receiving process's
    // resolved actor instead of requiring a caller to supply provenance.
    runtime.base().ensure_registered_record_workspace()?;
    let actor = write_provenance(runtime.base().actor_label()).actor;
    let model = model.or_else(|| {
        actor
            .as_ref()
            .map(|actor| actor.model.as_ref().unwrap_or(&actor.label).clone())
    });
    let (mut params, substitutions) = add_params(input, model)?;
    params.actor = actor;
    if let Some(task_id) = params.during_task.as_deref() {
        runtime.ensure_friction_task_exists(task_id)?;
    }
    let frictions = store_for(runtime)?;
    resolve_applicability(runtime, &mut params, &frictions.tags()?)?;
    let stored = frictions.add(params)?;
    submitted_record_json(runtime, &frictions, stored, substitutions)
}

pub(crate) fn submitted_record_json(
    runtime: &crate::runtime::Stored,
    frictions: &WorkspaceFrictions,
    stored: orbit_store::contract::StoredFrictionRecord,
    substitutions: Vec<(String, String)>,
) -> Result<Value, OrbitError> {
    let canonical_id = frictions
        .canonical_ids(&[stored.record.id.as_str()])?
        .remove(&stored.record.id);
    let targets = stored.applicable_workspace_ids.clone();
    let mut record = record_to_json_with_tag_normalizations(stored, substitutions)?;
    if !targets.is_empty() {
        render_applicability(&mut record, &targets, &workspace_names(runtime));
    }
    Ok(identify(
        record,
        frictions.workspace_id(),
        canonical_id.as_deref(),
    ))
}

pub(crate) fn add_params(
    input: &OperationInput,
    model: Option<String>,
) -> Result<(FrictionAddParams, Vec<(String, String)>), OrbitError> {
    let body = input.required_string("body")?;
    let title = input
        .optional_raw_string("title")?
        .map(|raw| normalize_title(&raw))
        .transpose()?;
    let tags = input.optional_string_list("tags")?.unwrap_or_default();
    let (tags, substitutions) = normalize_tags(tags);
    let during_task = input.optional_string("during_task")?;
    let model = model
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            OrbitError::InvalidInput(
                "orbit.friction action add needs a session model (crew config, or --model on the CLI)"
                    .to_string(),
            )
        })?;
    Ok((
        FrictionAddParams {
            actor: None,
            model,
            title,
            body,
            tags,
            status: orbit_types::record::FrictionStatus::Open,
            during_task,
            applicable_workspace_ids: Vec::new(),
            created_at: Utc::now(),
        },
        substitutions,
    ))
}

pub(super) fn normalize_tags(tags: Vec<String>) -> (Vec<String>, Vec<(String, String)>) {
    // Taxonomy aliases fold case, but workspace selectors keep the spelling
    // that the registry resolves.
    let (workspace, taxonomy): (Vec<_>, _) = tags.into_iter().partition(|tag| {
        tag.trim()
            .split_once(':')
            .is_some_and(|(prefix, _)| prefix.eq_ignore_ascii_case("workspace"))
    });
    let (mut tags, substitutions) = normalize_friction_tag_aliases(taxonomy);
    tags.extend(workspace);
    (tags, substitutions)
}

pub(crate) fn resolve_applicability(
    runtime: &crate::runtime::Stored,
    params: &mut FrictionAddParams,
    taxonomy: &[String],
) -> Result<(), OrbitError> {
    let (tags, targets) =
        super::tags::split_applicability(runtime, std::mem::take(&mut params.tags), taxonomy, &[])?;
    params.tags = tags;
    params.applicable_workspace_ids = targets;
    Ok(())
}

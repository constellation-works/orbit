//! The wire form of a friction record, and the status names the flows share.

use std::str::FromStr;

use orbit_common::OrbitError;
use orbit_store::contract::{FrictionRehomeOutcome, StoredFrictionRecord};
use orbit_types::record::FrictionStatus;
use serde_json::{Value, json};

use crate::runtime::RuntimeKernel;
use crate::unit::friction::{identify, record_to_json, render_applicability, workspace_names};

/// The resolved source record, with the owning workspace's copy as
/// `rehomed_as` and any tags the target taxonomy lacks as `dropped_tags`.
/// Both ends carry their own canonical ID and origin workspace, so each stays
/// addressable after the move.
pub(super) fn rehome_to_json(
    runtime: &RuntimeKernel,
    outcome: FrictionRehomeOutcome,
    substitutions: Vec<(String, String)>,
) -> Result<Value, OrbitError> {
    let source_workspace = runtime.workspace_id()?;
    let source_id = outcome.source.record.id.clone();
    let target_id = outcome.target.record.id.clone();
    let records = runtime.sqlite_store()?;
    let snapshot = records.read()?;
    let canonical = |workspace_id: &str, id: &str| {
        snapshot
            .friction()
            .canonical_ids(workspace_id, &[id])
            .map(|mut found| found.remove(id))
    };
    let source_targets = outcome.source.applicable_workspace_ids.clone();
    let target_targets = outcome.target.applicable_workspace_ids.clone();
    let names = if source_targets.is_empty() && target_targets.is_empty() {
        Default::default()
    } else {
        workspace_names(runtime)
    };
    let source_canonical = canonical(&source_workspace, &source_id)?;
    let target_canonical = canonical(&outcome.target_workspace_id, &target_id)?;
    let mut value = identify(
        record_to_json_with_tag_normalizations(outcome.source, substitutions)?,
        &source_workspace,
        source_canonical.as_deref(),
    );
    render_applicability(&mut value, &source_targets, &names);
    let mut rehomed = identify(
        record_to_json(outcome.target)?,
        &outcome.target_workspace_id,
        target_canonical.as_deref(),
    );
    render_applicability(&mut rehomed, &target_targets, &names);
    if let Some(object) = value.as_object_mut() {
        object.insert("rehomed_as".to_string(), rehomed);
        if !outcome.dropped_tags.is_empty() {
            object.insert("dropped_tags".to_string(), json!(outcome.dropped_tags));
        }
    }
    Ok(value)
}

pub(super) fn parse_status(raw: &str) -> Result<FrictionStatus, OrbitError> {
    FrictionStatus::from_str(raw)
        .map_err(|error| OrbitError::InvalidInput(format!("`status` {error}")))
}

pub(crate) fn record_to_json_with_tag_normalizations(
    stored: StoredFrictionRecord,
    substitutions: Vec<(String, String)>,
) -> Result<Value, OrbitError> {
    let mut value = record_to_json(stored)?;
    if !substitutions.is_empty()
        && let Some(object) = value.as_object_mut()
    {
        object.insert(
            "tag_normalizations".to_string(),
            json!(
                substitutions
                    .into_iter()
                    .map(|(input, stored)| json!({ "input": input, "stored": stored }))
                    .collect::<Vec<_>>()
            ),
        );
    }
    Ok(value)
}

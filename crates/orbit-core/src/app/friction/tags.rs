//! `tags`: list the configured taxonomy tags.

use orbit_common::OrbitError;
use serde_json::{Value, json};

use crate::OrbitRuntime;

pub(super) fn tags(runtime: &OrbitRuntime) -> Result<Value, OrbitError> {
    Ok(json!(
        crate::runtime::stored::friction::store_for(runtime)?.tags()?
    ))
}

/// Keep configured taxonomy spellings, including custom workspace-prefixed
/// names. Only unclaimed names in that namespace become applicability tags.
pub(crate) fn split_applicability(
    runtime: &crate::runtime::RuntimeKernel,
    tags: Vec<String>,
    taxonomy: &[String],
    current_targets: &[String],
) -> Result<(Vec<String>, Vec<String>), OrbitError> {
    let mut categories = Vec::new();
    let mut targets = std::collections::BTreeSet::new();
    for tag in tags {
        let tag = tag.trim();
        let category = tag.to_ascii_lowercase();
        if let Some((prefix, workspace)) = tag.split_once(':')
            && prefix.eq_ignore_ascii_case("workspace")
            && !taxonomy.contains(&category)
        {
            let workspace = workspace.trim();
            targets.insert(crate::unit::friction::workspace_tag_id(
                runtime,
                workspace,
                current_targets.iter().any(|id| id == workspace),
            )?);
        } else {
            categories.push(category);
        }
    }
    Ok((categories, targets.into_iter().collect()))
}

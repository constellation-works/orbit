//! The shipped feasibility rules an assessment must cover before reuse.

use orbit_common::security::release::sha256_hex;
use serde_json::Value;
use std::sync::LazyLock;

pub(in crate::app::task::pilot) const FEASIBILITY_RULES: &str = "pilot_feasibility_rules";

pub(in crate::app::task::pilot) const SANDBOXED_GIT_METADATA: &str = "sandboxed_git_metadata";

/// This follows the installed binary's pilot rules, independently of the
/// source revision the pilot is inspecting.
pub(crate) fn feasibility_rules_digest() -> &'static str {
    static DIGEST: LazyLock<String> = LazyLock::new(|| {
        let activity = include_str!("../../../../assets/activities/task_pilot.yaml");
        instruction_digest(activity).unwrap_or_default()
    });
    &DIGEST
}

/// Hash the same text in the embedded YAML and the loaded activity's scalar.
pub(super) fn instruction_digest(instruction: &str) -> Option<String> {
    let (_, after_begin) = instruction.split_once("<!-- pilot-feasibility-rules:begin -->")?;
    let (rules, _) = after_begin.split_once("<!-- pilot-feasibility-rules:end -->")?;
    let normalized = rules
        .lines()
        .map(str::trim_start)
        .collect::<Vec<_>>()
        .join("\n");
    let rules = normalized.trim();
    (!rules.is_empty()).then(|| sha256_hex(rules.as_bytes()))
}

pub(in crate::app::task::pilot) fn feasibility_rules_current(record: &Value) -> bool {
    let current = feasibility_rules_digest();
    !current.is_empty() && record[FEASIBILITY_RULES].as_str() == Some(current)
}

/// An implementation instruction that requires an unavailable Git write.
pub(in crate::app::task::pilot) fn sandboxed_git_metadata_warning(
    assessment: &Value,
) -> Option<&str> {
    assessment["utility_warnings"]
        .as_array()?
        .iter()
        .find(|finding| finding["hold"] == SANDBOXED_GIT_METADATA)
        .and_then(super::promotion::warning_text)
}

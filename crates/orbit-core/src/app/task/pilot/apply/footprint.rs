//! Hold assessments whose source evidence leaves their lock footprint unresolved.

use orbit_types::task::TaskComplexity;
use serde_json::{Value, json};

use crate::app::task::pilot::promotion::FOOTPRINT_UNRESOLVED;

/// Hold a task whose pilot could not establish its lock footprint, so the hold
/// is independent of its tier and selectors [ORB-22153]. An `unassessed`
/// recommendation that kept an assessed tier gets one `utility_warnings`
/// finding with the structured `hold: "footprint_unresolved"` field naming the
/// unread evidence. An assessed recommendation preserves any finding the pilot
/// already declared with `hold: "footprint_unresolved"` (ensuring
/// `holds_promotion: true`) without inferring the hold from prose.
pub(super) fn hold_unresolved_footprint(
    assessment: &mut Value,
    recommended: TaskComplexity,
    applied: TaskComplexity,
) {
    let gaps = assessment
        .get("evidence_gaps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("; ");
    let kept = recommended == TaskComplexity::Unassessed && applied.is_assessed();
    let Some(warnings) = assessment
        .get_mut("utility_warnings")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    if kept {
        warnings.retain(|finding| {
            finding.get("hold").and_then(Value::as_str) != Some(FOOTPRINT_UNRESOLVED)
        });
        warnings.push(json!({
            "text": format!(
                "Footprint unresolved: the pilot could not establish the task's lock footprint, \
                 so it returned unassessed. The task keeps its assessed {applied} tier and pool. \
                 Unresolved: {gaps}. Make the named evidence readable or re-scope the task, then \
                 request a new pilot assessment. A consulted reference document is not a \
                 verified footprint."
            ),
            "holds_promotion": true,
            "hold": FOOTPRINT_UNRESOLVED,
        }));
    } else if recommended.is_assessed() {
        for finding in warnings.iter_mut() {
            if finding.get("hold").and_then(Value::as_str) == Some(FOOTPRINT_UNRESOLVED)
                && let Some(object) = finding.as_object_mut()
            {
                object.insert("holds_promotion".to_string(), json!(true));
            }
        }
    }
}

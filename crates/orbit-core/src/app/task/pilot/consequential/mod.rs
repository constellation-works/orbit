//! Hold a spec that leaves a consequential decision for the implementer.
//!
//! The activity prompt asks the inspecting pilot to return this finding,
//! including when the omission is visible only by comparing pinned source
//! with the spec. Apply still attaches it when the description itself states
//! the decision and the model did not. That is how an open ownership policy
//! [ORB-21111] and an unenumerated surface a stop rule reaches [ORB-21174]
//! arrived at an implementer with no hold. Ordinary implementation choices,
//! a resolved choice, and a stop-and-report that is itself the specified
//! handling do not match.

mod markdown;
mod ownership;
mod surface;
mod text;

use serde_json::{Value, json};

use self::ownership::ownership_name;
use self::surface::surface_subject;
use self::text::{joins_after, joins_before};
use super::promotion::UNDECIDED_CONSEQUENTIAL_DECISION;

struct Decision {
    /// Substring that identifies this decision in an existing finding.
    name: String,
    text: String,
}

/// Attach holding `utility_warnings` for each consequential decision the
/// description states and does not resolve. A model finding that already
/// names the same decision is stamped so it holds; unrelated warnings,
/// including an advisory ordinary choice, stay as the model returned them.
pub(super) fn attach_undecided_consequential_decisions(assessment: &mut Value, description: &str) {
    let decisions = decisions_in(description);
    if decisions.is_empty() {
        return;
    }
    let Some(warnings) = utility_warnings_mut(assessment) else {
        return;
    };
    for decision in decisions {
        let finding = finding_value(&decision);
        if let Some(existing) = warnings
            .iter_mut()
            .find(|item| finding_names(item, &decision.name))
        {
            stamp_existing(existing, &finding);
        } else {
            warnings.push(finding);
        }
    }
}

fn decisions_in(description: &str) -> Vec<Decision> {
    let mut decisions = Vec::new();
    if let Some(name) = ownership_name(description) {
        let text = format!(
            "Undecided consequential decision: {name}. The spec leaves this choice open, \
                 so the task is held until the description states it. An ordinary implementation \
                 choice (approach, file split, naming, test placement) is not this hold."
        );
        decisions.push(Decision {
            name: name.to_string(),
            text,
        });
    }
    if let Some(subject) = surface_subject(description) {
        let text = format!(
            "Undecided consequential decision: {subject} is a surface difference the stop \
                 rule reaches and the spec does not enumerate. The task is held until the \
                 description enumerates it or states that an unlisted difference keeps current \
                 behavior."
        );
        decisions.push(Decision {
            name: subject,
            text,
        });
    }
    decisions
}

fn finding_value(decision: &Decision) -> Value {
    json!({
        "text": decision.text,
        "holds_promotion": true,
        "hold": UNDECIDED_CONSEQUENTIAL_DECISION,
    })
}

fn stamp_existing(existing: &mut Value, canonical: &Value) {
    if let Some(object) = existing.as_object_mut() {
        object.insert("holds_promotion".to_string(), json!(true));
        object.insert("hold".to_string(), json!(UNDECIDED_CONSEQUENTIAL_DECISION));
        let missing_text = object
            .get("text")
            .and_then(Value::as_str)
            .is_none_or(|text| text.trim().is_empty());
        if missing_text && let Some(text) = canonical.get("text") {
            object.insert("text".to_string(), text.clone());
        }
    } else {
        // A legacy string cannot carry the hold marker. Replace it with the
        // object so a done or dependency id in the prose cannot release it.
        *existing = canonical.clone();
    }
}

fn finding_names(finding: &Value, name: &str) -> bool {
    let Some(text) = finding
        .as_str()
        .or_else(|| finding.get("text").and_then(Value::as_str))
    else {
        return false;
    };
    text.to_ascii_lowercase()
        .contains(&name.to_ascii_lowercase())
}

fn utility_warnings_mut(assessment: &mut Value) -> Option<&mut Vec<Value>> {
    let object = assessment.as_object_mut()?;
    if !object.get("utility_warnings").is_some_and(Value::is_array) {
        object.insert("utility_warnings".to_string(), json!([]));
    }
    object
        .get_mut("utility_warnings")
        .and_then(Value::as_array_mut)
}

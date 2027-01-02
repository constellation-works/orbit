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

use serde_json::Value;

use self::ownership::ownership_name;
use self::surface::surface_subject;
use self::text::{joins_after, joins_before};
use super::utility_warning::{self, UtilityHold};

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
    let Some(warnings) = utility_warning::list_mut(assessment) else {
        return;
    };
    for decision in decisions {
        let existing = warnings
            .iter()
            .position(|item| finding_names(item, &decision.name));
        utility_warning::stamp(
            warnings,
            existing,
            UtilityHold::UndecidedConsequentialDecision,
            decision.text,
        );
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

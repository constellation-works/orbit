//! The `utility_warnings` list of a pilot assessment: the `hold` markers that
//! withhold promotion, and the operations that read and edit the list. Callers
//! keep only their detection rules.
//!
//! The list is present and every object finding in it has text, because apply
//! validates the assessment before it edits anything.

use serde_json::{Map, Value, json};

use super::promotion::warning_text;

const FIELD: &str = "utility_warnings";

/// [`UtilityHold::FootprintUnresolved`]'s marker, which also classifies the
/// promotion hold it causes.
pub(crate) const FOOTPRINT_UNRESOLVED: &str = UtilityHold::FootprintUnresolved.marker();

/// A `hold` marker on a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UtilityHold {
    /// An implementation instruction requires an unavailable Git write.
    SandboxedGitMetadata,
    /// Raising an owner decision has no claimed-owner write route.
    ClaimedDecisionRoute,
    /// The pilot could not establish the task's lock footprint, and so
    /// returned `unassessed` for a task that keeps its assessed tier
    /// [ORB-22153]. The finding is independent of the tier and of the
    /// selectors, so it holds promotion however either is set.
    FootprintUnresolved,
    /// The description leaves an ownership or policy choice, or an
    /// unenumerated surface a stop rule reaches, undecided [ORB-23255]. The
    /// finding holds even when its text names a done or dependency task.
    UndecidedConsequentialDecision,
}

impl UtilityHold {
    const ALL: [Self; 4] = [
        Self::SandboxedGitMetadata,
        Self::ClaimedDecisionRoute,
        Self::FootprintUnresolved,
        Self::UndecidedConsequentialDecision,
    ];

    /// The marker `field`'s `finding` declares. Only the consequential
    /// decision marker counts outside `utility_warnings`.
    pub(super) fn declared(field: &str, finding: &Value) -> Option<Self> {
        Self::ALL.into_iter().find(|hold| {
            (field == FIELD || *hold == Self::UndecidedConsequentialDecision) && hold.marks(finding)
        })
    }

    /// Whether the marker holds a finding that says `holds_promotion: false`.
    pub(super) fn overrides_advisory(self) -> bool {
        self != Self::UndecidedConsequentialDecision
    }

    pub(super) fn marks(self, finding: &Value) -> bool {
        finding.get("hold").and_then(Value::as_str) == Some(self.marker())
    }

    /// The first finding in the assessment's list that carries the marker.
    pub(super) fn find(self, assessment: &Value) -> Option<&Value> {
        assessment
            .get(FIELD)
            .and_then(Value::as_array)?
            .iter()
            .find(|finding| self.marks(finding))
    }

    /// The text of [`Self::find`]'s finding.
    pub(super) fn text_in(self, assessment: &Value) -> Option<&str> {
        self.find(assessment).and_then(warning_text)
    }

    const fn marker(self) -> &'static str {
        match self {
            Self::SandboxedGitMetadata => "sandboxed_git_metadata",
            Self::ClaimedDecisionRoute => "claimed_decision_route",
            Self::FootprintUnresolved => "footprint_unresolved",
            Self::UndecidedConsequentialDecision => "undecided_consequential_decision",
        }
    }

    fn finding(self, text: String) -> Value {
        json!({ "text": text, "holds_promotion": true, "hold": self.marker() })
    }

    fn apply(self, finding: &mut Map<String, Value>) {
        finding.insert("holds_promotion".to_string(), json!(true));
        finding.insert("hold".to_string(), json!(self.marker()));
    }
}

/// The assessment's list, for editing.
pub(super) fn list_mut(assessment: &mut Value) -> Option<&mut Vec<Value>> {
    assessment.get_mut(FIELD).and_then(Value::as_array_mut)
}

/// Keep the warnings `keep` accepts.
pub(super) fn retain(assessment: &mut Value, keep: impl FnMut(&Value) -> bool) {
    if let Some(warnings) = list_mut(assessment) {
        warnings.retain(keep);
    }
}

/// Make the list carry `hold`. The warning at `existing` is stamped so it holds,
/// and keeps its own text. A legacy string cannot carry the marker, so it is
/// replaced, and no done or dependency id in its prose can release the hold.
/// With no existing warning, one saying `text` is appended.
pub(super) fn stamp(
    warnings: &mut Vec<Value>,
    existing: Option<usize>,
    hold: UtilityHold,
    text: String,
) {
    match existing.and_then(|index| warnings.get_mut(index)) {
        Some(Value::Object(finding)) => hold.apply(finding),
        Some(legacy) => *legacy = hold.finding(text),
        None => warnings.push(hold.finding(text)),
    }
}

/// Drop every warning carrying `hold` and append one saying `text`.
pub(super) fn replace(warnings: &mut Vec<Value>, hold: UtilityHold, text: String) {
    warnings.retain(|finding| !hold.marks(finding));
    warnings.push(hold.finding(text));
}

/// Make every warning that already carries `hold` hold promotion.
pub(super) fn enforce(warnings: &mut [Value], hold: UtilityHold) {
    for finding in warnings.iter_mut().filter(|finding| hold.marks(finding)) {
        if let Value::Object(finding) = finding {
            hold.apply(finding);
        }
    }
}

//! What the `resident_due` consumer needs from resident [ORB-31031].
//!
//! The consumer judges each resident mandate: whether it is a member at all,
//! and when it is, whether it is due, held or still waiting. `resident` owns
//! the mandate view, the due rule and the handoff recovery, and it sits above
//! automation in the declared order, so a direct call from here would name an
//! app above automation. This port is the way in: `resident` implements it on
//! a runtime-backed adapter bound in `app::port`. The answer is a value
//! automation owns, so the consumer names no resident type.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::task::Task;

/// Why a mandate is not a member now, or its due state.
pub(crate) enum MandateDue {
    /// The mandate is not a cycle member; the text is the reason.
    NotMember(String),
    Due(Box<DueMandate>),
}

/// The facts of a member mandate the consumer observes and admits on.
pub(crate) struct DueMandate {
    /// Why a due mandate may not cycle yet (`cycle_live`, `cadence_floor`).
    pub(crate) withheld: Option<String>,
    /// Why a cycle would wake; empty when it would not.
    pub(crate) reasons: Vec<String>,
    /// The scheduler member fingerprint: each cycle is its own member episode.
    pub(crate) fingerprint: String,
    /// `sha256:<hex>` over the wake items.
    pub(crate) digest: String,
    /// Since when the mandate has been waiting for its next cycle.
    pub(crate) episode_start: DateTime<Utc>,
    /// The mandate's crew, trimmed, or `None` when it names none.
    pub(crate) crew: Option<String>,
}

/// Whether a mandate read is a read-only preview or part of a live tick.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MandateEvaluationMode {
    /// Report mandate state without recovering a stopped handoff.
    Preview,
    /// Evaluate a live tick, recovering a stopped handoff when needed.
    Live,
}

/// Mandate reads the `resident_due` consumer calls, implemented by
/// `resident`.
pub(crate) trait AutomationResidentPort {
    /// Whether `task`'s mandate is a cycle member at `now`, and when it is,
    /// its due state. A stopped mandate is never a member. A live evaluation
    /// also recovers its handoff when its live cycle died before finalizing;
    /// a preview leaves that state unchanged.
    fn mandate_due(
        &self,
        task: Task,
        now: DateTime<Utc>,
        mode: MandateEvaluationMode,
    ) -> Result<MandateDue, OrbitError>;

    /// The id of the cycle that automation run `action_id` starts.
    fn cycle_id(&self, action_id: &str) -> String;
}

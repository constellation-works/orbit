//! Apply records and outcomes of plugin and act requests.

use serde::{Deserialize, Serialize};

#[cfg(doc)]
use super::{DECISION_APPLIED_EVENT, DecisionRequestState};
use crate::task::decision::request::act;

/// Effective state of a plugin request's apply step, derived on read. It
/// never feeds [`DecisionRequestState`], which keeps its four values.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionApplyState {
    /// The answer is recorded and no outcome yet.
    Pending,
    /// The apply tool returned success.
    Applied,
    /// The apply tool failed or refused; `code` is the plugin's own.
    Failed,
    /// The call timed out, is still pending past the tool's timeout plus a
    /// grace, or its writer process is gone. Never retried.
    Unknown,
}

impl DecisionApplyState {
    /// Stable state name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Applied => "applied",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }
}

impl From<DecisionApplyOutcome> for DecisionApplyState {
    fn from(outcome: DecisionApplyOutcome) -> Self {
        match outcome {
            DecisionApplyOutcome::Applied => Self::Applied,
            DecisionApplyOutcome::Failed => Self::Failed,
            DecisionApplyOutcome::Unknown => Self::Unknown,
        }
    }
}

/// Outcome a [`DECISION_APPLIED_EVENT`] records.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionApplyOutcome {
    /// The apply tool returned success.
    Applied,
    /// The apply tool returned an error.
    Failed,
    /// The call timed out, so it cannot say whether its effect happened.
    Unknown,
}

/// The `apply` block of a plugin request's `decision_answered` entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionApplyRecord {
    /// The apply tool that runs once.
    pub tool: String,
    /// SHA-256 of the pinned input, before the reserved `decision` key.
    pub input_sha256: String,
    /// The plugin's revision the answer commits to.
    pub revision: String,
    /// `pending` as written; the effective state on read.
    pub state: DecisionApplyState,
    /// The backend timeout the call ran under, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Process that wrote the pending entry and runs the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer_pid: Option<u32>,
    /// The plugin's error code, verbatim, from the outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// One-line outcome summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// When the outcome was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// The human answer a plugin request's apply call runs under. The apply
/// call's audit row and every callback it makes carry it beside the plugin's
/// own provenance; it is never the writer label of those writes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionApplyProvenance {
    /// The answered plugin request.
    pub request_id: String,
    /// The human who answered it.
    pub answered_by: String,
    /// The surface the answer arrived through.
    pub via: String,
}

/// Note body of a [`DECISION_APPLIED_EVENT`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionApplied {
    /// The answered plugin request.
    pub request_id: String,
    /// What the apply tool returned.
    pub outcome: DecisionApplyOutcome,
    /// The plugin's error code, verbatim, when it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// One-line outcome summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// When the call returned.
    pub finished_at: chrono::DateTime<chrono::Utc>,
    /// One row per act of an approved act request, in the order they ran.
    /// Empty on a plugin request's outcome.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acts: Vec<act::DecisionActRow>,
}

impl DecisionApplied {
    /// The outcome of an act request's approval with `rows`: `failed` with
    /// the first failed act's code when one failed, `applied` when every act
    /// applied, otherwise `unknown` (a script act's run has not recorded its
    /// outcome yet, or an act cannot say whether it ran).
    pub fn of_act_rows(
        request_id: String,
        finished_at: chrono::DateTime<chrono::Utc>,
        acts: Vec<act::DecisionActRow>,
    ) -> Self {
        let mut applied = Self {
            request_id,
            outcome: DecisionApplyOutcome::Unknown,
            code: None,
            summary: None,
            finished_at,
            acts,
        };
        applied.derive_act_outcome();
        applied
    }

    /// Fold a later outcome of the same request into this one: each act row
    /// still `pending` here takes the later row written for the same act,
    /// and the outcome is derived again from the rows. A settled row never
    /// changes, so an act runs, and is recorded, once. A plugin request's
    /// outcome has no act rows and is never changed.
    pub fn settle_pending_acts(&mut self, later: DecisionApplied) {
        let mut settled = false;
        for (row, recorded) in self.acts.iter_mut().zip(later.acts) {
            if row.state == act::DecisionActState::Pending
                && row.digest == recorded.digest
                && recorded.state != act::DecisionActState::Pending
            {
                *row = recorded;
                settled = true;
            }
        }
        if settled {
            self.finished_at = self.finished_at.max(later.finished_at);
            self.derive_act_outcome();
        }
    }

    fn derive_act_outcome(&mut self) {
        use act::DecisionActState;
        let total = self.acts.len();
        let applied = self
            .acts
            .iter()
            .filter(|row| row.state == DecisionActState::Applied)
            .count();
        let failed = self
            .acts
            .iter()
            .position(|row| row.state == DecisionActState::Failed);
        let running = self
            .acts
            .iter()
            .position(|row| row.state == DecisionActState::Pending && row.run_id.is_some());
        let mut summary = format!("{applied} of {total} acts applied");
        if let Some(index) = failed {
            let row = &self.acts[index];
            self.outcome = DecisionApplyOutcome::Failed;
            self.code = row.code.clone();
            summary.push_str(&format!(
                "; act {} (`{}`) failed and the acts after it were not run",
                index + 1,
                row.tool
            ));
        } else if applied == total {
            self.outcome = DecisionApplyOutcome::Applied;
            self.code = None;
        } else {
            self.outcome = DecisionApplyOutcome::Unknown;
            self.code = None;
            if let Some(index) = running {
                let row = &self.acts[index];
                summary.push_str(&format!(
                    "; act {} (`{}`) runs as run {}",
                    index + 1,
                    row.tool,
                    row.run_id.as_deref().unwrap_or_default()
                ));
            }
        }
        self.summary = Some(summary);
    }
}

/// Immutable apply metadata recorded when a plugin raises a decision.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginApply {
    /// Owning plugin namespace.
    pub plugin: String,
    /// Stable object identifier within the plugin.
    pub subject: String,
    /// Canonical name of the plugin's apply tool.
    pub tool: String,
    /// Installed manifest digest at raise.
    pub manifest_digest: String,
    /// Pinned input for the apply tool.
    pub input: serde_json::Value,
    /// Opaque revision supplied by the plugin.
    pub revision: String,
    /// Writer label of the caller that spawned the plugin backend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<String>,
}

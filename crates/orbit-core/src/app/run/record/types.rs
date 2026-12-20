use chrono::{DateTime, Utc};
use orbit_types::workflow::JobRunState;
use serde::Serialize;
use serde_json::{Value, json};

use crate::app::run::DrainClaimedLeaf;
use crate::app::run::PullSettlementEntry;

pub use orbit_store::contract::JobRunOrder;

/// Parameters for filtering and paging job run listings.
#[derive(Debug, Clone, Default)]
pub struct JobRunListParams {
    pub job_id: Option<String>,
    /// Exact string membership in the run's submitted `input.task_ids` array,
    /// or equality with a text top-level `input.task_id`. Applied before
    /// ordering, limiting and row/step hydration. Missing or non-array
    /// `task_ids`, non-text `task_id`, and nested fields do not match; other
    /// input fields confer no ownership.
    pub task_id: Option<String>,
    pub state: Option<JobRunState>,
    /// Match any listed state; empty means unrestricted. Combined with state as an intersection.
    pub states: Vec<JobRunState>,
    /// Restrict results to every state considered terminal by `JobRunState`.
    ///
    /// This is independent from `state` so existing callers can continue to
    /// request one concrete state without changing their query semantics.
    pub terminal_only: bool,
    pub since: Option<DateTime<Utc>>,
    pub limit: Option<usize>,
    /// Which timestamp `limit` truncates against. Defaults to `CreatedAt` so
    /// existing CLI/history callers keep their current ordering.
    pub order_by: JobRunOrder,
}

/// Result of a cancellation request.
///
/// Serialized as the existing snake_case response tokens. Unknown response
/// tokens are rejected on deserialization; persisted audit records remain separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobRunCancelOutcome {
    Cancelled,
    AlreadyTerminal,
    Cancelling,
}

impl JobRunCancelOutcome {
    /// The stable response and audit token.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::AlreadyTerminal => "already_terminal",
            Self::Cancelling => "cancelling",
        }
    }
}

impl std::fmt::Display for JobRunCancelOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Result of a job run cancellation attempt.
#[derive(Debug, Clone, Serialize)]
pub struct JobRunCancelResult {
    pub run_id: String,
    /// `cancelled` when this request terminalized the run,
    /// `already_terminal` when the run reached a durable terminal outcome
    /// before this request could do so, or `cancelling` when a pull drain
    /// stopped admitting and is waiting for its launched leaves before it
    /// ends `cancelled` on its own. This describes the parent run; callers
    /// must also inspect `unstopped_leaves` and `unstopped_children` before
    /// treating a forced cancellation as complete.
    pub outcome: JobRunCancelOutcome,
    pub previous_state: String,
    pub final_state: String,
    pub actor: String,
    pub source: String,
    pub signal_attempted: bool,
    pub signal_outcome: Option<String>,
    /// Provider CLI processes this cancellation stopped. They run in their own
    /// process groups, so the owner signal never reaches them.
    pub provider_processes_stopped: usize,
    /// [ORB-13663] Pull settlements this cancellation carried: for a follower
    /// pull drain, every admission a settle-only pass touched (its unlaunched
    /// claims are released back to the owner's backlog once no drain carries
    /// them); for a claimed leaf, its own settlement. Empty for every other
    /// run.
    pub pull_settlements: Vec<PullSettlementEntry>,
    /// The claimed leaves a `cancelling` pull drain is waiting for.
    pub waiting_leaves: Vec<DrainClaimedLeaf>,
    /// Runs a forced cancel stopped besides this one: a pull drain's live
    /// claimed leaves, or a local drain's detached children.
    pub forced_runs: Vec<String>,
    /// Live claimed leaves a forced cancel could not confirm it stopped.
    /// Their claims were not handed back: the owner keeps each until the
    /// leaf is seen to stop. Any entry makes the forced cancel a failure.
    pub unstopped_leaves: Vec<UnstoppedLeaf>,
    /// Detached local-drain children whose stop could not be confirmed.
    /// Any entry makes the forced cancel incomplete.
    pub unstopped_children: Vec<UnstoppedChild>,
}

impl JobRunCancelResult {
    pub(super) fn with_providers_stopped(mut self, stopped: usize) -> Self {
        self.provider_processes_stopped = stopped;
        self
    }

    /// The shared JSON projection of a cancellation result. Every profile
    /// carries the same twelve fields; [`JobRunCancelResultProfile::Http`]
    /// additionally carries `actor` and `source` after `final_state`, in
    /// the HTTP response's existing field order.
    #[must_use]
    pub fn to_json(&self, profile: JobRunCancelResultProfile) -> Value {
        // [ORB-13663] Cancelling a follower pull drain settles what it
        // carried: recorded settlements are delivered and claims nothing
        // will launch go back to the owner's backlog. A gracefully
        // cancelled pull drain is `cancelling` until its waiting leaves
        // finish; a forced cancel names what it stopped, and what it
        // could not confirm stopped (those keep their claims).
        let mut value = json!({
            "run_id": self.run_id,
            "outcome": self.outcome,
            "previous_state": self.previous_state,
            "final_state": self.final_state,
            "signal_attempted": self.signal_attempted,
            "signal_outcome": self.signal_outcome,
            "provider_processes_stopped": self.provider_processes_stopped,
            "pull_settlements": serde_json::to_value(&self.pull_settlements)
                .unwrap_or_else(|_| Value::Array(Vec::new())),
            "waiting_leaves": self.waiting_leaves,
            "forced_runs": self.forced_runs,
            "unstopped_leaves": self.unstopped_leaves,
            "unstopped_children": self.unstopped_children,
        });
        if profile == JobRunCancelResultProfile::Http
            && let Value::Object(map) = &mut value
        {
            map.shift_insert(4, "actor".to_string(), json!(self.actor));
            map.shift_insert(5, "source".to_string(), json!(self.source));
        }
        value
    }
}

/// A detached child a forced local-drain cancel could not confirm stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnstoppedChild {
    pub child_run_id: String,
    /// Why the child could not be confirmed stopped.
    pub reason: String,
}

impl UnstoppedChild {
    /// One line for a terminal report.
    #[must_use]
    pub fn describe(&self) -> String {
        format!("{}: {}", self.child_run_id, self.reason)
    }
}

/// A claimed leaf a forced drain cancel could not confirm it stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnstoppedLeaf {
    pub leaf_run_id: String,
    /// The owner's task the leaf executes.
    pub task_id: Option<String>,
    /// Why the stop is unconfirmed, and what became of the claim.
    pub reason: String,
}

impl UnstoppedLeaf {
    /// One line for a terminal report.
    #[must_use]
    pub fn describe(&self) -> String {
        format!(
            "{} (leaf {}): {}",
            self.task_id.as_deref().unwrap_or("-"),
            self.leaf_run_id,
            self.reason
        )
    }
}

/// Compatibility profile a surface selects for the shared
/// `JobRunCancelResult` JSON projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobRunCancelResultProfile {
    /// The CLI result: the twelve shared fields, without attribution.
    Cli,
    /// The HTTP result: the twelve shared fields plus `actor` and `source`.
    Http,
}

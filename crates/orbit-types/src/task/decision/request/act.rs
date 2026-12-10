//! Acts a decision option carries: the calls Orbit makes when the operator
//! approves the option, what binds the approval to them, and what each call
//! left behind.

use serde::{Deserialize, Serialize};

use crate::task::TaskStatus;

/// Most acts one decision option carries.
pub const MAX_DECISION_ACTS: usize = 8;

/// The act kind this build runs.
pub const ORBIT_ACT_KIND: &str = "orbit";

/// One act of a decision option. Acts of one option run in order.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionAct {
    /// One call of a registered Orbit tool.
    Orbit(OrbitAct),
}

impl DecisionAct {
    /// The tool the act calls.
    pub fn tool(&self) -> &str {
        match self {
            Self::Orbit(act) => &act.tool,
        }
    }

    /// The digest the approval is bound to.
    pub fn digest(&self) -> &str {
        match self {
            Self::Orbit(act) => &act.digest,
        }
    }
}

/// One call of a registered Orbit tool, as checked and bound at the raise.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrbitAct {
    /// The tool as the raiser named it: a tool, or a tool family whose
    /// `action` the input carries.
    pub tool: String,
    /// The input object, exactly as it is passed to the tool.
    pub input: serde_json::Value,
    /// The raiser's words for why the call is asked.
    pub reason: String,
    /// `sha256:v2:` digest over the tool and its canonical input.
    pub digest: String,
    /// What the call's targets looked like at the raise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<DecisionActBinding>,
}

/// One target of an act as it stood at the raise. An approval is refused
/// once any of them has moved.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionActBinding {
    /// A task the act names.
    TaskRevision {
        /// The task.
        task_id: String,
        /// The task spec digest at the raise.
        revision: String,
        /// The task status at the raise.
        status: TaskStatus,
    },
    /// A setting the act writes.
    Setting {
        /// The configuration key.
        key: String,
        /// The effective value at the raise, as JSON text; absent when the
        /// key was unset.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        old_value: Option<String>,
    },
}

/// What one act of an approved option came to.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionActState {
    /// The approval is recorded and the call has no outcome yet.
    Pending,
    /// The tool returned success.
    Applied,
    /// The tool refused or failed; the row carries its code and message.
    Failed,
    /// An earlier act of the option did not apply, so this one was not called.
    NotRun,
    /// The process that recorded the approval is gone with no outcome
    /// written. Never retried.
    Unknown,
}

impl DecisionActState {
    /// Stable state name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Applied => "applied",
            Self::Failed => "failed",
            Self::NotRun => "not_run",
            Self::Unknown => "unknown",
        }
    }
}

/// One act's row of an approval: `pending` as written with the answer, the
/// effective state on read.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionActRow {
    /// The tool the act calls.
    pub tool: String,
    /// The act's digest.
    pub digest: String,
    /// What the call came to.
    pub state: DecisionActState,
    /// The tool's error code, verbatim, when it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// The tool's error message, verbatim, when it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// When the outcome was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl DecisionActRow {
    /// The `pending` row written with the approval of `act`.
    pub fn pending(act: &DecisionAct) -> Self {
        Self {
            tool: act.tool().to_string(),
            digest: act.digest().to_string(),
            state: DecisionActState::Pending,
            code: None,
            message: None,
            finished_at: None,
        }
    }
}

/// The per-act apply block of an act request's `decision_answered` entry:
/// one row per act of the chosen option, in the order they run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionActApply {
    /// Process that wrote the pending rows and makes the calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer_pid: Option<u32>,
    /// One row per act.
    pub rows: Vec<DecisionActRow>,
}

impl DecisionActApply {
    /// Whether every act applied.
    pub fn all_applied(&self) -> bool {
        self.rows
            .iter()
            .all(|row| row.state == DecisionActState::Applied)
    }

    /// Whether any row still waits for its outcome.
    pub fn is_pending(&self) -> bool {
        self.rows
            .iter()
            .any(|row| row.state == DecisionActState::Pending)
    }
}

/// One act as a raiser proposes it, before the raise checks.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionActInput {
    /// The act kind.
    pub kind: String,
    /// The registered tool to call.
    #[serde(default)]
    pub tool: Option<String>,
    /// The tool's input object.
    #[serde(default)]
    pub input: Option<serde_json::Value>,
    /// The raiser's words for why the call is asked.
    #[serde(default)]
    pub reason: Option<String>,
}

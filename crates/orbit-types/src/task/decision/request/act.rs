//! Acts a decision option carries: the calls Orbit makes when the operator
//! approves the option, what binds the approval to them, and what each call
//! left behind.

use serde::{Deserialize, Serialize};

use crate::task::TaskStatus;

/// Most acts one decision option carries.
pub const MAX_DECISION_ACTS: usize = 8;

/// The act kind that calls a registered Orbit tool.
pub const ORBIT_ACT_KIND: &str = "orbit";

/// The act kind that runs a granted script from the workspace's catalogue.
pub const SCRIPT_ACT_KIND: &str = "script";

/// One act of a decision option. Acts of one option run in order.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionAct {
    /// One call of a registered Orbit tool.
    Orbit(OrbitAct),
    /// One run of a granted script with one input.
    Script(ScriptAct),
}

impl DecisionAct {
    /// What the act runs, as its row names it: the tool, or
    /// `script:<name>`.
    pub fn target(&self) -> String {
        match self {
            Self::Orbit(act) => act.tool.clone(),
            Self::Script(act) => act.target(),
        }
    }

    /// The digest the approval is bound to.
    pub fn digest(&self) -> &str {
        match self {
            Self::Orbit(act) => &act.digest,
            Self::Script(act) => &act.digest,
        }
    }

    /// The bindings an approval reads again before anything runs.
    pub fn bindings(&self) -> &[DecisionActBinding] {
        match self {
            Self::Orbit(act) => &act.bindings,
            Self::Script(_) => &[],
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

/// One run of a script in the workspace's catalogue, as checked and bound at
/// the raise. The script's own grant is the operator's standing consent to
/// its bytes and capabilities; the act is consent to one run with this
/// input, and never widens that grant.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScriptAct {
    /// The script's name in the catalogue.
    pub script: String,
    /// The input object, exactly as the script receives it on stdin.
    pub input: serde_json::Value,
    /// The raiser's words for why the run is asked.
    pub reason: String,
    /// The script's content digest at the raise: the bytes the approval is
    /// for. A run of any other bytes is refused as `grant_stale`.
    pub script_digest: String,
    /// `sha256:v2:` digest over the script, its content digest and the
    /// canonical input.
    pub digest: String,
}

impl ScriptAct {
    /// `script:<name>`, the act's target as its row and audit name it.
    pub fn target(&self) -> String {
        format!("script:{}", self.script)
    }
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
    /// written, or a script act's run ended without writing one. Never
    /// retried.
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
    /// What the act runs: the tool it calls, or `script:<name>`.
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
    /// The run a script act's approval started. The row stays `pending`
    /// until that run records the outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// A script act's output: the JSON the script printed on success, or
    /// its exit code and signal on failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<serde_json::Value>,
}

impl DecisionActRow {
    /// The `pending` row written with the approval of `act`.
    pub fn pending(act: &DecisionAct) -> Self {
        Self {
            tool: act.target(),
            digest: act.digest().to_string(),
            state: DecisionActState::Pending,
            code: None,
            message: None,
            finished_at: None,
            run_id: None,
            output: None,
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
    /// The registered tool to call (`orbit`).
    #[serde(default)]
    pub tool: Option<String>,
    /// The catalogue script to run (`script`).
    #[serde(default)]
    pub script: Option<String>,
    /// The tool's or the script's input object.
    #[serde(default)]
    pub input: Option<serde_json::Value>,
    /// The raiser's words for why the call is asked.
    #[serde(default)]
    pub reason: Option<String>,
}

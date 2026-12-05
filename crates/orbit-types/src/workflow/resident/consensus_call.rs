//! Held resident call records for `consensus_call` decision requests.
//!
//! A resident write classified into `leader_approval`, `quorum_approval` or
//! `operator_only` is refused with `consensus_held` and opens a
//! [`DecisionGate::ConsensusCall`](crate::task::DecisionGate::ConsensusCall)
//! decision request carrying this payload.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::ConsensusList;
use crate::task::TaskHistoryEntry;

/// Approval window for an answered `consensus_call` request, in hours.
pub const CONSENSUS_CALL_APPROVAL_TTL_HOURS: i64 = 6;

/// History event name for resident control changes (defined by the resident
/// app; inspected here to detect when a mandate was stopped).
const RESIDENT_CONTROL_EVENT: &str = "resident_control";

/// Lifecycle state of a `consensus_call` decision request, derived on read.
///
/// It never replaces [`DecisionRequestState`](crate::task::DecisionRequestState),
/// which keeps the four universal queue states (`open`, `answered`,
/// `superseded`, `expired`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConsensusCallState {
    /// Waiting for its reader or its panel.
    Open,
    /// Approved; the requester may repeat the identical call once.
    Approved,
    /// Declined by its reader or the operator.
    Declined,
    /// In the operator's queue for settlement.
    ToOperator,
    /// The call ran once under the approval.
    Executed,
    /// Unused for 6 hours, the requesting mandate ended, or a binding changed.
    Lapsed,
    /// The call started under the approval and did not report; retries are
    /// refused without raising a new request.
    InDoubt,
}

impl ConsensusCallState {
    /// Stable wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Approved => "approved",
            Self::Declined => "declined",
            Self::ToOperator => "to_operator",
            Self::Executed => "executed",
            Self::Lapsed => "lapsed",
            Self::InDoubt => "in_doubt",
        }
    }
}

/// Old value of a configuration setting bound into a held setting write.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsensusSettingBinding {
    /// Configuration key being changed.
    pub key: String,
    /// Value the key held when the request was raised (`None` if unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_value: Option<Value>,
}

/// What must still hold when an approved `consensus_call` executes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsensusCallBindings {
    /// The mandate's authority revision when the request was raised.
    pub authority_revision: u64,
    /// For a setting change, the setting key and its old value at raise time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setting: Option<ConsensusSettingBinding>,
}

/// How the consensus table routed a held call when it was raised.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsensusCallRoute {
    /// The consensus list the call matched.
    pub list: ConsensusList,
    /// The selector, floor rule or no-match rule that decided the list.
    pub decided_by: String,
    /// The leader's lease term when the request opened, if a leader held one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_term: Option<u64>,
    /// Whether this request is routed directly to the operator's queue.
    #[serde(default)]
    pub to_operator: bool,
}

/// The held resident call and its derived lifecycle carried on a
/// `consensus_call` decision request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsensusCallRequest {
    /// The operation id (canonical tool name).
    pub operation: String,
    /// The call's exact operational input (without the `consensus` wrapper).
    pub input: Value,
    /// Canonical digest (`sha256:v2:...`) of `(operation, input)`.
    pub input_digest: String,
    /// Why now, in the requester's words.
    pub reason: String,
    /// Record ids the reader should open (tasks, runs, pull requests).
    #[serde(default)]
    pub evidence: Vec<String>,
    /// How to put it back, or that it cannot be undone. Required when raised.
    pub undo: String,
    /// What must still be true when the call runs.
    pub bindings: ConsensusCallBindings,
    /// The list, deciding rule, leader term and operator routing at raise time.
    pub route: ConsensusCallRoute,
    /// The requesting resident mandate task id.
    pub mandate_id: String,
    /// The requesting cycle id.
    pub cycle: String,
    /// Effective consensus lifecycle state, derived on read.
    pub state: ConsensusCallState,
    /// When an approval lapses (`answered_at + 6 hours`), once approved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_expires_at: Option<DateTime<Utc>>,
    /// The action-ledger key that ran under this approval, once started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_key: Option<String>,
    /// Why a lapsed request lapsed, when derived as `lapsed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lapse_reason: Option<String>,
}

/// Whether `history` records a `resident_control` stop that ended the mandate.
pub fn resident_control_ended(history: &[TaskHistoryEntry]) -> bool {
    #[derive(Deserialize)]
    struct ControlStateOnly {
        state: String,
    }
    history
        .iter()
        .rev()
        .filter(|entry| entry.event == RESIDENT_CONTROL_EVENT)
        .find_map(|entry| {
            entry
                .note
                .as_deref()
                .and_then(|note| serde_json::from_str::<ControlStateOnly>(note).ok())
        })
        .is_some_and(|control| control.state == "ended")
}

//! Held resident call records for `consensus_call` decision requests.
//!
//! A resident write classified into `leader_approval`, `quorum_approval` or
//! `operator_only` is refused with `consensus_held` and opens a
//! [`DecisionGate::ConsensusCall`](crate::task::DecisionGate::ConsensusCall)
//! decision request carrying this payload.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

use super::ConsensusList;
use crate::task::{DecisionGate, TaskHistoryEntry};

/// History event recording a reader verdict, including shadow verdicts.
pub const CONSENSUS_VERDICT_EVENT: &str = "consensus_reader_verdict";

/// History event recording a sealed panel ballot.
pub const CONSENSUS_BALLOT_EVENT: &str = "consensus_ballot";

/// History event recording an additive decision tag.
pub const CONSENSUS_TAG_ADDED_EVENT: &str = "consensus_tag_added";

/// History event recording a seat's dispute of a peer settlement.
pub const CONSENSUS_DISPUTE_EVENT: &str = "consensus_dispute";

/// Built-in tag of a leader election, which no configured list may hold.
pub const CONSENSUS_ELECTION_TAG: &str = "election";

/// Provenance of an election's derived settlement when no seat won a quorum.
pub const ELECTION_KEPT_PROVENANCE: &str = "election: incumbent kept";

/// Hours a seat waits between the elections it calls.
pub const CONSENSUS_ELECTION_COOLDOWN_HOURS: i64 = 6;

/// History writer used for peer settlements.
pub const CONSENSUS_PEER_ACTOR: &str = "resident:consensus";

/// Hours to wait for a leader-list verdict before routing to the operator.
pub const CONSENSUS_READER_TIMEOUT_HOURS: i64 = 1;

/// Hours to wait for a quorum before routing to the operator.
const CONSENSUS_QUORUM_TIMEOUT_HOURS: i64 = 2;

/// Approval window for an answered `consensus_call` request, in hours.
pub const CONSENSUS_CALL_APPROVAL_TTL_HOURS: i64 = 6;

/// History event name for resident control changes (defined by the resident
/// app; inspected here to detect when a mandate was stopped).
const RESIDENT_CONTROL_EVENT: &str = "resident_control";

/// Assignment of a leader-list request to the reader for the current term.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsensusReaderRoute {
    /// Seat that raised the request.
    pub requester: String,
    /// Model family of the requesting cycle, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_family: Option<String>,
    /// Whether the operator still settles the request.
    pub shadow: bool,
}

/// One record opened by the reader and the finding it confirmed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ConsensusCheck {
    /// ID of the record.
    pub id: String,
    /// What the reader confirmed.
    pub confirmed: String,
}

/// A reader's verdict, stored independently of the effective resolution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsensusVerdict {
    /// Request this verdict answers.
    pub request_id: String,
    /// Gate under which it was answered.
    pub gate: DecisionGate,
    /// Answer selected by the reader.
    pub answer_id: String,
    /// Seat that wrote the verdict.
    pub reader: String,
    /// The current lease term at the time of writing.
    pub term: u64,
    /// What the reader opened and confirmed.
    pub checked: Vec<ConsensusCheck>,
    /// Reader's note, if supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Whether reader and requester used the same model family, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_family: Option<bool>,
    /// Model family of the reader, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader_family: Option<String>,
    /// Whether this verdict was written in shadow.
    pub shadow: bool,
    /// Time the verdict became durable.
    pub at: DateTime<Utc>,
}

/// One sealed answer from a panel seat.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsensusBallot {
    pub request_id: String,
    pub reader: String,
    pub answer_id: String,
    pub checked: Vec<ConsensusCheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_family: Option<bool>,
    /// On an election ballot, the lease term current when it was cast. The
    /// winner is installed only from this term, so a retry after an
    /// interrupted installation finishes it once and never twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_term: Option<u64>,
    pub at: DateTime<Utc>,
}

/// The electorate and threshold fixed when a request enters the quorum list.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsensusPanel {
    pub seats: Vec<String>,
    pub required: usize,
    pub opened_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ballots: Vec<ConsensusBallot>,
    #[serde(default)]
    pub tally: BTreeMap<String, usize>,
}

impl ConsensusPanel {
    /// Whether a seat can still cast its one ballot.
    pub fn can_vote(&self, seat: &str) -> bool {
        self.seats.iter().any(|voter| voter == seat)
            && !self.ballots.iter().any(|ballot| ballot.reader == seat)
    }

    /// Whether even the leading option has too few remaining votes to win.
    pub fn split(&self) -> bool {
        let leading = self.tally.values().copied().max().unwrap_or_default();
        leading + (self.seats.len().saturating_sub(self.ballots.len())) < self.required
    }

    /// The deadline for voting, including shadow voting.
    pub fn timed_out(&self, now: DateTime<Utc>) -> bool {
        now >= self.deadline()
    }

    /// When voting stops.
    pub fn deadline(&self) -> DateTime<Utc> {
        self.opened_at + chrono::Duration::hours(CONSENSUS_QUORUM_TIMEOUT_HOURS)
    }

    /// When an election closes without a winner: the ballot that left every
    /// seat short, or the voting deadline.
    pub fn closed_without_winner(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if self.split() {
            Some(
                self.ballots
                    .iter()
                    .map(|ballot| ballot.at)
                    .max()
                    .unwrap_or(self.opened_at),
            )
        } else {
            self.timed_out(now).then(|| self.deadline())
        }
    }

    /// Include a ballot once and maintain the operator tally.
    pub fn record(&mut self, ballot: ConsensusBallot) {
        if self.can_vote(&ballot.reader) {
            *self.tally.entry(ballot.answer_id.clone()).or_default() += 1;
            self.ballots.push(ballot);
        }
    }
}

/// Metadata for a resident decision, alongside its ordinary question and options.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsensusDecision {
    pub tags: Vec<String>,
    pub cycle: String,
    pub route: ConsensusCallRoute,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verdicts: Vec<ConsensusVerdict>,
    /// Disputes of its settlements, oldest first, folded from history.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disputes: Vec<ConsensusDispute>,
    /// Present on a leader election, whose answers are the seats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub election: Option<ConsensusElection>,
}

/// A seat's dispute of a peer settlement. A dispute of a call that has not
/// run carries the stricter route it moved the request to and withdraws the
/// settlement; a dispute of a call that ran is only a mark for the operator.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsensusDispute {
    pub request_id: String,
    /// Seat that disputed.
    pub seat: String,
    /// Why, in the disputing seat's words.
    pub reason: String,
    /// Whether the settled call had already run.
    pub ran: bool,
    /// The route the request moved to, when the call had not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<ConsensusCallRoute>,
    pub at: DateTime<Utc>,
}

/// What an election is about: the lease holder it may replace and the
/// disputed requests it cites.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsensusElection {
    /// Seat holding the lease when the election opened, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incumbent: Option<String>,
    /// Disputed request IDs the caller cited.
    pub cites: Vec<String>,
    /// Why, in the calling seat's words.
    pub reason: String,
}

/// One reader's addition to a decision's tags and any stricter route it requires.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsensusTagAddition {
    pub request_id: String,
    pub tag: String,
    pub reader: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<ConsensusCallRoute>,
}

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
    /// Target workspace ID; absent on bindings to the mandate workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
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
    /// Requester and shadow settings for a seated peer request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<ConsensusReaderRoute>,
    /// Fixed panel for a quorum request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel: Option<ConsensusPanel>,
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
    /// Reader verdicts, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verdicts: Vec<ConsensusVerdict>,
    /// Disputes of its settlements, oldest first, folded from history.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disputes: Vec<ConsensusDispute>,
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

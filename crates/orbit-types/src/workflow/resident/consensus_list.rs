//! Resident consensus lists: which second reader a resident's write needs.
//!
//! The lists only ever add a hold on top of a mandate's rights; they never
//! let a resident do what its rights do not cover. The classification rules
//! live in `orbit_common::governance::consensus_policy`.

/// One consensus list, ordered from the weakest to the strictest.
///
/// The derived order is the strictness order: a tie between two selectors
/// goes to the greater list.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ConsensusList {
    /// Runs without a second reader, and is logged.
    NoApproval,
    /// Needs the leader seat to approve it.
    LeaderApproval,
    /// Needs a quorum of the group's seats to approve it.
    QuorumApproval,
    /// Only the operator may settle it.
    OperatorOnly,
}

impl ConsensusList {
    /// Every list, weakest first.
    pub const ALL: [Self; 4] = [
        Self::NoApproval,
        Self::LeaderApproval,
        Self::QuorumApproval,
        Self::OperatorOnly,
    ];

    /// The list a configuration key names.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|list| list.as_str() == key)
    }

    /// The list's configuration key and wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoApproval => "no_approval",
            Self::LeaderApproval => "leader_approval",
            Self::QuorumApproval => "quorum_approval",
            Self::OperatorOnly => "operator_only",
        }
    }
}

impl std::fmt::Display for ConsensusList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The list one resident write was classified into, and what decided it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ResidentActionConsensus {
    /// The list the call landed in.
    pub list: ConsensusList,
    /// The selector, the floor or the no-match rule that decided it.
    pub decided_by: String,
    /// The `consensus_call` decision request that authorized this action,
    /// when the call ran under a consensus approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

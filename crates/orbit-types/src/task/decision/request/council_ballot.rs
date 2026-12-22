//! Ballots and the panel that counts them.
//!
//! The act council owns these types. A resident quorum still records with
//! them until that use is removed. The wire form is the stored act-council
//! ballot and panel: field names and serde rules are unchanged.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Hours a panel collects ballots before the request goes to the operator.
/// The act council and a resident quorum share this window.
const PANEL_WINDOW_HOURS: i64 = 2;

/// One record opened and the finding it confirmed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BallotCheck {
    /// ID of the record.
    pub id: String,
    /// What was confirmed.
    pub confirmed: String,
}

/// One sealed ballot.
///
/// `reader` is the council member or, on a resident quorum, the seat.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CouncilBallot {
    pub request_id: String,
    pub reader: String,
    pub answer_id: String,
    pub checked: Vec<BallotCheck>,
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

/// The electorate and threshold fixed when a council sits, or when a
/// resident request enters the quorum list.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CouncilPanel {
    pub seats: Vec<String>,
    pub required: usize,
    pub opened_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ballots: Vec<CouncilBallot>,
    #[serde(default)]
    pub tally: BTreeMap<String, usize>,
}

impl CouncilPanel {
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
        self.opened_at + chrono::Duration::hours(PANEL_WINDOW_HOURS)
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
    pub fn record(&mut self, ballot: CouncilBallot) {
        if self.can_vote(&ballot.reader) {
            *self.tally.entry(ballot.answer_id.clone()).or_default() += 1;
            self.ballots.push(ballot);
        }
    }
}

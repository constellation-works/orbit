//! The act council's record on an act request (operator acts §6.3, §6.4):
//! who sat, the ballots they cast and what the council came to.
//!
//! Ballots follow [`CouncilPanel`]: one per member, each with `checked`,
//! a two-hour window, and a split once the threshold is out of reach.
//! A council has no seat, lease or election.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::approval::ActApproval;
use crate::task::decision::request::{CouncilBallot, CouncilPanel};

/// The writer of a council's approval and of every call it releases. An
/// automation actor: no guard that asks for a person accepts it.
pub const ACT_COUNCIL_ACTOR: &str = "act:council";

/// The job a council runs as. Only a run of it casts a ballot.
pub const ACT_COUNCIL_JOB: &str = "act_council_pipeline";

/// History event that seats a council on an act request.
pub const ACT_COUNCIL_SEATED_EVENT: &str = "act_council_seated";

/// History event that records one member's ballot.
pub const ACT_COUNCIL_BALLOT_EVENT: &str = "act_council_ballot";

/// A ballot that approves the request's recommended option.
pub const ACT_COUNCIL_APPROVE: &str = "approve";

/// A ballot against running the acts.
pub const ACT_COUNCIL_DECLINE: &str = "decline";

/// A ballot that hands the request to the operator.
pub const ACT_COUNCIL_PASS_UP: &str = "pass_up";

/// The verdicts a ballot may carry.
pub const ACT_COUNCIL_VERDICTS: &[&str] = &[
    ACT_COUNCIL_APPROVE,
    ACT_COUNCIL_DECLINE,
    ACT_COUNCIL_PASS_UP,
];

/// One member of a council: a crew of `decision.council.crews` that sat.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActCouncilMember {
    /// The name the member votes under (`member-1`, `member-2`, ...).
    pub member: String,
    /// The crew the member runs on. The operator's to see, never a
    /// member's.
    pub crew: String,
    /// The provider and model the crew resolves to; a ballot is the
    /// member's only from a run that dispatched them.
    pub provider: String,
    pub model: String,
    /// Whether the member's model family is the raiser's, when both are
    /// known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_family: Option<bool>,
}

/// One member's ballot, bound to the council run it was cast from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActCouncilBallot {
    /// The council run whose broker admitted the ballot.
    pub run_id: String,
    #[serde(flatten)]
    pub ballot: CouncilBallot,
}

/// Where a council stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActCouncilState {
    /// Members may still vote.
    #[default]
    Open,
    /// The threshold was reached.
    Approved,
    /// The request is the operator's: a member passed it up, the threshold
    /// is out of reach, or the two hours passed.
    ToOperator,
}

/// A council on one act request: the seating its run recorded, with the
/// ballots, tally and state folded from history.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActCouncil {
    pub request_id: String,
    /// The council run started for the request. Only its broker casts a
    /// ballot.
    pub run_id: String,
    /// The option the council judges: the request's recommended one.
    pub answer_id: String,
    /// What the council needs to approve: every member, unless the request was
    /// seated under an older rule.
    pub approval: ActApproval,
    /// The council was seated under the retired shadow mode, whose ballots
    /// were recorded while the operator decided. Read from older requests only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shadow: bool,
    /// Digest of the council settings the council was seated under.
    pub table_revision: String,
    /// The members who sat, in `decision.council.crews` order.
    pub members: Vec<ActCouncilMember>,
    /// The crews that sat out because the raiser runs on them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sat_out: Vec<String>,
    /// The members as an electorate, with the threshold counted against
    /// them and the ballots cast so far.
    pub panel: CouncilPanel,
    #[serde(default)]
    pub state: ActCouncilState,
    /// Why the request went to the operator, in Orbit's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_operator: Option<String>,
}

impl ActCouncil {
    /// The approvals a threshold needs from `members` members who sat.
    pub fn required_of(approval: ActApproval, members: usize) -> usize {
        match approval {
            // No council approves what is the operator's.
            ActApproval::Operator => usize::MAX,
            ActApproval::Single => 1,
            ActApproval::Quorum => members / 2 + 1,
            ActApproval::All => members,
        }
    }

    /// The member a run that dispatched `provider` and `model` votes as:
    /// the first such member with no ballot yet.
    pub fn member_for(&self, provider: &str, model: &str) -> Option<&ActCouncilMember> {
        self.members.iter().find(|member| {
            member.provider == provider
                && member.model == model
                && self.panel.can_vote(&member.member)
        })
    }

    /// Ballots for `verdict`.
    pub fn count(&self, verdict: &str) -> usize {
        self.panel.tally.get(verdict).copied().unwrap_or_default()
    }

    /// Whether the council still takes a ballot at `now`.
    pub fn accepts_ballots(&self, now: DateTime<Utc>) -> bool {
        self.state == ActCouncilState::Open && !self.panel.timed_out(now)
    }

    /// Record `ballot` when it is from this council's run and its member
    /// may still vote, then settle. A ballot cast after the council
    /// settled changes nothing.
    pub fn record(&mut self, ballot: ActCouncilBallot) {
        if ballot.run_id != self.run_id
            || self.state != ActCouncilState::Open
            || !ACT_COUNCIL_VERDICTS.contains(&ballot.ballot.answer_id.as_str())
            || self.panel.timed_out(ballot.ballot.at)
        {
            return;
        }
        self.panel.record(ballot.ballot);
        self.settle_ballots();
    }

    /// Hand an undecided council to the operator once its two hours have
    /// passed.
    pub fn settle_at(&mut self, now: DateTime<Utc>) {
        if self.state == ActCouncilState::Open && self.panel.timed_out(now) {
            self.state = ActCouncilState::ToOperator;
            self.to_operator = Some("the council did not settle within two hours".to_string());
        }
    }

    /// Settle on the ballots cast: any `pass_up` or an unreachable
    /// threshold is the operator's, and the threshold reached approves.
    fn settle_ballots(&mut self) {
        let approvals = self.count(ACT_COUNCIL_APPROVE);
        let declines = self.count(ACT_COUNCIL_DECLINE);
        let remaining = self
            .panel
            .seats
            .len()
            .saturating_sub(self.panel.ballots.len());
        let reason = if self.count(ACT_COUNCIL_PASS_UP) > 0 {
            Some("a member passed it up")
        } else if self.approval == ActApproval::Single && declines > 0 {
            Some("a member declined, and `single` needs none to decline")
        } else if approvals + remaining < self.panel.required {
            Some("the council can no longer reach its threshold")
        } else {
            None
        };
        if let Some(reason) = reason {
            self.state = ActCouncilState::ToOperator;
            self.to_operator = Some(reason.to_string());
        } else if approvals >= self.panel.required {
            self.state = ActCouncilState::Approved;
        }
    }
}

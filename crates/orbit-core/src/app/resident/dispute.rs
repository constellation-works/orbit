//! Disputes of peer settlements and leader elections.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
#[cfg(feature = "test-support")]
use orbit_types::task::DECISION_WITHDRAWN_EVENT;
use orbit_types::task::{
    ConsensusResolutionSource, DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest,
    DecisionRequestState, TaskHistoryEntry,
};
use orbit_types::workflow::{
    CONSENSUS_DISPUTE_EVENT, CONSENSUS_ELECTION_COOLDOWN_HOURS, CONSENSUS_ELECTION_TAG,
    CONSENSUS_PEER_ACTOR, ConsensusCallState, ConsensusDecision, ConsensusDispute,
    ConsensusElection, ConsensusList, ConsensusReaderRoute, ResidentAuthority,
};
use serde_json::json;

use super::ConsensusLeader;
use super::guard::refused;
use super::reader::ConsensusReader;
use crate::app::task::{self, TaskRecordUpdateParams, TaskRecords};
#[cfg(feature = "test-support")]
use crate::runtime::Run;

/// The answer a seat gives to dispute a peer settlement.
pub(super) const DISPUTE_ANSWER: &str = "dispute";

/// The answer a seat gives on a disputed request to call an election.
pub(super) const ELECT_ANSWER: &str = "elect";

impl ConsensusReader<'_> {
    /// Record a seat's dispute of a peer settlement on the owner's request.
    /// A call that has not run moves up one list and loses its settlement;
    /// one that ran keeps everything and carries the dispute as a mark.
    pub(super) fn dispute(
        &self,
        request: &DecisionRequest,
        seat: &str,
        reason: &str,
    ) -> Result<(), OrbitError> {
        if request.consensus_election().is_some() {
            return Err(refused(
                "consensus_dispute_refused",
                "an election is not disputed; call a new one after it closes",
            ));
        }
        let peer_settled = request.state == DecisionRequestState::Answered
            && request.resolution.as_ref().is_some_and(|resolution| {
                resolution.answered_by == CONSENSUS_PEER_ACTOR
                    && resolution.consensus_resolution_source()
                        != Some(ConsensusResolutionSource::ElectionIncumbentKept)
            });
        let route = request
            .consensus_route()
            .filter(|_| peer_settled)
            .ok_or_else(|| {
                refused(
                    "consensus_dispute_refused",
                    "only a request settled by a seat can be disputed",
                )
            })?;
        let ran = match request.consensus_call.as_ref().map(|call| call.state) {
            Some(ConsensusCallState::Executed | ConsensusCallState::InDoubt) => true,
            Some(ConsensusCallState::Approved | ConsensusCallState::Declined) | None => false,
            Some(_) => {
                return Err(refused(
                    "consensus_dispute_refused",
                    "this settlement can no longer run",
                ));
            }
        };
        let now = Utc::now();
        let moved = if ran {
            None
        } else {
            let list = match route.list {
                ConsensusList::NoApproval => ConsensusList::LeaderApproval,
                ConsensusList::LeaderApproval => ConsensusList::QuorumApproval,
                ConsensusList::QuorumApproval | ConsensusList::OperatorOnly => {
                    ConsensusList::OperatorOnly
                }
            };
            let mut moved =
                self.route_for_reader(list, DISPUTE_ANSWER.into(), route.reader.clone(), now)?;
            if list == ConsensusList::OperatorOnly {
                // The operator sees the panel's ballots with the request.
                moved.panel = route.panel.clone();
            }
            Some(moved)
        };
        let dispute = ConsensusDispute {
            request_id: request.id.clone(),
            seat: seat.to_string(),
            reason: reason.to_string(),
            ran,
            route: moved,
            at: now,
        };
        let entry = TaskHistoryEntry::new(now, CONSENSUS_PEER_ACTOR, CONSENSUS_DISPUTE_EVENT)
            .with_operation_id(Some(request.id.clone()))
            .with_note(Some(json!(dispute).to_string()));
        self.record_reader_history(&request.task_id, vec![entry])
    }

    /// Open an election on the caller's mandate. The caller holds the
    /// naming lock and its mandate's task lock.
    pub(super) fn call_election(
        &self,
        caller: (&str, &str),
        seat: &str,
        run_id: &str,
        cited: &DecisionRequest,
        reason: &str,
    ) -> Result<DecisionRequest, OrbitError> {
        let rt = self.0;
        let (mandate, cycle) = caller;
        if cited.consensus_disputes().is_empty() {
            return Err(refused(
                "consensus_election_refused",
                "an election must cite a disputed request",
            ));
        }
        let seats = rt.host().current_resident_seats().seats;
        if seats.len() < 3 || !seats.contains_key(seat) {
            return Err(refused(
                "consensus_election_refused",
                "an election needs at least three seats, the caller among them",
            ));
        }
        let leader = ConsensusLeader(rt);
        leader.with_term(|| {
            let now = Utc::now();
            for election in self.elections()? {
                if election.state == DecisionRequestState::Open {
                    return Err(refused(
                        "consensus_election_open",
                        format!("election {} is still open", election.id),
                    ));
                }
                if election
                    .consensus_route()
                    .and_then(|route| route.reader.as_ref())
                    .is_some_and(|reader| reader.requester == seat)
                    && now - election.raised_at < Duration::hours(CONSENSUS_ELECTION_COOLDOWN_HOURS)
                {
                    return Err(refused(
                        "consensus_election_cooldown",
                        format!(
                            "this seat called election {} less than {CONSENSUS_ELECTION_COOLDOWN_HOURS} hours ago",
                            election.id
                        ),
                    ));
                }
            }
            // Elections are not shadowed: the lease they decide is live.
            let route = self.route_for_reader(
                ConsensusList::QuorumApproval,
                CONSENSUS_ELECTION_TAG.into(),
                Some(ConsensusReaderRoute {
                    requester: seat.to_string(),
                    requester_family: self.model_family(run_id),
                    shadow: false,
                }),
                now,
            )?;
            let revision =
                ResidentAuthority::from_history(&task::get_task_history(rt.stored(), mandate)?)
                    .map_err(|error| {
                        OrbitError::Execution(format!("invalid resident authority record: {error}"))
                    })?
                    .revision;
            let answers = seats
                .keys()
                .map(|candidate| {
                    DecisionAnswer::plain(
                        candidate.clone(),
                        candidate.clone(),
                        format!("Seat {candidate} leads under a new term until its shift ends"),
                    )
                })
                .collect();
            let mut request = DecisionRequest::new(
                mandate.to_string(),
                DecisionGate::ConsensusDecision,
                answers,
                DecisionBinding::ResidentAuthority { revision },
                DecisionGate::ConsensusDecision.as_str().into(),
                now,
            )
            .with_summary("Which seat should lead?".into(), None)
            .with_topic_and_filer(None, seat.to_string())
            .with_category(&rt.base().workspace_id()?);
            request.consensus_decision = Some(Box::new(ConsensusDecision {
                tags: vec![CONSENSUS_ELECTION_TAG.to_string()],
                cycle: cycle.to_string(),
                route,
                verdicts: Vec::new(),
                disputes: Vec::new(),
                election: Some(ConsensusElection {
                    incumbent: leader.live(now)?.map(|lease| lease.seat),
                    cites: vec![cited.id.clone()],
                    reason: reason.to_string(),
                }),
            }));
            rt.stored().stores().task_records().update(
                mandate,
                TaskRecordUpdateParams {
                    actor: seat.to_string(),
                    append_history: vec![request.history_entry(seat)],
                    ..Default::default()
                },
            )?;
            Ok(request)
        })
    }

    /// Every open election with the workspace and task that own it, read
    /// without a lock. Operator naming locks each owning task before it
    /// withdraws any of them.
    #[cfg(feature = "test-support")]
    pub(super) fn open_elections(&self) -> Result<Vec<OpenElection>, OrbitError> {
        let mut open = Vec::new();
        for election in self.elections()? {
            if election.state != DecisionRequestState::Open {
                continue;
            }
            let (owner, task_id) = self.locate(&election.id)?;
            open.push(OpenElection {
                id: election.id,
                owner,
                task_id,
            });
        }
        Ok(open)
    }

    /// Give the lease to the winner a settling ballot named, once: only
    /// while the lease still holds the term that ballot recorded. A later
    /// term means the winner was installed already or the lease moved on,
    /// so a retry neither drops the win nor advances the term twice. The
    /// caller holds the term lock.
    pub(super) fn install_winner(
        &self,
        request: &DecisionRequest,
        now: DateTime<Utc>,
    ) -> Result<(), OrbitError> {
        if request.consensus_election().is_none() || request.state != DecisionRequestState::Answered
        {
            return Ok(());
        }
        // A split or silent election keeps the incumbent's lease as it is.
        let Some(winner) = request
            .resolution
            .as_ref()
            .filter(|resolution| {
                resolution.consensus_resolution_source()
                    != Some(ConsensusResolutionSource::ElectionIncumbentKept)
            })
            .map(|resolution| &resolution.answer_id)
        else {
            return Ok(());
        };
        // The settling ballot is the last one cast for the winner.
        let Some(from_term) = request
            .consensus_route()
            .and_then(|route| route.panel.as_ref())
            .and_then(|panel| {
                panel
                    .ballots
                    .iter()
                    .rev()
                    .find(|ballot| &ballot.answer_id == winner)
            })
            .and_then(|ballot| ballot.lease_term)
        else {
            return Ok(());
        };
        let leader = ConsensusLeader(self.0);
        if leader.term()? != from_term {
            return Ok(());
        }
        if leader.install_elected(winner, now)?.is_none() {
            tracing::warn!(
                request = %request.id,
                seat = %winner,
                "elected seat has no active shift; the lease is unchanged",
            );
        }
        Ok(())
    }

    /// Every election on this host, open or closed.
    fn elections(&self) -> Result<Vec<DecisionRequest>, OrbitError> {
        let mut elections = Vec::new();
        for workspace in self.owner_workspaces()? {
            elections.extend(
                task::list_decision_requests(
                    &workspace.reader,
                    Some(DecisionGate::ConsensusDecision),
                    None,
                    true,
                )?
                .into_iter()
                .filter(|request| request.consensus_election().is_some()),
            );
        }
        Ok(elections)
    }
}

/// An open election and the workspace and task that own it.
#[cfg(feature = "test-support")]
pub(super) struct OpenElection {
    pub(super) id: String,
    pub(super) owner: Run,
    pub(super) task_id: String,
}

#[cfg(feature = "test-support")]
impl OpenElection {
    /// Withdraw the election, as the operator naming a leader does. The
    /// caller holds the owning task's write lock. A ballot that settled it
    /// before that lock was taken already ended it; that outcome stands.
    pub(super) fn withdraw(&self, actor: &str) -> Result<bool, OrbitError> {
        let open = task::local_task_decision_requests(&self.owner, &self.task_id)?
            .requests
            .iter()
            .any(|request| request.id == self.id && request.state == DecisionRequestState::Open);
        if !open {
            return Ok(false);
        }
        self.owner.stored().stores().task_records().update(
            &self.task_id,
            TaskRecordUpdateParams {
                actor: actor.to_string(),
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), actor, DECISION_WITHDRAWN_EVENT)
                        .with_note(Some(self.id.clone())),
                ],
                ..Default::default()
            },
        )?;
        Ok(true)
    }
}

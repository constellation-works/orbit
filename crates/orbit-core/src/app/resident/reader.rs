//! Leader-list routing, addressed wake reads and peer verdict writes.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_config::ConsensusQuorum;
use orbit_store::ConsensusLease;
use orbit_types::task::{
    BallotCheck, CONSENSUS_CALL_DECLINE, ConsensusResolutionSource, CouncilBallot, CouncilPanel,
    DECISION_ANSWERED_EVENT, DECISION_REOPENED_EVENT, DecisionGate, DecisionRequest,
    DecisionRequestState, DecisionResolution, TaskHistoryEntry,
};
use orbit_types::workflow::{
    CONSENSUS_BALLOT_EVENT, CONSENSUS_PEER_ACTOR, CONSENSUS_VERDICT_EVENT, ConsensusCallRoute,
    ConsensusList, ConsensusReaderRoute, ConsensusVerdict,
};
use serde_json::{Value, json};

use super::consensus_hold::ConsensusHold;
use super::dispute::{DISPUTE_ANSWER, ELECT_ANSWER};
use super::guard::refused;
use super::{ConsensusLeader, ResidentMandateState};
use crate::app::task::{self, TaskRecordUpdateParams, TaskRecords};
use crate::runtime::Run;
use crate::runtime::workspace::catalog::{FederatedWorkspaceTarget, WorkspaceScope};

pub(super) struct OwnerWorkspace {
    pub(super) reader: Run,
    target: Option<FederatedWorkspaceTarget>,
}

struct RequestOwner {
    workspace: OwnerWorkspace,
    task_id: String,
    gate: DecisionGate,
}

pub(super) struct AddressedRequest {
    pub(super) request: DecisionRequest,
    pub(super) term: Option<u64>,
}

#[cfg(feature = "test-support")]
#[derive(Default)]
struct Agreement {
    total: usize,
    matched: usize,
}

#[cfg(feature = "test-support")]
impl Agreement {
    fn json(&self) -> Value {
        json!({
            "total": self.total,
            "matched": self.matched,
            "share": (self.total != 0).then(|| self.matched as f64 / self.total as f64),
        })
    }
}

pub(crate) struct ConsensusReader<'a>(pub(crate) &'a Run);

impl ConsensusReader<'_> {
    pub(super) fn route(
        &self,
        list: ConsensusList,
        decided_by: String,
        requester: Option<String>,
        run_id: &str,
        now: DateTime<Utc>,
    ) -> Result<ConsensusCallRoute, OrbitError> {
        let rt = self.0;
        let reader = requester.map(|requester| ConsensusReaderRoute {
            requester,
            requester_family: self.model_family(run_id),
            shadow: rt.base().consensus_settings().shadow(),
        });
        self.route_for_reader(list, decided_by, reader, now)
    }

    pub(super) fn route_for_reader(
        &self,
        list: ConsensusList,
        decided_by: String,
        reader: Option<ConsensusReaderRoute>,
        now: DateTime<Utc>,
    ) -> Result<ConsensusCallRoute, OrbitError> {
        let rt = self.0;
        let panel = if let (ConsensusList::QuorumApproval, Some(reader)) = (list, &reader) {
            let seats = rt.host().current_resident_seats().seats;
            if seats.len() < 3 || !seats.contains_key(&reader.requester) {
                None
            } else {
                let voters: Vec<_> = seats
                    .into_keys()
                    .filter(|seat| seat != &reader.requester)
                    .collect();
                let required = match rt.base().consensus_settings().quorum() {
                    ConsensusQuorum::Majority => voters.len() / 2 + 1,
                    ConsensusQuorum::All => voters.len(),
                };
                Some(CouncilPanel {
                    seats: voters,
                    required,
                    opened_at: now,
                    ballots: Vec::new(),
                    tally: Default::default(),
                })
            }
        } else {
            None
        };
        let leader_term = if list == ConsensusList::LeaderApproval && reader.is_some() {
            ConsensusLeader(rt).live(now)?.map(|lease| lease.term)
        } else {
            None
        };
        let to_operator = match list {
            ConsensusList::OperatorOnly => true,
            ConsensusList::NoApproval => false,
            ConsensusList::LeaderApproval => reader.as_ref().is_none_or(|reader| reader.shadow),
            ConsensusList::QuorumApproval => {
                panel.is_none() || reader.as_ref().is_none_or(|reader| reader.shadow)
            }
        };
        Ok(ConsensusCallRoute {
            list,
            decided_by,
            leader_term,
            to_operator,
            reader,
            panel,
        })
    }

    pub(super) fn add_to_brief(
        &self,
        seat: &str,
        open_requests: &mut Vec<Value>,
    ) -> Result<(), OrbitError> {
        for addressed in self.addressed(seat, Utc::now())? {
            let entry = match open_requests
                .iter_mut()
                .find(|entry| entry["id"] == addressed.request.id)
            {
                Some(existing) => existing,
                None => {
                    open_requests.push(task::decision_request_json(&addressed.request));
                    open_requests.last_mut().ok_or_else(|| {
                        OrbitError::Execution("addressed request was not added to the brief".into())
                    })?
                }
            };
            entry["addressed_seat"] = json!(seat);
            if let Some(term) = addressed.term {
                entry["term"] = json!(term);
            }
        }
        Ok(())
    }

    /// Look up the request's current audience by seat. Explicit addresses
    /// work for every gate. Leader routing follows the lease on every read.
    pub(super) fn addressed(
        &self,
        seat: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<AddressedRequest>, OrbitError> {
        let leader = ConsensusLeader(self.0).live(now)?;
        let mut addressed = Vec::new();
        for OwnerWorkspace { reader: rt, .. } in self.owner_workspaces()? {
            for request in task::DecisionWakeReads(&rt).addressed_candidates()? {
                let term = leader
                    .as_ref()
                    .filter(|leader| can_read(&request, leader, seat, now))
                    .map(|leader| leader.term);
                if term.is_some()
                    || request.addressed_seats.iter().any(|target| target == seat)
                    || voting_panel(&request, now).is_some_and(|panel| panel.can_vote(seat))
                {
                    addressed.push(AddressedRequest { request, term });
                }
            }
        }
        addressed.sort_by(|a, b| a.request.id.cmp(&b.request.id));
        Ok(addressed)
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn stats(&self) -> Result<Value, OrbitError> {
        let mut same = Agreement::default();
        let mut different = Agreement::default();
        let mut unknown = Agreement::default();
        for OwnerWorkspace { reader: rt, .. } in self.owner_workspaces()? {
            for request in task::list_decision_requests(&rt, None, None, true)? {
                let Some(operator) = request
                    .resolution
                    .as_ref()
                    .filter(|resolution| !resolution.is_automation_answer())
                else {
                    continue;
                };
                let mut record = |answer: &str, same_family| {
                    let group = match same_family {
                        Some(true) => &mut same,
                        Some(false) => &mut different,
                        None => &mut unknown,
                    };
                    group.total += 1;
                    group.matched += usize::from(answer == operator.answer_id);
                };
                for verdict in request
                    .consensus_verdicts()
                    .iter()
                    .filter(|verdict| verdict.shadow)
                {
                    record(&verdict.answer_id, verdict.same_family);
                }
                if let Some(route) = request.consensus_route()
                    && route.reader.as_ref().is_some_and(|reader| reader.shadow)
                    && let Some(panel) = &route.panel
                {
                    for ballot in &panel.ballots {
                        record(&ballot.answer_id, ballot.same_family);
                    }
                }
            }
        }
        Ok(json!({
            "same_family": same.json(),
            "different_family": different.json(),
            "unknown_family": unknown.json(),
        }))
    }

    /// Answer through the authenticated resident broker. The action key
    /// comes from the guard's ledger ticket and is never an input field.
    pub(crate) fn answer(
        &self,
        action_key: &str,
        input: &Value,
    ) -> Result<DecisionRequest, OrbitError> {
        let rt = self.0;
        let (mandate_id, cycle) = cycle_binding(action_key)?;
        let id = required(input, "id")?;
        let (owner, task_id) = self.locate(id)?;
        owner.stored().ensure_coordination_task_write_permitted()?;
        let note = input["note"]
            .as_str()
            .map(str::trim)
            .filter(|note| !note.is_empty());
        if let Some(note) = note {
            super::BlindSeats(rt.host()).check_text([("note", note)])?;
        }
        let target = ConsensusReader(&owner);
        let write = || {
            let (seat, run_id) = self.live_seat(mandate_id, cycle)?;
            let family = self.model_family(&run_id);
            let request = target.request_for_settlement(&task_id, id)?;
            let route = request
                .consensus_route()
                .and_then(|route| route.reader.as_ref())
                .ok_or_else(|| {
                    refused(
                        "consensus_reader_refused",
                        "this request has no peer reader",
                    )
                })?;
            let is_requester = route.requester == seat
                || request.task_id == mandate_id
                || request
                    .consensus_call
                    .as_ref()
                    .is_some_and(|call| call.mandate_id == mandate_id);
            let answer = input["answer"].as_str().map(str::trim);
            let ballot = checked_ballot(&request, input);
            if !ballot && matches!(answer, Some(DISPUTE_ANSWER | ELECT_ANSWER)) {
                let reason = note.ok_or_else(|| {
                    refused("consensus_reason_required", "give the reason as `note`")
                })?;
                if answer == Some(ELECT_ANSWER) {
                    return self.call_election(
                        (mandate_id, cycle),
                        &seat,
                        &run_id,
                        &request,
                        reason,
                    );
                }
                target.dispute(&request, &seat, reason)?;
                return target.request_for_settlement(&task_id, id);
            }
            if let Some(tag) = input["add_tag"].as_str() {
                if is_requester {
                    return Err(refused(
                        "consensus_tag_refused",
                        "the requesting seat or mandate cannot add a reader tag",
                    ));
                }
                self.add_tag(&target, &request, (&seat, mandate_id), tag, input)?;
                return target.request_for_settlement(&task_id, id);
            }
            let answer = required(input, "answer")?;
            if !ballot && answer == "appeal" {
                if route.requester != seat
                    || !request
                        .consensus_call
                        .as_ref()
                        .is_some_and(|call| call.mandate_id == mandate_id)
                    || !request.resolution.as_ref().is_some_and(|resolution| {
                        resolution.answered_by == CONSENSUS_PEER_ACTOR
                            && resolution.answer_id == CONSENSUS_CALL_DECLINE
                    })
                {
                    return Err(refused(
                        "consensus_appeal_refused",
                        "only the requester may appeal a peer decline",
                    ));
                }
                let entry = TaskHistoryEntry::new(
                    Utc::now(),
                    CONSENSUS_PEER_ACTOR,
                    DECISION_REOPENED_EVENT,
                )
                .with_note(Some(json!({"request_id": id, "note": note}).to_string()))
                .with_operation_id(Some(id.to_string()));
                target.record_reader_history(&task_id, vec![entry])?;
            } else {
                if is_requester {
                    return Err(refused(
                        "consensus_self_answer",
                        "the requesting seat or mandate cannot answer",
                    ));
                }
                let checked = checked(input)?;
                super::BlindSeats(rt.host()).check_text(checked.iter().flat_map(|entry| {
                    [
                        ("checked.id", entry.id.as_str()),
                        ("checked.confirmed", entry.confirmed.as_str()),
                    ]
                }))?;
                let same_family = route
                    .requester_family
                    .as_ref()
                    .zip(family.as_ref())
                    .map(|(requester, reader)| requester == reader);
                if request
                    .consensus_route()
                    .is_some_and(|route| route.list == ConsensusList::QuorumApproval)
                {
                    if request.consensus_election().is_some()
                        && request.state == DecisionRequestState::Answered
                        && route_ballot_cast(&request, &seat)
                    {
                        // A retry after the settling ballot committed but
                        // the lease did not: finish installing the winner.
                        return ConsensusLeader(rt).with_term(|| {
                            let settled = target.request_for_settlement(&task_id, id)?;
                            target.install_winner(&settled, Utc::now())?;
                            Ok(settled)
                        });
                    }
                    let panel = voting_panel(&request, Utc::now())
                        .filter(|panel| panel.can_vote(&seat))
                        .ok_or_else(|| {
                            refused(
                                "consensus_voter_refused",
                                "this request is not accepting a ballot from this seat",
                            )
                        })?;
                    target.validate_answer(&request, answer)?;
                    if request.consensus_election().is_some() && answer == seat {
                        return Err(refused(
                            "consensus_self_vote",
                            "a seat cannot vote for itself",
                        ));
                    }
                    let ballot = CouncilBallot {
                        request_id: id.to_string(),
                        reader: seat,
                        answer_id: answer.to_string(),
                        checked,
                        note: note.map(str::to_string),
                        same_family,
                        reader_family: family,
                        lease_term: None,
                        at: Utc::now(),
                    };
                    if request.consensus_election().is_none() {
                        let history = ballot_history(panel, ballot, route.shadow);
                        target.record_reader_history(&task_id, history)?;
                        return target.request_for_settlement(&task_id, id);
                    }
                    // The ballot that elects a winner installs it under the
                    // same term lock that fences reader verdicts, from the
                    // term it records.
                    let leader = ConsensusLeader(rt);
                    return leader.with_term(|| {
                        let ballot = CouncilBallot {
                            lease_term: Some(leader.term()?),
                            ..ballot
                        };
                        let history = ballot_history(panel, ballot, route.shadow);
                        target.record_reader_history(&task_id, history)?;
                        let settled = target.request_for_settlement(&task_id, id)?;
                        target.install_winner(&settled, Utc::now())?;
                        Ok(settled)
                    });
                }
                let term = input["term"].as_u64().ok_or_else(|| {
                    refused(
                        "consensus_term_required",
                        "include the term shown on the addressed leader request",
                    )
                })?;
                let leader = ConsensusLeader(rt);
                leader.with_term(|| {
                    let now = Utc::now();
                    let lease = leader
                        .live(now)?
                        .filter(|lease| lease.term == term)
                        .ok_or_else(|| {
                            refused("consensus_term_stale", "the leader term has changed")
                        })?;
                    if (lease.seat == seat && lease.mandate != mandate_id)
                        || !can_read(&request, &lease, &seat, now)
                    {
                        return Err(refused(
                            "consensus_reader_refused",
                            "this request is not waiting on this seat",
                        ));
                    }
                    target.validate_answer(&request, answer)?;
                    let verdict = ConsensusVerdict {
                        request_id: id.to_string(),
                        gate: request.gate,
                        answer_id: answer.to_string(),
                        reader: seat.clone(),
                        term,
                        checked,
                        note: note.map(str::to_string),
                        same_family,
                        reader_family: family,
                        shadow: route.shadow,
                        at: now,
                    };
                    target.record_reader_history(&task_id, verdict_history(verdict))?;
                    Ok(())
                })?;
            }
            target.request_for_settlement(&task_id, id)
        };
        let lock_and_write = || {
            // Order both task locks globally. The caller must still be live
            // when the answer commits in the requesting workspace.
            if mandate_id == task_id {
                task::with_task_write_locked(rt.stored(), mandate_id, write)
            } else if mandate_id < task_id.as_str() {
                task::with_task_write_locked(rt.stored(), mandate_id, || {
                    task::with_task_write_locked(owner.stored(), &task_id, write)
                })
            } else {
                task::with_task_write_locked(owner.stored(), &task_id, || {
                    task::with_task_write_locked(rt.stored(), mandate_id, write)
                })
            }
        };
        let calling_election = input["answer"].as_str().map(str::trim) == Some(ELECT_ANSWER)
            && !checked_ballot(&target.request_for_settlement(&task_id, id)?, input);
        if calling_election {
            #[cfg(feature = "test-support")]
            super::leader::notify_election_open_arrival(&rt.base().global_root());
            ConsensusLeader(rt).with_naming(lock_and_write)
        } else {
            lock_and_write()
        }
    }

    /// Recheck the calling cycle under its mandate task lock.
    pub(super) fn live_seat(
        &self,
        mandate_id: &str,
        cycle: &str,
    ) -> Result<(String, String), OrbitError> {
        let rt = self.0;
        let task = task::get_task(rt.stored(), mandate_id)?;
        let history = task::get_task_history(rt.stored(), mandate_id)?;
        let view = super::read::resident_view(rt, task, &history)?;
        let grant = super::due::cycle_grant(&history, cycle)
            .filter(|grant| !grant.observe_only)
            .ok_or_else(bad_cycle)?;
        if view.state().0 != ResidentMandateState::Active
            || !super::guard::live_cycle_home_grant_local(rt.stored(), &grant.run_id)
                .is_some_and(|(_, live)| live.cycle == cycle)
        {
            return Err(bad_cycle());
        }
        let seat = view
            .mandate
            .ok()
            .filter(|mandate| {
                mandate
                    .deadline
                    .is_none_or(|deadline| deadline > Utc::now())
            })
            .and_then(|mandate| mandate.seat)
            .ok_or_else(|| refused("consensus_reader_refused", "this mandate has no live seat"))?;
        Ok((seat, grant.run_id))
    }

    pub(super) fn model_family(&self, run_id: &str) -> Option<String> {
        let run = crate::app::run::show_job_run_observed(self.0.stored(), run_id).ok()?;
        orbit_types::identity::infer_agent_family_from_model(run.crew_model.as_deref()?)
    }

    pub(super) fn record_reader_history(
        &self,
        task_id: &str,
        entries: Vec<TaskHistoryEntry>,
    ) -> Result<(), OrbitError> {
        self.0.stored().stores().task_records().update(
            task_id,
            TaskRecordUpdateParams {
                actor: CONSENSUS_PEER_ACTOR.to_string(),
                append_history: entries,
                ..Default::default()
            },
        )?;
        Ok(())
    }

    pub(super) fn request_gate(&self, id: &str) -> Result<DecisionGate, OrbitError> {
        self.find_request(id).map(|located| located.gate)
    }

    pub(super) fn owner_workspaces(&self) -> Result<Vec<OwnerWorkspace>, OrbitError> {
        let rt = self.0;
        let mut workspaces = vec![OwnerWorkspace {
            reader: rt.clone(),
            target: None,
        }];
        let Some(catalog) = rt.stored().workspace_catalog() else {
            return Ok(workspaces);
        };
        let home_ids = super::guard::canonical_workspace_ids(rt.base())?;
        for target in catalog.resolve_scope(&WorkspaceScope::AllRegistered)? {
            if home_ids.contains(&target.workspace_id) {
                continue;
            }
            match catalog.open_observational(&target).and_then(Run::open) {
                Ok(reader) if !reader.base().role().is_replica() => {
                    workspaces.push(OwnerWorkspace {
                        reader,
                        target: Some(target),
                    });
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(
                    workspace = %target.name,
                    %error,
                    "could not inspect workspace for resident consensus",
                ),
            }
        }
        Ok(workspaces)
    }

    pub(super) fn locate(&self, id: &str) -> Result<(Run, String), OrbitError> {
        let RequestOwner {
            workspace: OwnerWorkspace { reader, target },
            task_id,
            ..
        } = self.find_request(id)?;
        let owner = match target {
            Some(target) => self
                .0
                .stored()
                .workspace_catalog()
                .ok_or_else(|| OrbitError::Execution("missing workspace catalog".into()))?
                .open(&target)
                .and_then(Run::open)?,
            None => reader,
        };
        Ok((owner, task_id))
    }

    fn validate_answer(&self, request: &DecisionRequest, answer: &str) -> Result<(), OrbitError> {
        if request.gate == DecisionGate::ConsensusCall {
            ConsensusHold(self.0).validate_answer(request, answer)
        } else if request.answer(answer).is_some() {
            Ok(())
        } else {
            Err(refused(
                "consensus_answer_invalid",
                format!("no answer `{answer}` on this request"),
            ))
        }
    }

    fn request_for_settlement(
        &self,
        task_id: &str,
        id: &str,
    ) -> Result<DecisionRequest, OrbitError> {
        task::local_task_decision_requests(self.0, task_id)?
            .requests
            .into_iter()
            .find(|request| request.id == id)
            .ok_or_else(|| refused("consensus_request_not_found", format!("no request `{id}`")))
    }

    fn find_request(&self, id: &str) -> Result<RequestOwner, OrbitError> {
        let id = id.trim();
        for workspace in self.owner_workspaces()? {
            if let Some((task_id, request)) =
                task::find_decision_request(&workspace.reader, id, None, false)?
            {
                return Ok(RequestOwner {
                    workspace,
                    task_id,
                    gate: request.gate,
                });
            }
        }
        Err(refused(
            "consensus_request_not_found",
            format!("no decision request `{id}` on this host"),
        ))
    }
}

fn bad_cycle() -> OrbitError {
    refused("resident_cycle_stale", "no active resident cycle")
}

pub(super) fn cycle_binding(action_key: &str) -> Result<(&str, &str), OrbitError> {
    let mut parts = action_key.split(':');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("resident"), Some(mandate_id), Some(cycle)) => Ok((mandate_id, cycle)),
        _ => Err(bad_cycle()),
    }
}

/// Fields specific to the peer reader path. The normal triage answer still
/// requires the existing triage right and its independent admission checks.
pub(super) fn is_reader_answer(input: &Value) -> bool {
    input.get("term").is_some()
        || input.get("checked").is_some()
        || input.get("add_tag").is_some()
        || input["answer"] == "appeal"
        || input["answer"] == DISPUTE_ANSWER
        || input["answer"] == ELECT_ANSWER
}

pub(super) fn can_read(
    request: &DecisionRequest,
    lease: &ConsensusLease,
    seat: &str,
    now: DateTime<Utc>,
) -> bool {
    let Some(route) = request.consensus_route() else {
        return false;
    };
    let Some(reader) = &route.reader else {
        return false;
    };
    request.state == DecisionRequestState::Open
        && route.list == ConsensusList::LeaderApproval
        && request.consensus_verdicts().is_empty()
        && now - request.reader_window_start()
            < chrono::Duration::hours(orbit_types::workflow::CONSENSUS_READER_TIMEOUT_HOURS)
        && reader.requester != seat
        && (lease.seat == seat || lease.seat == reader.requester)
}

/// Whether `checked` makes an action-word answer (`appeal`, `dispute`,
/// `elect`) a ballot. Only an election reads `checked` as a ballot, so a
/// configured seat with one of those names stays selectable there. A held
/// call keeps those answers as commands with or without `checked`.
fn checked_ballot(request: &DecisionRequest, input: &Value) -> bool {
    !input["checked"].is_null() && request.consensus_election().is_some()
}

fn checked(input: &Value) -> Result<Vec<BallotCheck>, OrbitError> {
    let checks: Vec<BallotCheck> =
        serde_json::from_value(input["checked"].clone()).unwrap_or_default();
    if checks.is_empty()
        || checks
            .iter()
            .any(|entry| entry.id.trim().is_empty() || entry.confirmed.trim().is_empty())
    {
        return Err(refused(
            "consensus_checked_required",
            "checked must list record ids and what was confirmed",
        ));
    }
    Ok(checks)
}

fn required<'a>(input: &'a Value, field: &str) -> Result<&'a str, OrbitError> {
    input[field]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| OrbitError::InvalidInput(format!("`{field}` is required")))
}

fn verdict_history(verdict: ConsensusVerdict) -> Vec<TaskHistoryEntry> {
    let entry = |event: &str, note: Value| {
        TaskHistoryEntry::new(verdict.at, CONSENSUS_PEER_ACTOR, event)
            .with_operation_id(Some(verdict.request_id.clone()))
            .with_note(Some(note.to_string()))
    };
    let mut entries = vec![entry(CONSENSUS_VERDICT_EVENT, json!(verdict))];
    if !verdict.shadow {
        let resolution = DecisionResolution {
            actor: None,
            request_id: verdict.request_id.clone(),
            answer_id: verdict.answer_id,
            answered_by: CONSENSUS_PEER_ACTOR.to_string(),
            provenance: Some(format!("seat {}", verdict.reader)),
            consensus_source: Some(ConsensusResolutionSource::Seat {
                seat: verdict.reader,
            }),
            note: verdict.note,
            answered_at: verdict.at,
            precedent: None,
            model: None,
            confirmation: None,
            apply: None,
            act_apply: None,
            allowed: None,
        };
        entries.push(entry(DECISION_ANSWERED_EVENT, json!(resolution)));
    }
    entries
}

/// Whether `seat` has a ballot on the request's panel.
fn route_ballot_cast(request: &DecisionRequest, seat: &str) -> bool {
    request
        .consensus_route()
        .and_then(|route| route.panel.as_ref())
        .is_some_and(|panel| panel.ballots.iter().any(|ballot| ballot.reader == seat))
}

pub(super) fn voting_panel(request: &DecisionRequest, now: DateTime<Utc>) -> Option<&CouncilPanel> {
    let route = request.consensus_route()?;
    let panel = route.panel.as_ref()?;
    (request.state == DecisionRequestState::Open
        && route.list == ConsensusList::QuorumApproval
        && !panel.timed_out(now)
        && (!route.to_operator || route.reader.as_ref().is_some_and(|reader| reader.shadow)))
    .then_some(panel)
}

fn ballot_history(
    panel: &CouncilPanel,
    ballot: CouncilBallot,
    shadow: bool,
) -> Vec<TaskHistoryEntry> {
    let id = &ballot.request_id;
    let mut entries = vec![
        TaskHistoryEntry::new(ballot.at, CONSENSUS_PEER_ACTOR, CONSENSUS_BALLOT_EVENT)
            .with_operation_id(Some(id.clone()))
            .with_note(Some(json!(ballot).to_string())),
    ];
    if !shadow
        && panel
            .tally
            .get(&ballot.answer_id)
            .copied()
            .unwrap_or_default()
            + 1
            >= panel.required
    {
        let resolution = DecisionResolution {
            actor: None,
            request_id: id.clone(),
            answer_id: ballot.answer_id,
            answered_by: CONSENSUS_PEER_ACTOR.to_string(),
            provenance: Some("quorum panel".into()),
            consensus_source: Some(ConsensusResolutionSource::QuorumPanel),
            note: None,
            answered_at: ballot.at,
            precedent: None,
            model: None,
            confirmation: None,
            apply: None,
            act_apply: None,
            allowed: None,
        };
        entries.push(
            TaskHistoryEntry::new(ballot.at, CONSENSUS_PEER_ACTOR, DECISION_ANSWERED_EVENT)
                .with_operation_id(Some(id.clone()))
                .with_note(Some(json!(resolution).to_string())),
        );
    }
    entries
}

/// Report shadow agreement counts and shares during an integration test.
#[cfg(feature = "test-support")]
pub fn consensus_reader_stats_for_test(rt: &Run) -> Result<Value, OrbitError> {
    ConsensusReader(rt).stats()
}

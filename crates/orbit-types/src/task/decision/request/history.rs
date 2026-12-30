//! Effective decision-request states folded from task history.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use super::act::{
    ACT_COUNCIL_ACTOR, ACT_COUNCIL_BALLOT_EVENT, ACT_COUNCIL_SEATED_EVENT, ActCouncil,
    ActCouncilBallot,
};
use super::binding::{self, DecisionBinding};
use super::council_ballot::CouncilBallot;
use super::gates::{CONSENSUS_CALL_APPROVE, CONSENSUS_CALL_DECLINE, DecisionGate};
use super::model::{
    ConsensusResolutionSource, DECISION_ANSWERED_EVENT, DECISION_APPLIED_EVENT,
    DECISION_APPLY_UNKNOWN_GRACE_SECS, DECISION_MODEL_CONFIRMED_EVENT, DECISION_REOPENED_EVENT,
    DECISION_SUPERSEDED_EVENT, DECISION_SUPERSESSION_REASON_EVENT, DECISION_WITHDRAWN_EVENT,
    DEFAULT_DECISION_REQUEST_TTL_HOURS, DecisionApplied, DecisionApplyState, DecisionRequest,
    DecisionRequestState, DecisionResolution, DecisionSupersessionReason, MODEL_ANSWER_ACTOR,
    ModelAnswerConfirmation, reader_window_start,
};
use crate::task::{Task, TaskHistoryEntry, TaskStatus};
use crate::workflow::{
    CONSENSUS_BALLOT_EVENT, CONSENSUS_CALL_APPROVAL_TTL_HOURS, CONSENSUS_DISPUTE_EVENT,
    CONSENSUS_PEER_ACTOR, CONSENSUS_READER_TIMEOUT_HOURS, CONSENSUS_TAG_ADDED_EVENT,
    CONSENSUS_VERDICT_EVENT, ConsensusCallRoute, ConsensusCallState, ConsensusDispute,
    ConsensusList, ConsensusTagAddition, ConsensusVerdict, ELECTION_KEPT_PROVENANCE,
    RESIDENT_ACTION_EVENT, ResidentActionPhase, ResidentActionRow, resident_authority_revision,
    resident_control_ended,
};

/// Note body of a [`DECISION_REOPENED_EVENT`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct DecisionReopenNote {
    request_id: String,
}

/// A change to a consensus request's route, in history order.
enum RouteChange {
    /// A reader's tag, which applies only when it requires a stricter list.
    Tag(ConsensusTagAddition),
    /// A dispute that moved the request up one list.
    Dispute(ConsensusCallRoute),
}

/// Every decision request in `history`, oldest first, with its effective
/// state: a request is `answered` when the latest of a `decision_answered`
/// entry and a later [`DECISION_REOPENED_EVENT`] for the same request is the
/// answer (or its own resolution records one), `expired` once its expiry
/// passes, and `superseded` when its binding is no longer current or a newer
/// request for the same task follows it. At most one request per task reads
/// as `open` in gates that share a task-wide binding. Plugin requests are
/// scoped by plugin and subject. A [`DecisionGate::ModelAnswerReview`]
/// request stays current while the model answer it reviews stands and never
/// supersedes or is superseded by another request. A [`DECISION_MODEL_CONFIRMED_EVENT`]
/// written by a human sets the reviewed answer's derived `confirmation`. An
/// approval ([`DecisionBinding::TaskRevision`]) is superseded
/// for good by a description or criteria edit, status move or, for a review
/// approval, a candidate change after its raise, so restoring the earlier
/// state does not reopen it. A precedent answer's bookkeeping status moves
/// ([`is_precedent_bookkeeping`](binding::is_precedent_bookkeeping)) are not that status move: reversing the
/// answer with [`DECISION_REOPENED_EVENT`] and restoring the prior status
/// makes the request readable as open again.
///
/// Supply the current task and its history. `pilot_operation` is the latest
/// assessment operation id only while its admission hold still applies;
/// pass `None` when the hold is cleared. Block episodes use the latest move
/// to `blocked`, with the same nanosecond timestamp key as block triage.
pub fn decision_requests_from_history(
    task: &Task,
    history: &[TaskHistoryEntry],
    pilot_operation: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<DecisionRequest> {
    // Oldest first. A later answer clears a reopen; a later reopen clears the
    // answer. Anything else leaves the latest of the two in place.
    let mut folded: std::collections::BTreeMap<String, (DecisionResolution, bool)> =
        std::collections::BTreeMap::new();
    let mut verdicts: BTreeMap<String, Vec<ConsensusVerdict>> = BTreeMap::new();
    let mut ballots: BTreeMap<String, Vec<CouncilBallot>> = BTreeMap::new();
    let mut route_changes: BTreeMap<String, Vec<RouteChange>> = BTreeMap::new();
    let mut disputes: BTreeMap<String, Vec<ConsensusDispute>> = BTreeMap::new();
    // Settlements a dispute withdrew, until the request is answered again.
    let mut dispute_withdrawn = BTreeSet::new();
    // Requests a dispute reopened with a new route. Their extended expiry
    // outlives any later answer or reversal.
    let mut dispute_extended = BTreeSet::new();
    let mut applied: BTreeMap<String, DecisionApplied> = BTreeMap::new();
    let mut withdrawn = BTreeSet::new();
    let mut superseded = BTreeSet::new();
    let mut supersession_reasons = BTreeMap::new();
    let mut last_close = None;
    let mut actions_by_key: BTreeMap<String, ResidentActionRow> = BTreeMap::new();
    // The latest council seated on each act request, with its run's ballots.
    let mut councils: BTreeMap<String, ActCouncil> = BTreeMap::new();
    for entry in history {
        if entry.by == ACT_COUNCIL_ACTOR
            && let Some(note) = entry.note.as_deref()
        {
            match entry.event.as_str() {
                // A later run's seating replaces an earlier one, whose
                // ballots no longer count.
                ACT_COUNCIL_SEATED_EVENT => {
                    if let Ok(mut council) = serde_json::from_str::<ActCouncil>(note) {
                        council.panel.ballots.clear();
                        council.panel.tally.clear();
                        council.state = Default::default();
                        council.to_operator = None;
                        councils.insert(council.request_id.clone(), council);
                    }
                }
                ACT_COUNCIL_BALLOT_EVENT => {
                    if let Ok(ballot) = serde_json::from_str::<ActCouncilBallot>(note)
                        && let Some(council) = councils.get_mut(&ballot.ballot.request_id)
                    {
                        council.record(ballot);
                    }
                }
                _ => {}
            }
        }
        if entry.event == CONSENSUS_VERDICT_EVENT
            && entry.by == CONSENSUS_PEER_ACTOR
            && let Some(verdict) = entry
                .note
                .as_deref()
                .and_then(|note| serde_json::from_str::<ConsensusVerdict>(note).ok())
        {
            verdicts
                .entry(verdict.request_id.clone())
                .or_default()
                .push(verdict);
        }
        if entry.by == CONSENSUS_PEER_ACTOR
            && let Some(note) = entry.note.as_deref()
        {
            match entry.event.as_str() {
                CONSENSUS_BALLOT_EVENT => {
                    if let Ok(ballot) = serde_json::from_str::<CouncilBallot>(note) {
                        ballots
                            .entry(ballot.request_id.clone())
                            .or_default()
                            .push(ballot);
                    }
                }
                CONSENSUS_TAG_ADDED_EVENT => {
                    if let Ok(addition) = serde_json::from_str::<ConsensusTagAddition>(note) {
                        route_changes
                            .entry(addition.request_id.clone())
                            .or_default()
                            .push(RouteChange::Tag(addition));
                    }
                }
                CONSENSUS_DISPUTE_EVENT => {
                    if let Ok(dispute) = serde_json::from_str::<ConsensusDispute>(note) {
                        if let Some(route) = dispute.route.clone() {
                            if let Some(state) = folded.get_mut(&dispute.request_id) {
                                state.1 = true;
                                dispute_extended.insert(dispute.request_id.clone());
                            }
                            dispute_withdrawn.insert(dispute.request_id.clone());
                            route_changes
                                .entry(dispute.request_id.clone())
                                .or_default()
                                .push(RouteChange::Dispute(route));
                        }
                        disputes
                            .entry(dispute.request_id.clone())
                            .or_default()
                            .push(dispute);
                    }
                }
                _ => {}
            }
        }
        if entry.to_status.is_some_and(TaskStatus::is_terminal) {
            last_close = Some(entry.at);
        }
        if entry.event == RESIDENT_ACTION_EVENT
            && let Some(row) = entry
                .note
                .as_deref()
                .and_then(|note| serde_json::from_str::<ResidentActionRow>(note).ok())
        {
            actions_by_key.insert(row.key.clone(), row);
        }
        if entry.event == DECISION_WITHDRAWN_EVENT
            && let Some(id) = entry.note.as_deref()
        {
            withdrawn.insert(id);
        }
        // Only the first outcome counts: an apply runs once. A later outcome
        // may only settle an act row the first left `pending`, as a script
        // act's run does when it ends.
        if entry.event == DECISION_APPLIED_EVENT
            && let Some(outcome) = entry
                .note
                .as_deref()
                .and_then(|note| serde_json::from_str::<DecisionApplied>(note).ok())
        {
            match applied.entry(outcome.request_id.clone()) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(outcome);
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    slot.get_mut().settle_pending_acts(outcome);
                }
            }
        }
        if entry.event == DECISION_SUPERSEDED_EVENT
            && let Some(id) = entry.note.as_deref()
        {
            superseded.insert(id);
        }
        if entry.event == DECISION_SUPERSESSION_REASON_EVENT
            && let Some(reason) = entry
                .note
                .as_deref()
                .and_then(|note| serde_json::from_str::<DecisionSupersessionReason>(note).ok())
        {
            supersession_reasons
                .entry(reason.request_id)
                .or_insert(reason.reason);
        }
        if entry.event == DECISION_ANSWERED_EVENT {
            let Some(note) = entry.note.as_deref() else {
                continue;
            };
            let Ok(mut resolution) = serde_json::from_str::<DecisionResolution>(note) else {
                continue;
            };
            resolution.actor.clone_from(&entry.actor);
            let request_id = if resolution.request_id.is_empty() {
                let Some(operation_id) = entry.operation_id.clone() else {
                    continue;
                };
                operation_id
            } else {
                resolution.request_id.clone()
            };
            dispute_withdrawn.remove(&request_id);
            folded.insert(request_id, (resolution, false));
        } else if entry.event == DECISION_REOPENED_EVENT {
            let Some(request_id) = entry.note.as_deref().and_then(|note| {
                serde_json::from_str::<DecisionReopenNote>(note)
                    .ok()
                    .map(|reopen| reopen.request_id)
                    .filter(|request_id| !request_id.is_empty())
            }) else {
                continue;
            };
            dispute_withdrawn.remove(&request_id);
            if let Some(state) = folded.get_mut(&request_id) {
                state.1 = true;
            }
        } else if entry.event == DECISION_MODEL_CONFIRMED_EVENT {
            let Some(confirmation) = entry
                .note
                .as_deref()
                .and_then(|note| serde_json::from_str::<ModelAnswerConfirmation>(note).ok())
            else {
                continue;
            };
            if confirmation.confirmed_by != entry.by
                || !crate::task::is_human_attributed_task_actor(&entry.by)
            {
                continue;
            }
            if let Some((resolution, false)) = folded.get_mut(&confirmation.request_id)
                && resolution.answered_by == MODEL_ANSWER_ACTOR
                && resolution.answered_at == confirmation.answered_at
            {
                resolution.confirmation = Some(confirmation);
            }
        }
    }
    // A review request is current while the model answer it reviews stands:
    // answered by the model at the bound time and not re-opened since.
    let standing_model_answer = |request_id: &str, answered_at: chrono::DateTime<chrono::Utc>| {
        folded
            .get(request_id)
            .is_some_and(|(resolution, reopened)| {
                !reopened
                    && resolution.answered_by == MODEL_ANSWER_ACTOR
                    && resolution.answered_at == answered_at
            })
    };
    let block_episode = (task.status == TaskStatus::Blocked)
        .then(|| {
            history
                .iter()
                .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
        })
        .flatten()
        .map(|entry| entry.at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true));
    let current_candidate = binding::current_candidate_identity(history);
    let authority_revision = resident_authority_revision(history);
    let mandate_ended = matches!(
        task.status,
        TaskStatus::Done | TaskStatus::Archived | TaskStatus::Rejected
    ) || resident_control_ended(history);
    let mut consensus_actions: BTreeMap<String, ResidentActionRow> = BTreeMap::new();
    for row in actions_by_key.into_values() {
        if let Some(request_id) = row
            .consensus
            .as_ref()
            .and_then(|consensus| consensus.request_id.as_deref())
        {
            consensus_actions.insert(request_id.to_string(), row);
        }
    }
    let binding_current = |request: &DecisionRequest| {
        request.task_id == task.id
            && match &request.binding {
                DecisionBinding::BlockEpisode { episode } => {
                    block_episode.as_ref() == Some(episode)
                }
                DecisionBinding::PilotOperation { operation_id } => {
                    task.status == TaskStatus::Backlog
                        && pilot_operation == Some(operation_id.as_str())
                }
                DecisionBinding::TaskRevision {
                    revision,
                    status,
                    candidate,
                } => {
                    *status == task.status
                        && (revision == &task.spec_digest()
                            || chrono::DateTime::parse_from_rfc3339(revision)
                                .is_ok_and(|revision| revision == task.updated_at))
                        && (!binding::binds_candidate(*status)
                            || candidate.as_deref() == current_candidate.as_deref())
                }
                DecisionBinding::ModelAnswer {
                    request_id,
                    answered_at,
                } => standing_model_answer(request_id, *answered_at),
                // A grant request lapses with any authority change and with
                // the mandate's end.
                DecisionBinding::ResidentAuthority { revision } => {
                    *revision == authority_revision
                        && (request.gate != DecisionGate::ConsensusDecision || !mandate_ended)
                        && !matches!(
                            task.status,
                            TaskStatus::Done | TaskStatus::Archived | TaskStatus::Rejected
                        )
                }
                DecisionBinding::PluginObject { .. } => {
                    !task.status.is_terminal()
                        && !last_close.is_some_and(|at| at >= request.raised_at)
                }
                // Current while the holder task stays open; a newer script
                // grant request on it supersedes this one (below), and the
                // answer path checks the script's live digest.
                DecisionBinding::ScriptGrant { .. } => !matches!(
                    task.status,
                    TaskStatus::Done | TaskStatus::Archived | TaskStatus::Rejected
                ),
                // A held resident call stays open while its mandate is active
                // and its authority revision still matches.
                DecisionBinding::ConsensusCall {
                    authority_revision: bound_revision,
                    ..
                } => *bound_revision == authority_revision && !mandate_ended,
            }
    };
    let mut requests: Vec<DecisionRequest> = history
        .iter()
        .filter_map(DecisionRequest::from_entry)
        .collect();
    // A model-answer review rides beside the request it reviews, and a
    // resident grant request beside the assignment's other requests: neither
    // supersedes an older request on the task nor is superseded by a newer
    // one; only its own binding retires it.
    let rides_beside = |gate: DecisionGate| {
        matches!(
            gate,
            DecisionGate::ModelAnswerReview
                | DecisionGate::ResidentAuthority
                | DecisionGate::ScriptGrant
                | DecisionGate::PluginRequest
                | DecisionGate::ConsensusCall
                | DecisionGate::ConsensusDecision
        )
    };
    // A script grant request is superseded by any later script grant request
    // on the same holder task: the script's bytes or requests moved on.
    let script_grant_keys: Vec<Option<String>> = requests
        .iter()
        .map(|request| (request.gate == DecisionGate::ScriptGrant).then(|| request.binding.key()))
        .collect();
    let task_ids: Vec<Option<String>> = requests
        .iter()
        .map(|request| (!rides_beside(request.gate)).then(|| request.task_id.clone()))
        .collect();
    // Keep the common binding of later raises for each object, or None if
    // their revisions or digests differ. An identical re-raise after expiry
    // leaves the expired request's state intact.
    let mut plugin_bindings = BTreeMap::new();
    let mut replaced = BTreeSet::new();
    for (index, request) in requests.iter().enumerate().rev() {
        if let DecisionBinding::PluginObject {
            plugin,
            subject,
            revision,
            manifest_digest,
        } = &request.binding
        {
            let binding = Some((revision, manifest_digest));
            let later = plugin_bindings.entry((plugin, subject)).or_insert(binding);
            if *later != binding {
                replaced.insert(index);
                *later = None;
            }
        }
    }
    for (index, request) in requests.iter_mut().enumerate() {
        if request.gate == DecisionGate::ActRequest
            && let Some(mut council) = councils.remove(&request.id)
        {
            council.settle_at(now);
            request.act_council = Some(Box::new(council));
        }
        let mut changes = route_changes.remove(&request.id).unwrap_or_default();
        let mut election_closed = None;
        if let Some(decision) = request.consensus_decision.as_deref_mut() {
            for change in std::mem::take(&mut changes) {
                match change {
                    RouteChange::Tag(addition) => {
                        if !decision.tags.contains(&addition.tag) {
                            decision.tags.push(addition.tag);
                        }
                        // An election keeps the quorum route it was called on,
                        // including for tag rows recorded before it was fenced.
                        if let Some(route) = addition.route
                            && route.list > decision.route.list
                            && decision.election.is_none()
                        {
                            decision.route = route;
                        }
                    }
                    RouteChange::Dispute(route) => decision.route = route,
                }
            }
            decision.verdicts = verdicts.remove(&request.id).unwrap_or_default();
            decision.disputes = disputes.remove(&request.id).unwrap_or_default();
            let election = decision.election.is_some();
            fold_consensus_route(
                &mut decision.route,
                &mut ballots,
                &request.id,
                reader_window_start(request.raised_at, &decision.disputes),
                now,
                election,
            );
            if election {
                election_closed = decision
                    .route
                    .panel
                    .as_ref()
                    .and_then(|panel| panel.closed_without_winner(now));
            }
        }
        if let Some(call) = request.consensus_call.as_deref_mut() {
            for change in changes {
                if let RouteChange::Dispute(route) = change {
                    call.route = route;
                }
            }
            call.verdicts = verdicts.remove(&request.id).unwrap_or_default();
            call.disputes = disputes.remove(&request.id).unwrap_or_default();
            fold_consensus_route(
                &mut call.route,
                &mut ballots,
                &request.id,
                reader_window_start(request.raised_at, &call.disputes),
                now,
                false,
            );
        }
        // A disputed settlement gets a fresh lifetime, including time for the
        // peers or the operator to act after escalation. It holds through
        // a later answer or reversal, so channel tokens and the closed record
        // keep the expiry they were minted against.
        if dispute_extended.contains(&request.id)
            && let Some(at) = request
                .consensus_disputes()
                .iter()
                .filter(|dispute| dispute.route.is_some())
                .map(|dispute| dispute.at)
                .max()
        {
            request.expires_at = request
                .expires_at
                .max(at + chrono::Duration::hours(DEFAULT_DECISION_REQUEST_TTL_HOURS));
        }
        // An election that closes short of a quorum keeps the incumbent.
        // The operator naming a leader withdraws it first.
        if let Some(closed_at) = election_closed
            && !folded.contains_key(&request.id)
            && !withdrawn.contains(request.id.as_str())
        {
            let incumbent = request
                .consensus_election()
                .and_then(|election| election.incumbent.clone())
                .filter(|incumbent| request.answer(incumbent).is_some());
            match incumbent {
                Some(incumbent) => {
                    request.state = DecisionRequestState::Answered;
                    request.resolution = Some(DecisionResolution {
                        actor: None,
                        request_id: request.id.clone(),
                        answer_id: incumbent,
                        answered_by: CONSENSUS_PEER_ACTOR.to_string(),
                        provenance: Some(ELECTION_KEPT_PROVENANCE.to_string()),
                        consensus_source: Some(ConsensusResolutionSource::ElectionIncumbentKept),
                        note: None,
                        answered_at: closed_at,
                        precedent: None,
                        model: None,
                        confirmation: None,
                        apply: None,
                        act_apply: None,
                        allowed: None,
                    });
                }
                None => request.state = DecisionRequestState::Expired,
            }
            continue;
        }
        if let Some((resolution, reopened)) = folded.get(&request.id) {
            if *reopened {
                request.resolution = None;
                // A dispute has already set the stricter route; an appeal
                // or an operator reversal goes to the operator.
                if resolution.answered_by == CONSENSUS_PEER_ACTOR
                    && !dispute_withdrawn.contains(&request.id)
                {
                    if let Some(call) = request.consensus_call.as_deref_mut() {
                        call.route.to_operator = true;
                    }
                    if let Some(decision) = request.consensus_decision.as_deref_mut() {
                        decision.route.to_operator = true;
                    }
                }
            } else {
                request.state = DecisionRequestState::Answered;
                let mut resolution = resolution.clone();
                if let Some(apply) = resolution.apply.as_mut() {
                    derive_apply_state(
                        apply,
                        applied.get(&request.id),
                        resolution.answered_at,
                        now,
                    );
                }
                if let Some(acts) = resolution.act_apply.as_mut() {
                    derive_act_rows(acts, applied.get(&request.id));
                }
                request.resolution = Some(resolution);
                derive_consensus_call_state(
                    request,
                    consensus_actions.get(&request.id),
                    authority_revision,
                    mandate_ended,
                    now,
                );
                continue;
            }
        } else if request.resolution.is_some() || request.state == DecisionRequestState::Answered {
            request.state = DecisionRequestState::Answered;
            derive_consensus_call_state(
                request,
                consensus_actions.get(&request.id),
                authority_revision,
                mandate_ended,
                now,
            );
            continue;
        }
        if withdrawn.contains(request.id.as_str())
            || superseded.contains(request.id.as_str())
            || replaced.contains(&index)
            || !binding_current(request)
            || binding::task_revision_changed_since(request, history)
            || (!rides_beside(request.gate)
                && task_ids
                    .iter()
                    .skip(index + 1)
                    .flatten()
                    .any(|task_id| task_id == &request.task_id))
            || (request.gate == DecisionGate::ScriptGrant
                && script_grant_keys
                    .iter()
                    .skip(index + 1)
                    .flatten()
                    .any(|key| *key != request.binding.key()))
        {
            request.state = DecisionRequestState::Superseded;
            request.superseded_reason = supersession_reasons.get(&request.id).cloned();
        } else if now >= request.expires_at {
            request.state = DecisionRequestState::Expired;
        } else {
            request.state = DecisionRequestState::Open;
        }
        derive_consensus_call_state(
            request,
            consensus_actions.get(&request.id),
            authority_revision,
            mandate_ended,
            now,
        );
    }
    requests
}

fn fold_consensus_route(
    route: &mut ConsensusCallRoute,
    ballots: &mut BTreeMap<String, Vec<CouncilBallot>>,
    id: &str,
    reader_since: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
    election: bool,
) {
    if let Some(panel) = route.panel.as_mut() {
        panel.ballots.clear();
        panel.tally.clear();
        for ballot in ballots.remove(id).unwrap_or_default() {
            panel.record(ballot);
        }
        // An election short of a quorum keeps the incumbent instead.
        route.to_operator |= !election && (panel.split() || panel.timed_out(now));
    }
    if route.list == ConsensusList::LeaderApproval
        && route.reader.is_some()
        && now - reader_since >= chrono::Duration::hours(CONSENSUS_READER_TIMEOUT_HOURS)
    {
        route.to_operator = true;
    }
}

/// Derive the consensus-call lifecycle state (`open`, `to_operator`,
/// `approved`, `declined`, `executed`, `lapsed`, `in_doubt`) from the folded
/// decision request, its linked action-ledger row, the mandate's current
/// authority revision and liveness, and `now`.
fn derive_consensus_call_state(
    request: &mut DecisionRequest,
    action: Option<&ResidentActionRow>,
    authority_revision: u64,
    mandate_ended: bool,
    now: chrono::DateTime<chrono::Utc>,
) {
    if request.gate != DecisionGate::ConsensusCall {
        return;
    }
    let Some(call) = request.consensus_call.as_deref_mut() else {
        return;
    };
    call.approval_expires_at = None;
    call.action_key = action.map(|row| row.key.clone());
    call.lapse_reason = None;
    match request.state {
        DecisionRequestState::Open => {
            call.state = if call.route.to_operator {
                ConsensusCallState::ToOperator
            } else {
                ConsensusCallState::Open
            };
        }
        DecisionRequestState::Expired => {
            call.state = ConsensusCallState::Lapsed;
            call.lapse_reason = Some("request expired before settlement".to_string());
        }
        DecisionRequestState::Superseded => {
            call.state = ConsensusCallState::Lapsed;
            call.lapse_reason = Some(if mandate_ended {
                "requesting mandate ended".to_string()
            } else if call.bindings.authority_revision != authority_revision {
                "authority revision changed".to_string()
            } else {
                "request binding no longer holds".to_string()
            });
        }
        DecisionRequestState::Answered => {
            let Some(resolution) = request.resolution.as_ref() else {
                call.state = ConsensusCallState::Lapsed;
                call.lapse_reason = Some("missing resolution".to_string());
                return;
            };
            if resolution.answer_id == CONSENSUS_CALL_DECLINE {
                call.state = ConsensusCallState::Declined;
                return;
            }
            if resolution.answer_id != CONSENSUS_CALL_APPROVE {
                call.state = ConsensusCallState::Lapsed;
                call.lapse_reason = Some("unknown consensus answer".to_string());
                return;
            }
            let expires_at =
                resolution.answered_at + chrono::Duration::hours(CONSENSUS_CALL_APPROVAL_TTL_HOURS);
            call.approval_expires_at = Some(expires_at);
            if let Some(row) = action {
                match row.phase {
                    ResidentActionPhase::Ok | ResidentActionPhase::AlreadyDone => {
                        call.state = ConsensusCallState::Executed;
                    }
                    ResidentActionPhase::Started => {
                        call.state = ConsensusCallState::InDoubt;
                    }
                    ResidentActionPhase::Failed | ResidentActionPhase::Refused => {
                        call.state = ConsensusCallState::Lapsed;
                        call.lapse_reason =
                            Some("the approved call failed or was refused when it ran".to_string());
                    }
                }
                return;
            }
            if mandate_ended {
                call.state = ConsensusCallState::Lapsed;
                call.lapse_reason = Some("requesting mandate ended".to_string());
            } else if call.bindings.authority_revision != authority_revision {
                call.state = ConsensusCallState::Lapsed;
                call.lapse_reason = Some("authority revision changed".to_string());
            } else if now >= expires_at {
                call.state = ConsensusCallState::Lapsed;
                call.lapse_reason = Some("approval unused for 6 hours".to_string());
            } else {
                call.state = ConsensusCallState::Approved;
            }
        }
    }
}

/// Fold an act request's recorded rows into its pending ones. A row is taken
/// only for the act it was written for.
fn derive_act_rows(apply: &mut super::act::DecisionActApply, outcome: Option<&DecisionApplied>) {
    let Some(outcome) = outcome else {
        return;
    };
    for (row, recorded) in apply.rows.iter_mut().zip(&outcome.acts) {
        if row.digest == recorded.digest {
            *row = recorded.clone();
        }
    }
}

/// Fold a plugin request's apply outcome into its `apply` block: the first
/// [`DECISION_APPLIED_EVENT`] decides it, and a block still pending past the
/// tool's timeout plus [`DECISION_APPLY_UNKNOWN_GRACE_SECS`] reads `unknown`.
fn derive_apply_state(
    apply: &mut super::model::DecisionApplyRecord,
    outcome: Option<&DecisionApplied>,
    answered_at: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) {
    if let Some(outcome) = outcome {
        apply.state = outcome.outcome.into();
        apply.code = outcome.code.clone();
        apply.summary = outcome.summary.clone();
        apply.finished_at = Some(outcome.finished_at);
        return;
    }
    apply.state = DecisionApplyState::Pending;
    let timeout_ms = i64::try_from(apply.timeout_ms.unwrap_or(0)).unwrap_or(i64::MAX);
    let deadline = answered_at
        .checked_add_signed(chrono::Duration::milliseconds(timeout_ms))
        .and_then(|at| {
            at.checked_add_signed(chrono::Duration::seconds(DECISION_APPLY_UNKNOWN_GRACE_SECS))
        });
    if deadline.is_some_and(|deadline| now > deadline) {
        apply.state = DecisionApplyState::Unknown;
    }
}

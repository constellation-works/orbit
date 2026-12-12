//! Raising tagged resident decisions and moving them to stricter review.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_config::ConsensusSettings;
use orbit_types::task::{
    ConsensusResolutionSource, DECISION_ANSWERED_EVENT, DecisionBinding, DecisionGate,
    DecisionRequest, DecisionRequestState, DecisionResolution, TaskHistoryEntry,
    agent_decision_answers, normalize_agent_decision_topic,
};
use orbit_types::workflow::{
    CONSENSUS_ELECTION_TAG, CONSENSUS_PEER_ACTOR, CONSENSUS_TAG_ADDED_EVENT, ConsensusDecision,
    ConsensusList, ConsensusTagAddition, ResidentAuthority, ResidentCheckpointConsensusDecision,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::guard::refused;
use super::reader::{ConsensusReader, can_read, cycle_binding, voting_panel};
use super::{BlindSeats, ConsensusLeader};
use crate::app::task::{
    self, AgentDecisionRaise, AgentDecisionRaised, TaskRecordUpdateParams, TaskRecords,
};

const MAX_CHECKPOINT_DECISIONS: usize = 20;

const MAX_CHECKPOINT_DECISION_BYTES: usize = 8 * 1024;

impl ConsensusReader<'_> {
    pub(super) fn raise(
        &self,
        action_key: &str,
        params: AgentDecisionRaise,
        tags: Vec<String>,
    ) -> Result<AgentDecisionRaised, OrbitError> {
        let rt = self.0;
        let (mandate, cycle) = cycle_binding(action_key)?;
        if params.task_id != mandate {
            return Err(refused(
                "consensus_decision_refused",
                "raise a consensus decision on the calling cycle's mandate task",
            ));
        }
        rt.stored().ensure_coordination_task_write_permitted()?;
        let (tags, list) = classify_tags(rt.base().consensus_settings(), tags)?;
        let question = task::normalize_decision_question(&params.question)?;
        let (answers, recommended) = agent_decision_answers(&params.options)
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        let topic = params
            .topic
            .as_deref()
            .map(normalize_agent_decision_topic)
            .transpose()
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        BlindSeats(rt.host()).check_text(
            std::iter::once(("question", question))
                .chain(topic.as_deref().map(|topic| ("topic", topic)))
                .chain(answers.iter().flat_map(|answer| {
                    [
                        ("options.label", answer.label.as_str()),
                        ("options.consequence", answer.consequence.as_str()),
                    ]
                })),
        )?;
        task::with_task_write_locked(rt.stored(), mandate, || {
            let (seat, run_id) = self.live_seat(mandate, cycle)?;
            let existing = task::local_task_decision_requests(rt, mandate)?.requests;
            let mut matching = existing.iter().filter_map(|request| {
                let decision = request.consensus_decision.as_ref()?;
                (request.summary.as_deref() == Some(question)
                    && request.answers == answers
                    && request.topic == topic)
                    .then_some((request, decision))
            });
            if let Some((request, decision)) = matching
                .clone()
                .filter(|(request, _)| request.state == DecisionRequestState::Open)
                .max_by_key(|(_, decision)| decision.route.list)
            {
                if list > decision.route.list || tags.iter().any(|tag| !decision.tags.contains(tag))
                {
                    return Err(refused(
                        "consensus_decision_already_open",
                        format!(
                            "decision {} is already open; an addressed reader can add tags",
                            request.id
                        ),
                    ));
                }
                return Ok(AgentDecisionRaised {
                    request: request.clone(),
                    deduplicated: true,
                });
            }
            if list == ConsensusList::NoApproval
                && let Some((request, _)) = matching.find(|(request, decision)| {
                    request.state == DecisionRequestState::Answered
                        && decision.route.list == ConsensusList::NoApproval
                        && decision.cycle == cycle
                        && decision.tags.len() == tags.len()
                        && tags.iter().all(|tag| decision.tags.contains(tag))
                })
            {
                return Ok(AgentDecisionRaised {
                    request: request.clone(),
                    deduplicated: true,
                });
            }
            if list == ConsensusList::NoApproval
                && super::due::checkpoints(mandate, &task::get_task_comments(rt.stored(), mandate)?)
                    .iter()
                    .any(|checkpoint| checkpoint.cycle == cycle)
            {
                return Err(refused(
                    "resident_checkpoint_exists",
                    "record decisions before writing the cycle checkpoint",
                ));
            }

            let now = Utc::now();
            let route = self.route(
                list,
                "decision tags".into(),
                Some(seat.clone()),
                &run_id,
                now,
            )?;
            let revision =
                ResidentAuthority::from_history(&task::get_task_history(rt.stored(), mandate)?)
                    .map_err(|error| {
                        OrbitError::Execution(format!("invalid resident authority record: {error}"))
                    })?
                    .revision;
            let mut request = DecisionRequest::new(
                mandate.to_string(),
                DecisionGate::ConsensusDecision,
                answers,
                DecisionBinding::ResidentAuthority { revision },
                DecisionGate::ConsensusDecision.as_str().into(),
                now,
            )
            .with_summary(question.to_string(), Some(recommended.clone()))
            .with_topic_and_filer(topic, seat.clone())
            .with_category(&rt.base().workspace_id()?);
            request.consensus_decision = Some(Box::new(ConsensusDecision {
                tags,
                cycle: cycle.to_string(),
                route,
                verdicts: Vec::new(),
                disputes: Vec::new(),
                election: None,
            }));
            let mut entries = vec![request.history_entry(&seat)];
            if list == ConsensusList::NoApproval {
                let resolution = DecisionResolution {
                    actor: None,
                    request_id: request.id.clone(),
                    answer_id: recommended,
                    answered_by: CONSENSUS_PEER_ACTOR.into(),
                    provenance: Some(format!("seat {seat}")),
                    consensus_source: Some(ConsensusResolutionSource::Seat { seat: seat.clone() }),
                    note: None,
                    answered_at: now,
                    precedent: None,
                    model: None,
                    confirmation: None,
                    apply: None,
                    act_apply: None,
                    allowed: None,
                };
                entries.push(
                    TaskHistoryEntry::new(now, CONSENSUS_PEER_ACTOR, DECISION_ANSWERED_EVENT)
                        .with_operation_id(Some(request.id.clone()))
                        .with_note(Some(json!(resolution).to_string())),
                );
                request.state = DecisionRequestState::Answered;
                request.resolution = Some(resolution);
                let decisions: Vec<_> = checkpoint_decisions(&existing, cycle)
                    .chain(checkpoint_decisions(std::slice::from_ref(&request), cycle))
                    .collect();
                let encoded = serde_json::to_vec(&decisions).map_err(|error| {
                    OrbitError::Execution(format!("encode checkpoint decisions: {error}"))
                })?;
                if decisions.len() > MAX_CHECKPOINT_DECISIONS
                    || encoded.len() > MAX_CHECKPOINT_DECISION_BYTES
                {
                    return Err(refused(
                        "consensus_decision_limit",
                        format!(
                            "a cycle can record at most {MAX_CHECKPOINT_DECISIONS} no-approval decisions and {MAX_CHECKPOINT_DECISION_BYTES} encoded bytes"
                        ),
                    ));
                }
            }
            rt.stored().stores().task_records().update(
                mandate,
                TaskRecordUpdateParams {
                    actor: seat,
                    append_history: entries,
                    ..Default::default()
                },
            )?;
            Ok(AgentDecisionRaised {
                request,
                deduplicated: false,
            })
        })
    }

    pub(super) fn add_tag(
        &self,
        owner: &ConsensusReader<'_>,
        request: &DecisionRequest,
        caller: (&str, &str),
        tag: &str,
        input: &Value,
    ) -> Result<(), OrbitError> {
        let (seat, mandate) = caller;
        let decision = request.consensus_decision.as_ref().ok_or_else(|| {
            refused(
                "consensus_tag_refused",
                "tags apply to consensus_decision requests",
            )
        })?;
        if input["answer"] != "add_tag" || input.get("checked").is_some() {
            return Err(refused(
                "consensus_tag_refused",
                "add a tag with answer=add_tag before answering",
            ));
        }
        // An election keeps the quorum route it was called on: no tag moves it.
        if request.consensus_election().is_some() {
            return Err(refused(
                "consensus_tag_refused",
                "an election takes no tags: its quorum route is fixed",
            ));
        }
        let (mut tags, list) =
            classify_tags(owner.0.base().consensus_settings(), vec![tag.to_string()])?;
        let tag = tags
            .pop()
            .ok_or_else(|| refused("consensus_tag_refused", "a tag is required"))?;
        let record = || {
            if decision.tags.contains(&tag) {
                return Ok(());
            }
            let route = if list > decision.route.list {
                let mut route = owner.route_for_reader(
                    list,
                    tag.clone(),
                    decision.route.reader.clone(),
                    Utc::now(),
                )?;
                if let Some(panel) = &decision.route.panel {
                    let mut panel = panel.clone();
                    panel.ballots.clear();
                    panel.tally.clear();
                    route.panel = Some(panel);
                }
                Some(route)
            } else {
                None
            };
            let addition = ConsensusTagAddition {
                request_id: request.id.clone(),
                tag,
                reader: seat.to_string(),
                route,
            };
            let entry =
                TaskHistoryEntry::new(Utc::now(), CONSENSUS_PEER_ACTOR, CONSENSUS_TAG_ADDED_EVENT)
                    .with_operation_id(Some(request.id.clone()))
                    .with_note(Some(json!(addition).to_string()));
            owner.record_reader_history(&request.task_id, vec![entry])
        };

        let wrong_seat = || {
            refused(
                "consensus_tag_refused",
                "only a reader of an open decision can add a tag",
            )
        };
        if let Some(panel) = voting_panel(request, Utc::now()) {
            return if panel.seats.iter().any(|voter| voter == seat) {
                record()
            } else {
                Err(wrong_seat())
            };
        }
        let leader = ConsensusLeader(self.0);
        leader.with_term(|| {
            let now = Utc::now();
            let lease = leader
                .live(now)?
                .filter(|lease| input["term"].as_u64() == Some(lease.term))
                .ok_or_else(wrong_seat)?;
            if (lease.seat == seat && lease.mandate != mandate)
                || !can_read(request, &lease, seat, now)
            {
                return Err(wrong_seat());
            }
            record()
        })
    }

    /// Core-owned no-approval decisions belong to the cycle that raised them.
    pub(super) fn decisions_for_checkpoint(
        &self,
        task_id: &str,
        cycle: &str,
    ) -> Result<Vec<ResidentCheckpointConsensusDecision>, OrbitError> {
        let requests = task::local_task_decision_requests(self.0, task_id)?.requests;
        Ok(checkpoint_decisions(&requests, cycle).collect())
    }
}

fn classify_tags(
    settings: &ConsensusSettings,
    tags: Vec<String>,
) -> Result<(Vec<String>, ConsensusList), OrbitError> {
    let configured = settings.decisions();
    let tags: BTreeSet<_> = tags
        .into_iter()
        .map(|tag| tag.trim().to_ascii_lowercase())
        .collect();
    if tags.contains(CONSENSUS_ELECTION_TAG) {
        return Err(refused(
            "consensus_tag_unknown",
            "the election tag is built in: call an election with answer=elect on a disputed request",
        ));
    }
    let mut strictest = None;
    for tag in &tags {
        let list = configured.get(tag).copied().ok_or_else(|| {
            let known = configured
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            refused(
                "consensus_tag_unknown",
                format!(
                    "unknown decision tag `{tag}`. Known tags: {}",
                    if known.is_empty() { "(none)" } else { &known }
                ),
            )
        })?;
        strictest = Some(strictest.map_or(list, |current: ConsensusList| current.max(list)));
    }
    Ok((
        tags.into_iter().collect(),
        strictest.unwrap_or(ConsensusList::LeaderApproval),
    ))
}

fn checkpoint_decisions<'a>(
    requests: &'a [DecisionRequest],
    cycle: &'a str,
) -> impl Iterator<Item = ResidentCheckpointConsensusDecision> + 'a {
    requests.iter().filter_map(move |request| {
        let decision = request.consensus_decision.as_ref().filter(|decision| {
            decision.cycle == cycle && decision.route.list == ConsensusList::NoApproval
        })?;
        let answer = request.answer(&request.resolution.as_ref()?.answer_id)?;
        Some(ResidentCheckpointConsensusDecision {
            id: request.id.clone(),
            summary: request.summary.clone()?,
            tags: decision.tags.clone(),
            answer: answer.label.clone(),
            class: answer.risk_tier,
        })
    })
}

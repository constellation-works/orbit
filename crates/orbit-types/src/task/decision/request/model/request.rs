//! The request record, its builders, queries and history entry.

use serde::{Deserialize, Serialize};

use super::apply::{DecisionApplyRecord, PluginApply};
use super::constant::{
    DECISION_REQUESTED_EVENT, DECISION_SUPERSEDED_EVENT, DECISION_SUPERSESSION_REASON_EVENT,
    DEFAULT_DECISION_REQUEST_TTL_HOURS,
};
use super::resolution::{DecisionRequestState, DecisionResolution, DecisionSupersessionReason};
use crate::task::TaskHistoryEntry;
use crate::task::decision::request::act::{self, ActCouncil};
use crate::task::decision::request::binding::DecisionBinding;
use crate::task::decision::request::gates::{
    DecisionGate, MODEL_ANSWER_CONFIRM, MODEL_ANSWER_VETO,
};
#[cfg(doc)]
use crate::task::decision::request::history;
use crate::task::decision::request::mark::DecisionMarks;
use crate::task::decision::request::options::{DecisionAction, DecisionAnswer, DecisionRiskTier};
use crate::workflow::activity_job::ScriptGrantRequest;
use crate::workflow::{
    ConsensusCallRequest, ConsensusCallRoute, ConsensusDecision, ConsensusDispute,
    ConsensusElection, ConsensusList, ConsensusVerdict, ResidentGrantRequest,
};

/// A request for a human decision on held work, stored as a
/// `decision_requested` task-history entry whose note carries this record
/// as JSON (the design names the entry's `operation_id` as the request
/// id; the task store does not retain that field on appended entries, so
/// the note record is authoritative). No new store: supersession and
/// expiry are derived on read, so they need no write.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Box<crate::identity::RecordActor>>,
    /// Opaque request id (`dr-<random>`); the token binds to it.
    pub id: String,
    /// The held task.
    pub task_id: String,
    /// The gate the request waits on.
    pub gate: DecisionGate,
    /// Allowed answers, in the order surfaces present them.
    pub answers: Vec<DecisionAnswer>,
    /// Most severe answer risk, or unknown for a legacy request.
    #[serde(default)]
    pub risk_tier: DecisionRiskTier,
    /// Category fixed when raised; absent on legacy requests.
    #[serde(default)]
    pub category: Option<String>,
    /// One or two plain-language sentences naming the decision needed,
    /// readable without opening the code. Absent on older requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Id of the answer the raiser recommends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<String>,
    /// The act that unblocks the task, when no option can, in words a person
    /// without a shell can follow: the request then carries one "Done —
    /// requeue" answer, or only a `dismiss` answer when a requeue cannot
    /// apply (a run held on a forge observation, which the action resumes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_action: Option<String>,
    /// The exact finding and route behind `summary` and `human_action`, with
    /// run ids, internal checks and commands, for an operator at a shell.
    /// Surfaces keep it behind the request's details.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_detail: Option<String>,
    /// The authority needed for the act named by final recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act: Option<crate::workflow::FinalRecoveryAct>,
    /// Recent conditions and reasons carried by an exhausted recovery wait.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wait_history: Vec<String>,
    /// Structured topic (or corpus rule id) an agent-raised request carries,
    /// so a later reader matches it by exact value, never by wording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Writer label of the agent that raised an agent-raised request; the
    /// per-filer cap counts open requests by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filer: Option<String>,
    /// MCP session id of the caller that raised the request, when raised over
    /// an MCP session; the per-session cap counts open requests by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filer_session: Option<String>,
    /// Stale-guard binding the request was raised against.
    pub binding: DecisionBinding,
    /// Mechanism that raised it (`block_triage`, `task_pilot`, `digest`,
    /// `agent_request`).
    pub raised_by: String,
    /// When it was raised.
    pub raised_at: chrono::DateTime<chrono::Utc>,
    /// `raised_at + request_ttl_hours`; the token expires with it.
    pub expires_at: chrono::DateTime<chrono::Utc>,
    /// Stored state; effective state is derived by
    /// [`decision_requests_from_history`](history::decision_requests_from_history).
    pub state: DecisionRequestState,
    /// Why Orbit superseded the request, when recorded in history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_reason: Option<String>,
    /// Recorded when the request is answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<DecisionResolution>,
    /// The exact addition a [`DecisionGate::ResidentAuthority`] request asks
    /// for, with the relayed quote verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resident_grant: Option<ResidentGrantRequest>,
    /// The script, digest, capability set and diff a
    /// [`DecisionGate::ScriptGrant`] request asks consent for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_grant: Option<ScriptGrantRequest>,
    /// Apply tool and pinned input for a plugin request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_apply: Option<Box<PluginApply>>,
    /// The held resident call, justification, undo text, bindings and route
    /// for a [`DecisionGate::ConsensusCall`] request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus_call: Option<Box<ConsensusCallRequest>>,
    /// Tags and peer routing for a resident decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus_decision: Option<Box<ConsensusDecision>>,
    /// Seats directly addressed by this request, independent of its gate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addressed_seats: Vec<String>,
    /// The council seated on a [`DecisionGate::ActRequest`], with its
    /// ballots and state. Derived: folded from history, never stored on
    /// the raise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act_council: Option<Box<ActCouncil>>,
    /// Undo marks and the recommendation's source. Worked out at each read;
    /// a stored request neither writes nor supplies them.
    #[serde(skip)]
    pub marks: DecisionMarks,
}

impl DecisionRequest {
    /// A new open request with a generated id, expiring after the
    /// default TTL ([`DEFAULT_DECISION_REQUEST_TTL_HOURS`]).
    pub fn new(
        task_id: String,
        gate: DecisionGate,
        mut answers: Vec<DecisionAnswer>,
        binding: DecisionBinding,
        raised_by: String,
        raised_at: chrono::DateTime<chrono::Utc>,
    ) -> Self {
        let id = Self::new_id(&task_id, &binding, raised_at);
        for answer in &mut answers {
            answer.risk_tier = match gate {
                DecisionGate::ReviewApproval => DecisionRiskTier::Irreversible,
                DecisionGate::ProposedApproval | DecisionGate::PilotAdmission => {
                    DecisionRiskTier::Authority
                }
                DecisionGate::BlockTriage => match answer
                    .option
                    .as_ref()
                    .and_then(|option| option.action.as_ref())
                {
                    Some(DecisionAction::Reject | DecisionAction::Land) => {
                        DecisionRiskTier::Irreversible
                    }
                    Some(_) => DecisionRiskTier::Reversible,
                    None if answer.id == "dismiss" => DecisionRiskTier::Routine,
                    None if answer
                        .option
                        .as_ref()
                        .is_some_and(|option| option.rewrite.is_some()) =>
                    {
                        DecisionRiskTier::Reversible
                    }
                    None => DecisionRiskTier::Unknown,
                },
                DecisionGate::AgentRequest | DecisionGate::ConsensusDecision => answer.risk_tier,
                // A call made on approval is the operator's authority,
                // whatever the raiser declared.
                DecisionGate::ActRequest if !answer.acts.is_empty() => DecisionRiskTier::Authority,
                DecisionGate::ActRequest => answer.risk_tier,
                DecisionGate::ModelAnswerReview => match answer.id.as_str() {
                    MODEL_ANSWER_CONFIRM => DecisionRiskTier::Routine,
                    MODEL_ANSWER_VETO => DecisionRiskTier::Reversible,
                    _ => DecisionRiskTier::Unknown,
                },
                // Either answer is the human's call on authority.
                DecisionGate::ResidentAuthority
                | DecisionGate::ScriptGrant
                | DecisionGate::PluginRequest
                | DecisionGate::ConsensusCall => DecisionRiskTier::Authority,
            };
        }
        let risk_tier = if matches!(gate, DecisionGate::PluginRequest | DecisionGate::ActRequest) {
            DecisionRiskTier::Authority
        } else {
            answers
                .iter()
                .map(|answer| answer.risk_tier)
                .max()
                .unwrap_or_default()
        };
        Self {
            actor: None,
            id,
            task_id,
            gate,
            answers,
            risk_tier,
            category: None,
            summary: None,
            recommended: None,
            human_action: None,
            operator_detail: None,
            act: None,
            wait_history: Vec::new(),
            topic: None,
            filer: None,
            filer_session: None,
            binding,
            raised_by,
            raised_at,
            expires_at: raised_at + chrono::Duration::hours(DEFAULT_DECISION_REQUEST_TTL_HOURS),
            state: DecisionRequestState::Open,
            superseded_reason: None,
            resolution: None,
            resident_grant: None,
            script_grant: None,
            plugin_apply: None,
            consensus_call: None,
            consensus_decision: None,
            addressed_seats: Vec::new(),
            act_council: None,
            marks: Default::default(),
        }
    }

    /// Read the request one history entry carries, or `None` when the
    /// entry is not a readable raise of one. The request id lives in the
    /// note record: appended history entries do not retain their
    /// `operation_id` through the task store, so a present one is only
    /// checked, never required.
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        if entry.event != DECISION_REQUESTED_EVENT {
            return None;
        }
        let note = entry.note.as_deref()?;
        let mut request: Self = serde_json::from_str(note).ok()?;
        request.actor.clone_from(&entry.actor);
        if let Some(operation_id) = entry.operation_id.as_deref()
            && operation_id != request.id
        {
            return None;
        }
        Some(request)
    }

    /// Deterministic request id for one raise, from the task, binding and
    /// raise time, so a retried raise of the same hold reuses its id.
    pub fn new_id(
        task_id: &str,
        binding: &DecisionBinding,
        raised_at: chrono::DateTime<chrono::Utc>,
    ) -> String {
        let seed = format!(
            "{task_id}|{}|{}",
            binding.key(),
            raised_at.timestamp_nanos_opt().unwrap_or_default()
        );
        format!(
            "dr-{}",
            crate::identity::sha256_hex(seed.as_bytes())
                .chars()
                .take(16)
                .collect::<String>()
        )
    }

    /// Attach the pinned metadata for a plugin request.
    pub fn with_plugin_apply(mut self, apply: PluginApply) -> Self {
        self.plugin_apply = Some(Box::new(apply));
        self
    }

    /// Attach the script, digest, capabilities and diff a script grant
    /// request asks consent for.
    pub fn with_script_grant(mut self, grant: ScriptGrantRequest) -> Self {
        self.script_grant = Some(grant);
        self
    }

    /// Attach the exact addition a resident grant request asks for.
    pub fn with_resident_grant(mut self, grant: ResidentGrantRequest) -> Self {
        self.resident_grant = Some(grant);
        self
    }

    /// Fix the category at raise time for this workspace.
    pub fn with_category(mut self, workspace: &str) -> Self {
        let kind = if self.gate == DecisionGate::AgentRequest {
            let file = self
                .topic
                .as_deref()
                .map(|topic| topic.split('/').next().unwrap_or(topic))
                .unwrap_or("untopiced");
            format!("agent_request/{file}")
        } else {
            self.gate.as_str().to_string()
        };
        self.category = Some(format!("{workspace}/{kind}"));
        self
    }

    /// This request with the short summary and the recommended answer id.
    pub fn with_summary(mut self, summary: String, recommended: Option<String>) -> Self {
        self.summary = Some(summary);
        self.recommended = recommended;
        self
    }

    /// This request carrying the structured `topic` and the `filer` that raised it.
    pub fn with_topic_and_filer(mut self, topic: Option<String>, filer: String) -> Self {
        self.topic = topic;
        self.filer = Some(filer);
        self
    }

    /// Record the MCP session id of the caller that raised this request.
    pub fn with_filer_session(mut self, session: Option<String>) -> Self {
        self.filer_session = session;
        self
    }

    /// This request carrying the exact action only a human outside Orbit can take.
    pub fn with_human_action(mut self, human_action: String) -> Self {
        self.human_action = Some(human_action);
        self
    }

    /// This request carrying the technical text its plain words stand for.
    pub fn with_operator_detail(mut self, operator_detail: String) -> Self {
        self.operator_detail = Some(operator_detail);
        self
    }

    /// Build the history entries for the withdrawal and its reason.
    pub fn supersession_events(
        &self,
        at: chrono::DateTime<chrono::Utc>,
        by: &str,
        reason: String,
    ) -> [TaskHistoryEntry; 2] {
        let reason = serde_json::json!(DecisionSupersessionReason {
            request_id: self.id.clone(),
            reason,
        });
        [
            TaskHistoryEntry::new(at, by, DECISION_SUPERSEDED_EVENT)
                .with_note(Some(self.id.clone()))
                .with_operation_id(Some(self.id.clone())),
            TaskHistoryEntry::new(at, by, DECISION_SUPERSESSION_REASON_EVENT)
                .with_note(Some(reason.to_string())),
        ]
    }

    /// Whether this open request belongs in the operator's queue.
    pub fn awaits_operator(&self) -> bool {
        self.state == DecisionRequestState::Open
            && self.consensus_route().map_or_else(
                || self.addressed_seats.is_empty(),
                |route| route.to_operator,
            )
    }

    /// Peer routing shared by held calls and tagged decisions.
    pub fn consensus_route(&self) -> Option<&ConsensusCallRoute> {
        if let Some(call) = &self.consensus_call {
            return Some(&call.route);
        }
        self.consensus_decision
            .as_ref()
            .map(|decision| &decision.route)
    }

    /// Leader verdicts, including shadow verdicts.
    pub fn consensus_verdicts(&self) -> &[ConsensusVerdict] {
        if let Some(call) = &self.consensus_call {
            return &call.verdicts;
        }
        self.consensus_decision
            .as_ref()
            .map_or(&[], |decision| &decision.verdicts)
    }

    /// Disputes of this request's peer settlements, oldest first.
    pub fn consensus_disputes(&self) -> &[ConsensusDispute] {
        if let Some(call) = &self.consensus_call {
            return &call.disputes;
        }
        self.consensus_decision
            .as_ref()
            .map_or(&[], |decision| &decision.disputes)
    }

    /// When the leader's review window opened: the latest dispute that moved
    /// the request onto the leader list, else when it was raised.
    pub fn reader_window_start(&self) -> chrono::DateTime<chrono::Utc> {
        reader_window_start(self.raised_at, self.consensus_disputes())
    }

    /// The election this request holds, if it is one.
    pub fn consensus_election(&self) -> Option<&ConsensusElection> {
        self.consensus_decision.as_ref()?.election.as_ref()
    }

    /// The answer `answer_id` names, if this request allows it.
    pub fn answer(&self, answer_id: &str) -> Option<&DecisionAnswer> {
        self.answers.iter().find(|answer| answer.id == answer_id)
    }

    /// The history entry that raises this request, written by `by`.
    pub fn history_entry(&self, by: &str) -> TaskHistoryEntry {
        TaskHistoryEntry::new(self.raised_at, by, DECISION_REQUESTED_EVENT)
            .with_note(serde_json::to_string(self).ok())
            .with_operation_id(Some(self.id.clone()))
    }

    /// The apply step of an answered plugin request, as last derived.
    pub fn apply(&self) -> Option<&DecisionApplyRecord> {
        self.resolution.as_ref()?.apply.as_ref()
    }

    /// Whether an answered act request still has a row awaiting its outcome.
    /// Such a row reads `unknown` once its writer or script run is gone, with
    /// no bundle write, so a stored read of it cannot stand in for a fresh one.
    pub fn has_pending_act(&self) -> bool {
        self.resolution
            .as_ref()
            .and_then(|resolution| resolution.act_apply.as_ref())
            .is_some_and(act::DecisionActApply::is_pending)
    }

    /// Whether a pre-approved line settled this act request with no press
    /// and its run failed or ended with no outcome: the operator learns of
    /// it only from attention.
    pub fn allowed_run_failed(&self) -> bool {
        self.resolution.as_ref().is_some_and(|resolution| {
            resolution.answered_by == act::ACT_ALLOW_ACTOR
                && resolution.act_apply.as_ref().is_some_and(|apply| {
                    apply.rows.iter().any(|row| {
                        matches!(
                            row.state,
                            act::DecisionActState::Failed | act::DecisionActState::Unknown
                        )
                    })
                })
        })
    }

    /// Whether `answer_id` is one of this request's allowed answers.
    pub fn allows(&self, answer_id: &str) -> bool {
        self.answers.iter().any(|answer| answer.id == answer_id)
    }
}

/// The start of a leader review window: the latest dispute that moved a
/// request onto the leader list, else `raised_at`.
pub(in crate::task::decision::request) fn reader_window_start(
    raised_at: chrono::DateTime<chrono::Utc>,
    disputes: &[ConsensusDispute],
) -> chrono::DateTime<chrono::Utc> {
    disputes
        .iter()
        .filter(|dispute| {
            dispute
                .route
                .as_ref()
                .is_some_and(|route| route.list == ConsensusList::LeaderApproval)
        })
        .map(|dispute| dispute.at)
        .max()
        .map_or(raised_at, |at| at.max(raised_at))
}

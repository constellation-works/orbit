//! What a reader is told about a request's answers: whether each can be
//! undone, and where the recommendation comes from.
//!
//! Both are worked out when a request is read and are never stored, so a
//! stored request cannot claim them. Who may answer a request reads
//! neither: that rule keeps `risk_tier` and `recommended`.

use serde::Serialize;
use std::collections::BTreeMap;

use super::act::DecisionAct;
use super::gates::{DecisionGate, RESIDENT_AUTHORITY_GRANT, SCRIPT_GRANT_GRANT};
use super::model::DecisionRequest;
use super::options::{DecisionAction, DecisionAnswer, DecisionRiskTier};

/// Writer label of the owner landing pass, which raises the decision of a
/// stopped landing.
pub const OWNER_LANDING_FILER: &str = "owner-landing";

/// Writer label of admission, which asks who repairs a shared base failure.
pub const ADMISSION_FILER: &str = "orbit-admission";

const STOP_THE_RUN: &str = "Until a run starts you can take it back; after that you can stop \
    the run, but what it used is spent.";

/// Whether an answer can be taken back.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionUndoState {
    /// The normal path takes it back.
    Yes,
    /// Nothing but a forced change takes it back, or work is lost.
    No,
    /// Nobody said, and Orbit cannot know. A reader treats it as final.
    NotStated,
}

/// Whether one answer can be undone, with one sentence that says how.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DecisionUndo {
    /// The mark.
    pub state: DecisionUndoState,
    /// One plain sentence behind the mark.
    pub sentence: String,
}

impl DecisionUndo {
    fn new(state: DecisionUndoState, sentence: &str) -> Self {
        Self {
            state,
            sentence: sentence.to_string(),
        }
    }

    fn yes(sentence: &str) -> Self {
        Self::new(DecisionUndoState::Yes, sentence)
    }

    fn no(sentence: &str) -> Self {
        Self::new(DecisionUndoState::No, sentence)
    }

    fn not_stated(sentence: &str) -> Self {
        Self::new(DecisionUndoState::NotStated, sentence)
    }
}

/// Where a recommendation comes from. Only [`Self::OrbitChecked`] may be
/// shown as recommended.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionRecommendationSource {
    /// Orbit recommends the answer and has just checked that it holds.
    OrbitChecked,
    /// The opinion of the agent that wrote the request.
    AgentOpinion,
    /// Orbit wrote the recommendation and could not check it now.
    NotChecked,
}

/// The recommended answer with its source.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DecisionRecommendation {
    /// Id of the recommended answer.
    pub answer: String,
    /// Where the recommendation comes from.
    pub source: DecisionRecommendationSource,
    /// One plain sentence: what was checked, or why it was not.
    pub reason: String,
    /// When Orbit checked it; only on a checked recommendation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// The values worked out for one read of a request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DecisionMarks {
    /// The undo mark by answer id.
    pub undo: BTreeMap<String, DecisionUndo>,
    /// The recommendation, when the request still has one.
    pub recommendation: Option<DecisionRecommendation>,
}

impl DecisionRequest {
    /// Whether `answer` can be undone. `loses_change` matters only for an
    /// answer that can give up a finished change; when it was not read, such
    /// an answer is not stated.
    pub fn undo_of(&self, answer: &DecisionAnswer, loses_change: Option<bool>) -> DecisionUndo {
        // Recorded before requests carried a category and risk tiers.
        if self.category.is_none() && answer.risk_tier == DecisionRiskTier::Unknown {
            return DecisionUndo::not_stated("This request does not say whether it can be undone.");
        }
        match self.gate {
            DecisionGate::BlockTriage => triage_undo(answer, loses_change),
            DecisionGate::ProposedApproval => match answer.option.as_ref() {
                Some(option) => proposal_option_undo(option.action.as_ref()),
                None if answer.id == "approve" => DecisionUndo::yes(STOP_THE_RUN),
                None => rejected(),
            },
            DecisionGate::PilotAdmission => DecisionUndo::yes(STOP_THE_RUN),
            DecisionGate::ReviewApproval if answer.id == "approve" => {
                DecisionUndo::no("A finished task cannot be reopened.")
            }
            DecisionGate::ReviewApproval => DecisionUndo::no(
                "Its pull request is closed; the task can go back to the backlog, but starts over.",
            ),
            DecisionGate::ResidentAuthority if answer.id == RESIDENT_AUTHORITY_GRANT => {
                DecisionUndo::yes("You can take the right back; what was done with it stays.")
            }
            DecisionGate::ScriptGrant if answer.id == SCRIPT_GRANT_GRANT => {
                DecisionUndo::yes("You can revoke the grant; what the script did stays.")
            }
            DecisionGate::ResidentAuthority | DecisionGate::ScriptGrant => {
                DecisionUndo::yes("Nothing changes, and it can be asked again.")
            }
            DecisionGate::PluginRequest => {
                DecisionUndo::not_stated("The plugin does not say whether this can be undone.")
            }
            DecisionGate::AgentRequest | DecisionGate::ActRequest if !answer.acts.is_empty() => {
                acts_undo(&answer.acts)
            }
            DecisionGate::AgentRequest | DecisionGate::ActRequest => self.choice_undo(answer),
            DecisionGate::ModelAnswerReview
            | DecisionGate::ConsensusCall
            | DecisionGate::ConsensusDecision => {
                DecisionUndo::not_stated("Orbit no longer takes an answer to this request.")
            }
        }
    }

    /// The undo mark of an answer that makes no call: Orbit records the
    /// choice, and whoever asked acts on it.
    fn choice_undo(&self, answer: &DecisionAnswer) -> DecisionUndo {
        match answer.risk_tier {
            DecisionRiskTier::Routine | DecisionRiskTier::Reversible => {
                DecisionUndo::yes("Whoever asked says this can be undone.")
            }
            DecisionRiskTier::Irreversible => {
                DecisionUndo::no("Whoever asked says this cannot be undone.")
            }
            DecisionRiskTier::Unknown
                if matches!(
                    self.filer.as_deref(),
                    Some(OWNER_LANDING_FILER | ADMISSION_FILER)
                ) =>
            {
                DecisionUndo::yes("Orbit only records your choice and changes nothing by itself.")
            }
            DecisionRiskTier::Authority | DecisionRiskTier::Spend | DecisionRiskTier::Unknown => {
                DecisionUndo::not_stated("The agent does not say whether this can be undone.")
            }
        }
    }

    /// Record the undo mark of `answer_id`. `loses_change` says whether the
    /// answer gives up the task's finished change, when that was read.
    pub fn mark_undo(&mut self, answer_id: &str, loses_change: Option<bool>) {
        if let Some(answer) = self.answer(answer_id) {
            let undo = self.undo_of(answer, loses_change);
            self.marks.undo.insert(answer_id.to_string(), undo);
        }
    }
}

fn rejected() -> DecisionUndo {
    DecisionUndo::yes("A rejected task can go back to the backlog.")
}

fn archived() -> DecisionUndo {
    DecisionUndo::no("Only a forced change brings an archived task back.")
}

fn proposal_option_undo(action: Option<&DecisionAction>) -> DecisionUndo {
    match action {
        None => DecisionUndo::yes("You can change the text again."),
        Some(
            DecisionAction::Requeue | DecisionAction::RePilot | DecisionAction::ChangeCrew { .. },
        ) => DecisionUndo::yes(STOP_THE_RUN),
        Some(DecisionAction::Split { .. }) => split(),
        Some(DecisionAction::Reject) => rejected(),
        Some(DecisionAction::Archive) => archived(),
        Some(DecisionAction::Land) => landed(),
    }
}

fn split() -> DecisionUndo {
    DecisionUndo::yes("You can reject the new task and change this one's text back.")
}

fn landed() -> DecisionUndo {
    DecisionUndo::no("A merge cannot be undone.")
}

fn triage_undo(answer: &DecisionAnswer, loses_change: Option<bool>) -> DecisionUndo {
    let Some(option) = answer.option.as_ref() else {
        return if answer.id == "dismiss" {
            DecisionUndo::yes("Nothing changes, and you can start the task later.")
        } else {
            DecisionUndo::not_stated("This request does not say what this answer changes.")
        };
    };
    match option.action.as_ref() {
        Some(DecisionAction::Archive) => return archived(),
        Some(DecisionAction::Land) => return landed(),
        _ => {}
    }
    let rejects = option.action == Some(DecisionAction::Reject);
    if rejects || option.rewrite.is_some() {
        match loses_change {
            None => {
                return DecisionUndo::not_stated(
                    "Orbit could not check whether this gives up the finished change.",
                );
            }
            Some(true) => return DecisionUndo::no("The finished change of this task is given up."),
            Some(false) => {}
        }
    }
    match option.action.as_ref() {
        Some(DecisionAction::Reject) => rejected(),
        Some(DecisionAction::Split { .. }) => split(),
        _ => DecisionUndo::yes(STOP_THE_RUN),
    }
}

/// The mark of an answer whose calls Orbit makes: one that cannot be undone
/// makes the answer final, and one Orbit does not know leaves it unstated.
fn acts_undo(acts: &[DecisionAct]) -> DecisionUndo {
    let states: Vec<_> = acts.iter().map(act_undo).collect();
    if states.contains(&DecisionUndoState::No) {
        DecisionUndo::no("It gives up finished work or deletes something.")
    } else if states.contains(&DecisionUndoState::NotStated) {
        DecisionUndo::not_stated("The agent does not say whether this can be undone.")
    } else {
        DecisionUndo::yes("You can stop the run it starts; what the run used is spent.")
    }
}

/// What Orbit knows of one call. A tool named here by another spelling, and
/// every script and command line, stays unstated.
fn act_undo(act: &DecisionAct) -> DecisionUndoState {
    let DecisionAct::Orbit(act) = act else {
        return DecisionUndoState::NotStated;
    };
    let field = |name: &str| act.input.get(name);
    if field("discard_candidate").is_some_and(|value| value.as_bool() != Some(false))
        || act.tool == "orbit.task.delete"
    {
        return DecisionUndoState::No;
    }
    let action = field("action").and_then(serde_json::Value::as_str);
    if act.tool == "orbit.task.recover" && action == Some("resume_delivery") {
        return DecisionUndoState::Yes;
    }
    DecisionUndoState::NotStated
}

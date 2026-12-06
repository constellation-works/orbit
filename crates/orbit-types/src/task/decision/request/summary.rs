//! The compact history row and searchable text a decision listing serves
//! for one request, derived from the record and never authority.

use serde::{Deserialize, Serialize};

use super::gates::DecisionGate;
use super::model::{DecisionRequest, DecisionRequestState};
use super::options::DecisionRiskTier;

/// The chosen answer a summary row names.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionSummaryAnswer {
    /// The chosen answer id.
    pub id: String,
    /// Its label, or the id when the request no longer offers it.
    pub label: String,
}

/// One request as a history listing shows it: what was asked and what was
/// answered, with no option list, consequence, binding or note.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionSummaryRow {
    /// Request id.
    pub id: String,
    /// The held task.
    pub task_id: String,
    /// The gate the request waits on.
    pub gate: DecisionGate,
    /// Effective state.
    pub state: DecisionRequestState,
    /// The question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Structured topic of an agent-raised request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Writer label of the agent that raised it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filer: Option<String>,
    /// Most severe answer risk.
    pub risk_tier: DecisionRiskTier,
    /// When it was raised.
    pub raised_at: chrono::DateTime<chrono::Utc>,
    /// Mechanism that raised it.
    pub raised_by: String,
    /// The recommended answer id, when one was marked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<String>,
    /// The chosen answer, on an answered request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<DecisionSummaryAnswer>,
    /// Who answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<String>,
    /// The channel the answer arrived through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
    /// When the answer was applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Whether the resolution carries note text.
    pub has_note: bool,
    /// The chosen answer differs from a marked recommendation.
    pub off_recommendation: bool,
}

impl DecisionSummaryRow {
    /// The row for one request.
    pub fn of(request: &DecisionRequest) -> Self {
        let answered = (request.state == DecisionRequestState::Answered)
            .then_some(request.resolution.as_ref())
            .flatten();
        let answer = answered.map(|resolution| DecisionSummaryAnswer {
            id: resolution.answer_id.clone(),
            label: request
                .answers
                .iter()
                .find(|answer| answer.id == resolution.answer_id)
                .map_or_else(
                    || resolution.answer_id.clone(),
                    |answer| answer.label.clone(),
                ),
        });
        let off_recommendation = matches!(
            (&request.recommended, &answer),
            (Some(recommended), Some(answer)) if *recommended != answer.id
        );
        Self {
            id: request.id.clone(),
            task_id: request.task_id.clone(),
            gate: request.gate,
            state: request.state,
            summary: request.summary.clone(),
            topic: request.topic.clone(),
            filer: request.filer.clone(),
            risk_tier: request.risk_tier,
            raised_at: request.raised_at,
            raised_by: request.raised_by.clone(),
            recommended: request.recommended.clone(),
            answer,
            answered_by: answered.map(|resolution| resolution.answered_by.clone()),
            provenance: answered.and_then(|resolution| resolution.provenance.clone()),
            answered_at: answered.map(|resolution| resolution.answered_at),
            has_note: answered
                .and_then(|resolution| resolution.note.as_deref())
                .is_some_and(|note| !note.trim().is_empty()),
            off_recommendation,
        }
    }
}

/// What a history listing keeps per request: its row and the text a text
/// filter matches against.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionHistoryProjection {
    /// The summary row.
    pub row: DecisionSummaryRow,
    /// The question, topic, each answer's label and consequence, the
    /// resolution note, the request id and the task id, one per line.
    pub search_text: String,
}

impl DecisionHistoryProjection {
    /// Derive the row and searchable text from a request with its
    /// effective state.
    pub fn of(request: &DecisionRequest) -> Self {
        Self {
            row: DecisionSummaryRow::of(request),
            search_text: decision_search_text(request),
        }
    }

    /// Whether every whitespace-separated term of `query` appears,
    /// case-insensitively, in the searchable text. A blank query matches.
    pub fn matches(&self, query: &str) -> bool {
        let text = self.search_text.to_lowercase();
        query
            .split_whitespace()
            .all(|term| text.contains(&term.to_lowercase()))
    }

    /// The first line of the searchable text that holds a term of `query`,
    /// cut to a short excerpt. `None` when no line does.
    pub fn snippet(&self, query: &str) -> Option<String> {
        const SNIPPET_CHARS: usize = 200;
        let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let line = self.search_text.lines().find(|line| {
            let line = line.to_lowercase();
            terms.iter().any(|term| line.contains(term))
        })?;
        Some(line.chars().take(SNIPPET_CHARS).collect())
    }

    /// The sort time of a history listing: the answer time, else the raise
    /// time.
    pub fn closed_at(&self) -> chrono::DateTime<chrono::Utc> {
        self.row.answered_at.unwrap_or(self.row.raised_at)
    }
}

fn decision_search_text(request: &DecisionRequest) -> String {
    let mut parts: Vec<&str> = Vec::new();
    parts.extend(request.summary.as_deref());
    parts.extend(request.topic.as_deref());
    for answer in &request.answers {
        parts.push(&answer.label);
        parts.push(&answer.consequence);
    }
    parts.extend(
        request
            .resolution
            .as_ref()
            .and_then(|resolution| resolution.note.as_deref()),
    );
    if let Some(call) = request.consensus_call.as_deref() {
        parts.push(&call.operation);
        if !call.reason.is_empty() {
            parts.push(&call.reason);
        }
        parts.push(&call.undo);
        for item in &call.evidence {
            parts.push(item);
        }
    }
    parts.push(&request.id);
    parts.push(&request.task_id);
    parts.join("\n")
}

//! Options of an agent-raised decision request: two to four answers, one
//! recommended and listed first, each with a one-line label and consequence.

use serde::{Deserialize, Serialize};

use super::request::{DecisionAnswer, DecisionRiskTier};

/// Fewest options an agent-raised decision request offers.
pub const AGENT_DECISION_MIN_OPTIONS: usize = 2;

/// Most options an agent-raised decision request offers.
pub const AGENT_DECISION_MAX_OPTIONS: usize = 4;

/// Longest label or consequence, in characters: both are one line.
const MAX_LINE_CHARS: usize = 240;

/// Longest topic, in characters.
const MAX_TOPIC_CHARS: usize = 64;

/// Why a proposed agent decision request is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentDecisionRequestError {
    /// The set does not hold two to four options.
    #[error("a decision request needs two to four options, not {0}")]
    OptionCount(usize),
    /// Not exactly one option is marked recommended.
    #[error("exactly one option must be marked `recommended: true`, not {0}")]
    RecommendedCount(usize),
    /// A text field is empty.
    #[error("{0} must not be empty")]
    EmptyField(String),
    /// A label or consequence spans lines or is too long.
    #[error("{0} must be one line of at most 240 characters")]
    NotOneLine(String),
    /// A one-line field carries a control, invisible or text-reordering character.
    #[error(
        "{field} must not contain control, invisible or text-reordering characters (found U+{code:04X})"
    )]
    UnsafeCharacter {
        /// The field name that failed validation.
        field: String,
        /// Unicode scalar value of the offending character.
        code: u32,
    },
    /// An unrecognised risk tier was declared.
    #[error("unrecognised risk tier `{0}`")]
    RiskTier(String),
    /// The topic is not a short token.
    #[error(
        "`topic` must be 1-64 characters of letters, digits and `.`, `_`, `:`, `/`, `-`, starting with a letter or digit"
    )]
    Topic,
}

/// One option as an agent proposes it, before validation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentDecisionOptionInput {
    /// One-line label of the option.
    pub label: String,
    /// One-line consequence of choosing it.
    pub consequence: String,
    /// Optional declared risk tier.
    #[serde(default)]
    pub risk_tier: Option<String>,
    /// Whether the agent recommends this option. Exactly one option does.
    #[serde(default)]
    pub recommended: bool,
    /// The calls Orbit makes when the operator approves this option, as the
    /// raiser proposes them. The raise checks each one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acts: Vec<serde_json::Value>,
}

/// The proposed options in answer order: the recommended one first, the
/// rest as given.
pub fn agent_decision_options_in_answer_order(
    options: &[AgentDecisionOptionInput],
) -> Vec<&AgentDecisionOptionInput> {
    let mut ordered: Vec<&AgentDecisionOptionInput> = options.iter().collect();
    ordered.sort_by_key(|option| !option.recommended);
    ordered
}

/// Validate a proposed option set and render it as answers `1`, `2`, ...
/// with the recommended option first. Returns the answers and the id of the
/// recommended one (always `1`).
pub fn agent_decision_answers(
    options: &[AgentDecisionOptionInput],
) -> Result<(Vec<DecisionAnswer>, String), AgentDecisionRequestError> {
    if !(AGENT_DECISION_MIN_OPTIONS..=AGENT_DECISION_MAX_OPTIONS).contains(&options.len()) {
        return Err(AgentDecisionRequestError::OptionCount(options.len()));
    }
    let recommended = options.iter().filter(|option| option.recommended).count();
    if recommended != 1 {
        return Err(AgentDecisionRequestError::RecommendedCount(recommended));
    }
    let answers = agent_decision_options_in_answer_order(options)
        .iter()
        .enumerate()
        .map(|(index, option)| {
            let number = index + 1;
            let label = decision_answer_line(&option.label, &format!("option {number} label"))?;
            let consequence =
                decision_answer_line(&option.consequence, &format!("option {number} consequence"))?;
            let risk_tier = match option.risk_tier.as_deref() {
                None => DecisionRiskTier::Unknown,
                Some("routine") => DecisionRiskTier::Routine,
                Some("reversible") => DecisionRiskTier::Reversible,
                Some("irreversible") => DecisionRiskTier::Irreversible,
                Some("authority") => DecisionRiskTier::Authority,
                Some("spend") => DecisionRiskTier::Spend,
                Some(other) => return Err(AgentDecisionRequestError::RiskTier(other.to_string())),
            };
            let mut answer = DecisionAnswer::plain(number.to_string(), label, consequence);
            answer.risk_tier = risk_tier;
            Ok(answer)
        })
        .collect::<Result<Vec<_>, AgentDecisionRequestError>>()?;
    Ok((answers, "1".to_string()))
}

/// Validate the single-line label or consequence of a decision answer.
pub fn decision_answer_line(value: &str, field: &str) -> Result<String, AgentDecisionRequestError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(AgentDecisionRequestError::EmptyField(field.to_string()));
    }
    if value.contains(['\n', '\r']) || trimmed.chars().count() > MAX_LINE_CHARS {
        return Err(AgentDecisionRequestError::NotOneLine(field.to_string()));
    }
    if let Some(ch) = value
        .chars()
        .find(|&ch| crate::plugin::is_unsafe_terminal_char(ch))
    {
        return Err(AgentDecisionRequestError::UnsafeCharacter {
            field: field.to_string(),
            code: u32::from(ch),
        });
    }
    Ok(trimmed.to_string())
}

/// A request's structured topic, trimmed and checked: a short token an exact
/// comparison can match, such as a corpus rule id.
pub fn normalize_agent_decision_topic(topic: &str) -> Result<String, AgentDecisionRequestError> {
    let topic = topic.trim();
    let mut chars = topic.chars();
    let valid = chars
        .next()
        .is_some_and(|first| first.is_ascii_alphanumeric())
        && topic.chars().count() <= MAX_TOPIC_CHARS
        && topic
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-'));
    if valid {
        Ok(topic.to_string())
    } else {
        Err(AgentDecisionRequestError::Topic)
    }
}

use orbit_common::OrbitError;
use orbit_types::task::{DecisionGate, DecisionRequestState};

/// The page size of a listing that includes a closed state when the caller
/// names none.
pub const DEFAULT_CLOSED_DECISION_LIMIT: usize = 50;

/// The largest page a decision listing serves.
pub const MAX_DECISION_LIMIT: usize = 200;

const DECISION_STATES: [DecisionRequestState; 4] = [
    DecisionRequestState::Open,
    DecisionRequestState::Answered,
    DecisionRequestState::Superseded,
    DecisionRequestState::Expired,
];

/// Which existing decision-list envelope a surface serves.
///
/// The records, count and warnings are identical; only the envelope
/// field names differ, because both are established consumer contracts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionListProfile {
    /// CLI / MCP tool envelope: `requests` / `count`.
    Tool,
    /// Dashboard HTTP envelope: `items` / `total`.
    Dashboard,
}

/// The raw parameters of one `decision.list` call, as a surface parsed
/// them. `crate::app::task::list_decision_requests_projected` validates them.
#[derive(Debug, Clone, Default)]
pub struct DecisionListQuery {
    /// Effective states to admit; entries may be comma-separated, and blank
    /// tokens are refused. Empty means `open`, or every state with
    /// `include_closed`.
    pub states: Vec<String>,
    /// Gate names to admit; entries may be comma-separated, and blank tokens
    /// are refused. Empty admits every gate.
    pub gates: Vec<String>,
    /// Only requests on this task.
    pub task_id: Option<String>,
    /// Only requests carrying exactly this topic.
    pub topic: Option<String>,
    /// Every whitespace-separated term must appear in the searchable text.
    pub q: Option<String>,
    /// `full` (default), `summary`, or `board`: the dashboard's local
    /// pending summaries, with answer options deferred to the request's
    /// own read.
    pub projection: Option<String>,
    /// Page size, 1 to `MAX_DECISION_LIMIT`.
    pub limit: Option<usize>,
    /// Matches to skip before the page.
    pub offset: Option<usize>,
    /// Admit every state when `states` is empty.
    pub include_closed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DecisionListProjection {
    Full,
    Summary,
    Board,
}

/// A validated [`DecisionListQuery`].
pub(super) struct DecisionListPlan {
    pub(super) states: Vec<DecisionRequestState>,
    pub(super) gates: Vec<DecisionGate>,
    pub(super) projection: DecisionListProjection,
    pub(super) limit: Option<usize>,
    pub(super) offset: Option<usize>,
}

impl DecisionListPlan {
    pub(super) fn parse(query: &DecisionListQuery) -> Result<Self, OrbitError> {
        let gates = parse_filter_entries("gate", &query.gates)?
            .into_iter()
            .map(|name| {
                DecisionGate::from_name(&name).ok_or_else(|| {
                    OrbitError::InvalidInput(format!(
                        "unknown decision gate `{name}`; expected act_request, agent_request, block_triage, consensus_call, consensus_decision, model_answer_review, pilot_admission, plugin_request, proposed_approval, resident_authority, review_approval or script_grant"
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut states = parse_filter_entries("state", &query.states)?
            .into_iter()
            .map(|name| {
                DECISION_STATES
                    .into_iter()
                    .find(|state| state.as_str() == name)
                    .ok_or_else(|| {
                        OrbitError::InvalidInput(format!(
                            "unknown decision state `{name}`; expected open, answered, superseded or expired"
                        ))
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if states.is_empty() {
            states = if query.include_closed {
                DECISION_STATES.to_vec()
            } else {
                vec![DecisionRequestState::Open]
            };
        }
        let projection = match query.projection.as_deref() {
            None | Some("full") => DecisionListProjection::Full,
            Some("summary") => DecisionListProjection::Summary,
            Some("board") => DecisionListProjection::Board,
            Some(other) => {
                return Err(OrbitError::InvalidInput(format!(
                    "unknown decision projection `{other}`; expected full, summary or board"
                )));
            }
        };
        if let Some(limit) = query.limit
            && !(1..=MAX_DECISION_LIMIT).contains(&limit)
        {
            return Err(OrbitError::InvalidInput(format!(
                "decision `limit` must be 1 to {MAX_DECISION_LIMIT}, got {limit}"
            )));
        }
        Ok(Self {
            states,
            gates,
            projection,
            limit: query.limit,
            offset: query.offset,
        })
    }
}

/// Split raw filter entries on commas, trim each token, and refuse any blank entry.
fn parse_filter_entries(key: &str, raw: &[String]) -> Result<Vec<String>, OrbitError> {
    let mut entries = Vec::new();
    for item in raw {
        for part in item.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                return Err(OrbitError::InvalidInput(format!("{key} must not be empty")));
            }
            entries.push(trimmed.to_string());
        }
    }
    Ok(entries)
}

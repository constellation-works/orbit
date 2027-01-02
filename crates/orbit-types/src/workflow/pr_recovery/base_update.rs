//! Cumulative owner reservation for a provider base update, shared by causes.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::PR_BASE_INHERITED_REFRESH_CAUSE;
use crate::plugin::is_full_commit_id;
use crate::task::{TaskDecision, TaskHistoryEntry};

/// Persisted before the authenticated expected-head update, including lost replies.
pub const PR_BASE_UPDATE_RESERVED_EVENT: &str = "pr_base_update_reserved";

/// Leads every refusal of a request past the cumulative update budget, so a
/// caller can tell a spent budget from unreadable or invalid evidence.
pub const PR_BASE_UPDATE_BUDGET_SPENT: &str = "the cumulative base update budget is spent";

/// The cumulative base updates one handoff's inherited-failure recovery may
/// reserve for its pull request, each onto a different base commit.
const MAX_INHERITED_HANDOFF_BASE_UPDATES: usize = 3;

/// Exact provider/Git identity and original absolute recovery deadline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrBaseUpdateReservation {
    pub execution: String,
    pub repository: String,
    pub pr_number: String,
    pub head_sha: String,
    pub head_branch: String,
    pub base_branch: String,
    pub base_sha: String,
    pub deadline_ms: u64,
    /// Adapter-owned emission proof or inherited-failure classification.
    pub evidence: Value,
}

impl PrBaseUpdateReservation {
    /// Whether the original deadline still limits later attempts. Base-inherited
    /// and auto-fix refreshes (`base_inherited_refresh`, `inherited`,
    /// `auto_fix_landed`) manage their own later retries.
    pub fn bounds_later_attempts(&self) -> bool {
        !matches!(
            self.evidence.get("cause").and_then(Value::as_str),
            Some(PR_BASE_INHERITED_REFRESH_CAUSE | "inherited" | "auto_fix_landed")
        )
    }
}

/// Why a base-update admission was refused. Consumers match the variant,
/// never the rendered message; `Display` preserves the historical wording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrBaseUpdateRefusal {
    /// The request lacks complete identity or evidence.
    IncompleteRequest,
    /// Stored reservation history could not be read; retains the exact
    /// diagnostic from `pr_base_update_reservations`.
    UnreadableHistory(String),
    /// The cumulative budget is spent. `for_this_head` preserves the
    /// head-specific suffix of the historical message.
    BudgetSpent { for_this_head: bool },
    /// A claimed worker asked; base updates require the owning host.
    RequiresOwningHost,
    /// The current handoff authority is unavailable on this host.
    HandoffAuthorityUnavailable,
    /// This host keeps no base-update ledger.
    LedgerAbsent,
}

impl std::fmt::Display for PrBaseUpdateRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IncompleteRequest => {
                write!(
                    f,
                    "base update reservation has incomplete identity or evidence"
                )
            }
            Self::UnreadableHistory(diagnostic) => write!(f, "{diagnostic}"),
            Self::BudgetSpent {
                for_this_head: true,
            } => {
                write!(f, "{PR_BASE_UPDATE_BUDGET_SPENT} for this head")
            }
            Self::BudgetSpent {
                for_this_head: false,
            } => {
                write!(f, "{PR_BASE_UPDATE_BUDGET_SPENT}")
            }
            Self::RequiresOwningHost => write!(f, "base updates require the owning host"),
            Self::HandoffAuthorityUnavailable => {
                write!(f, "current handoff authority is unavailable")
            }
            Self::LedgerAbsent => write!(f, "no base update ledger"),
        }
    }
}

/// Only a new reservation permits the single provider call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrBaseUpdateAdmission {
    Reserved,
    Observe(Box<PrBaseUpdateReservation>),
    Refused(PrBaseUpdateRefusal),
}

/// Read every base-update reservation without ignoring malformed or mismatched
/// durable entries.
///
/// Prefers [`TaskDecision::PrBaseUpdateReserved`] when present even if the note
/// disagrees or is absent. Decodes the JSON note only for legacy entries with no
/// decision. Refuses any other decision or any invalid reservation without
/// granting a fresh budget.
pub fn pr_base_update_reservations(
    history: &[TaskHistoryEntry],
) -> Result<Vec<PrBaseUpdateReservation>, String> {
    history
        .iter()
        .filter(|row| row.event == PR_BASE_UPDATE_RESERVED_EVENT)
        .map(|row| {
            let reservation = match &row.decision {
                Some(TaskDecision::PrBaseUpdateReserved(reservation)) => reservation.clone(),
                Some(_) => {
                    return Err("base update reservation carries a mismatched decision".into());
                }
                None => serde_json::from_str(
                    row.note
                        .as_deref()
                        .ok_or("base update reservation lacks evidence")?,
                )
                .map_err(|error| format!("unreadable base update reservation: {error}"))?,
            };
            validate(&reservation).map_err(|refusal| refusal.to_string())?;
            Ok(reservation)
        })
        .collect()
}

/// Returns the latest persisted base-update reservation matching `repository`
/// and `pr_number`.
pub fn latest_pr_base_update_reservation(
    history: &[TaskHistoryEntry],
    repository: &str,
    pr_number: u64,
) -> Result<Option<PrBaseUpdateReservation>, String> {
    Ok(pr_base_update_reservations(history)?
        .into_iter()
        .rev()
        .find(|row| {
            row.repository == repository && row.pr_number.parse::<u64>().ok() == Some(pr_number)
        }))
}

/// One update per repository/PR, or at most three for one handoff's
/// inherited-failure recovery, each onto a new base commit. Auto-fix stays
/// single-use.
pub fn decide_pr_base_update(
    history: &[TaskHistoryEntry],
    request: &PrBaseUpdateReservation,
) -> PrBaseUpdateAdmission {
    if let Err(refusal) = validate(request) {
        return PrBaseUpdateAdmission::Refused(refusal);
    }
    let reservations = match pr_base_update_reservations(history) {
        Ok(reservations) => reservations,
        Err(reason) => {
            return PrBaseUpdateAdmission::Refused(PrBaseUpdateRefusal::UnreadableHistory(reason));
        }
    };
    let prior: Vec<_> = reservations
        .into_iter()
        .filter(|row| row.repository == request.repository && row.pr_number == request.pr_number)
        .collect();
    if let Some(previous) = prior.iter().find(|row| row.head_sha == request.head_sha) {
        if previous.head_branch == request.head_branch
            && previous.base_branch == request.base_branch
            && previous.base_sha == request.base_sha
            && previous.evidence == request.evidence
        {
            return PrBaseUpdateAdmission::Observe(Box::new((*previous).clone()));
        }
        return PrBaseUpdateAdmission::Refused(PrBaseUpdateRefusal::BudgetSpent {
            for_this_head: true,
        });
    }
    if !prior.is_empty() {
        let handoff_retry = request.evidence["cause"] == "inherited"
            && request.evidence["handoff_id"].as_str() == Some(request.execution.as_str())
            && prior.len() < MAX_INHERITED_HANDOFF_BASE_UPDATES
            && prior.iter().all(|row| {
                row.execution == request.execution
                    && row.head_branch == request.head_branch
                    && row.base_branch == request.base_branch
                    && row.base_sha != request.base_sha
            });
        if !handoff_retry {
            return PrBaseUpdateAdmission::Refused(PrBaseUpdateRefusal::BudgetSpent {
                for_this_head: false,
            });
        }
    }
    PrBaseUpdateAdmission::Reserved
}

fn validate(request: &PrBaseUpdateReservation) -> Result<(), PrBaseUpdateRefusal> {
    let sha = is_full_commit_id;
    if [
        &request.execution,
        &request.repository,
        &request.pr_number,
        &request.head_branch,
        &request.base_branch,
    ]
    .iter()
    .any(|s| s.trim().is_empty())
        || !request.pr_number.bytes().all(|byte| byte.is_ascii_digit())
        || !sha(&request.head_sha)
        || !sha(&request.base_sha)
        || request.deadline_ms == 0
        || !request
            .evidence
            .as_object()
            .is_some_and(|value| !value.is_empty())
    {
        return Err(PrBaseUpdateRefusal::IncompleteRequest);
    }
    Ok(())
}

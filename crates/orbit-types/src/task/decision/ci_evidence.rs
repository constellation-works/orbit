//! CI failure identity evidence readers.

use serde::{Deserialize, Serialize};

use super::TaskDecision;
use crate::task::TaskHistoryEntry;

/// Immutable CI failure identity carried by a sweep task's creation history.
/// Description edits do not change the failure or its supplying runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CiFailureIdentity {
    /// Generated failure key, without the tag prefix.
    pub failure_key: String,
    /// Digest of the complete compiler cause, including source coordinates.
    pub compiler_cause_digest: Option<String>,
    /// Digest of the complete compiler diagnostic set without coordinates.
    pub open_compiler_set: Option<String>,
    /// Branch-event jobs that supplied the failure, when captured at filing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<CiFailureCheck>,
    /// Normalized signature as rendered for people; absent for a step fallback.
    /// Compiler failures retain this for display and match on their cause digest.
    pub signature: Option<String>,
    /// Signature evidence from the excerpt retained in the task description.
    /// Absent on decisions written before excerpt evidence was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt_signature: Option<CiFailureExcerptSignature>,
    /// Commit actually checked out by the supplying job.
    pub tested_commit: String,
    /// Every supplying run/job/checkout, including sources omitted from display.
    pub sources: Vec<CiFailureSource>,
}

impl CiFailureIdentity {
    /// Read only the decision on the task's creation event. `Ok(None)` allows
    /// the caller's isolated legacy description reader; a foreign decision
    /// refuses that fallback. Later history events cannot replace identity.
    pub fn from_history(
        history: &[TaskHistoryEntry],
    ) -> Result<Option<Self>, CiFailureIdentityError> {
        match history
            .iter()
            .find(|entry| entry.event == "created")
            .and_then(|entry| entry.decision.as_ref())
        {
            Some(TaskDecision::CiFailureIdentity(identity)) => Ok(Some(identity.clone())),
            Some(_) => Err(CiFailureIdentityError),
            None => Ok(None),
        }
    }
}

/// A named job that failed in a branch-event workflow run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct CiFailureCheck {
    /// Branch whose commit the failing job tested.
    pub branch: String,
    /// Forge workflow name.
    pub workflow: String,
    /// Forge job name, including matrix qualifiers.
    pub job: String,
    /// Forge workflow run identity.
    pub run_id: u64,
    /// Forge job identity.
    pub job_id: u64,
    /// When the supplying workflow run was created.
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// The signature of the retained failed-step excerpt and its completeness.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CiFailureExcerptSignature {
    /// Concrete normalized signature, when the retained log contains one.
    pub signature: Option<String>,
    /// Whether the excerpt can establish an archive signature on its own.
    pub complete: bool,
}

/// One job that supplied a CI failure, bound to its observed checkout.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CiFailureSource {
    pub run_id: String,
    pub job_id: String,
    pub checkout: String,
}

/// A foreign creation decision cannot be interpreted as CI failure identity.
#[derive(Debug, thiserror::Error)]
#[error("creation history carries a mismatched decision")]
pub struct CiFailureIdentityError;

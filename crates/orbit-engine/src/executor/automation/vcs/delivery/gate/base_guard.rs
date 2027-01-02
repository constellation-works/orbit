//! The base a merge lands on, confirmed unchanged since its evidence was read.
//!
//! A landing verdict judges the head's checks against the required-check
//! policy of one base, at one tip. The base can be retargeted, advanced or
//! given another policy between that read and the merge request, and
//! GitHub's merge conditions only the head sha. Immediately before the merge
//! request, the base name, its tip and its policy are read again; any change,
//! or any of them unread, refuses the merge. [`MergeBaseRefusal`] keeps a
//! same-base, same-policy tip advance and an unread failure apart from other
//! stale changes: completion's poll loop can re-read an advanced tip within
//! its attempt ceiling and deadline, while owner landing retries only a failed
//! read and keeps every change stale. Every caller reports a read lost to
//! transport or quota ([`MergeBaseRefusal::into_lost_read`]) as an unavailable
//! observation, never as a changed base. A read stopped by the completion or
//! landing deadline keeps its typed budget expiry, likewise never as a
//! changed base.

use orbit_common::{OrbitError, PrivateVcsFailureClass};
use orbit_types::workflow::DeliveryRefusal;
use serde_json::{Value, json};
use std::path::Path;

use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::pr::ReadView;
use crate::executor::automation::vcs::pr::answer::{RequiredChecks, StatusCheck};
use crate::executor::automation::vcs::review::{
    OwedHostedChecks, OwedHostedChecksComparison, Requirements,
};

/// The base branch, its tip and its required-check policy, as one mergeable
/// verdict read them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) struct MergeBaseEvidence {
    base: String,
    tip: Option<String>,
    policy: Value,
}

impl MergeBaseEvidence {
    pub(super) fn new(base: &str, tip: Option<&str>, document: &Value) -> Self {
        Self {
            base: base.to_string(),
            tip: tip
                .map(str::trim)
                .filter(|tip| !tip.is_empty())
                .map(ToOwned::to_owned),
            policy: policy_of(document),
        }
    }

    pub(in crate::executor::automation::vcs) fn matches_base_branch(&self, branch: &str) -> bool {
        self.base == branch
    }
}

/// A last read of the base, its tip or its policy that transport or quota
/// lost. It says nothing about the base.
pub(in crate::executor::automation::vcs) struct LostBaseRead {
    /// What could not be read, naming the pull request and the failure.
    pub(in crate::executor::automation::vcs) detail: String,
    /// The failed read, carrying the provider boundary's classification.
    pub(in crate::executor::automation::vcs) error: Box<OrbitError>,
}

/// Why [`confirm_merge_base`] refused a merge. It converts to the
/// `delivery_evidence_stale` [`OrbitError`] either way, except an unread read
/// stopped by an expired budget, which keeps its typed
/// `delivery_completion_budget_expired` refusal; a caller takes a lost read
/// apart first with [`Self::into_lost_read`], and one that can re-judge a
/// same-base, same-policy tip advance takes [`Self::TipAdvanced`] apart first.
#[derive(Debug)]
pub(in crate::executor::automation::vcs) enum MergeBaseRefusal {
    /// The base was retargeted or its policy changed, or the landing verdict
    /// or reread left no base tip to compare.
    Stale(OrbitError),
    /// The base kept its name and required-check policy, and only its tip
    /// advanced since the landing verdict was read.
    TipAdvanced {
        /// What changed, naming the pull request, base and both tips.
        detail: String,
        /// The unchanged base branch name.
        base: String,
        /// The base tip the landing verdict judged.
        from: String,
        /// The newer base tip observed before the merge request.
        to: String,
    },
    /// The base, its tip or its policy could not be read again.
    Unread {
        /// What could not be read, naming the pull request and `error`.
        detail: String,
        /// The failed read, carrying the provider boundary's classification.
        error: Box<OrbitError>,
    },
}

impl MergeBaseRefusal {
    /// The read lost to transport or quota behind this refusal. Every other
    /// refusal comes back as its `delivery_evidence_stale` error, except a
    /// read stopped by an expired budget, which comes back as its typed
    /// `delivery_completion_budget_expired` error.
    pub(in crate::executor::automation::vcs) fn into_lost_read(
        self,
    ) -> Result<LostBaseRead, OrbitError> {
        match self {
            Self::Unread { detail, error }
                if error.private_vcs_failure().is_some_and(|failure| {
                    failure.class == PrivateVcsFailureClass::TransientObservation
                        || failure.read_throttle.is_some()
                }) =>
            {
                Ok(LostBaseRead { detail, error })
            }
            refusal => Err(refusal.into()),
        }
    }
}

impl From<MergeBaseRefusal> for OrbitError {
    fn from(refusal: MergeBaseRefusal) -> Self {
        match refusal {
            MergeBaseRefusal::Stale(stale) => stale,
            MergeBaseRefusal::TipAdvanced { detail, .. } => stale_evidence(&detail),
            MergeBaseRefusal::Unread { detail, error } => {
                // A read stopped by the deadline says nothing about the base:
                // keep its typed expiry instead of reporting stale evidence.
                if matches!(
                    *error,
                    OrbitError::DeliveryRefused {
                        refusal: DeliveryRefusal::CompletionBudgetExpired,
                        ..
                    }
                ) {
                    budget_expired(&detail)
                } else {
                    stale_evidence(&detail)
                }
            }
        }
    }
}

/// Why the final pre-merge read refused the review-owed hosted checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) enum FinalOwedCheckRefusal {
    /// The final read did not report the pinned head commit.
    HeadMismatch,
    /// A review-owed check failed or reported an unreadable state on the
    /// newest read.
    Failed(String),
    /// Both reads agree these review-owed checks have not passed yet.
    Waiting(Vec<String>),
    /// The earlier and final reads disagreed about these review-owed checks.
    Disagreed(Vec<String>),
}

fn budget_expired(detail: &str) -> OrbitError {
    OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::CompletionBudgetExpired,
        message: format!(
            "delivery_completion_budget_expired: {detail}; no merge was sent, so the task stays in review"
        ),
    }
}

fn stale_evidence(detail: &str) -> OrbitError {
    OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::EvidenceStale,
        message: format!(
            "delivery_evidence_stale: {detail}; no merge was sent, so the task stays in review"
        ),
    }
}

/// The two policy sources of a `pr.required_checks` policy answer.
fn policy_of(document: &Value) -> Value {
    json!({
        "effective_rules": document.get("effective_rules"),
        "classic_protection": document.get("classic_protection"),
    })
}

/// Read the pull request's base, its tip and its policy again, and refuse
/// unless all three match `evidence`. Returns the already-fetched required
/// checks read so callers can re-judge review-owed checks without an extra
/// request. A missing verdict, an unreported tip or a failed read refuses:
/// none can show the base is unchanged.
pub(in crate::executor::automation::vcs) fn confirm_merge_base(
    view: &ReadView<'_>,
    workspace: &Path,
    pr: &str,
    evidence: Option<&MergeBaseEvidence>,
    deadline_ms: Option<u64>,
) -> Result<RequiredChecks, MergeBaseRefusal> {
    let refuse =
        |why: String| MergeBaseRefusal::Stale(stale_evidence(&format!("pull request #{pr} {why}")));
    let unread = |what: &str, error: OrbitError| MergeBaseRefusal::Unread {
        detail: format!("pull request #{pr} {what} could not be read again ({error})"),
        error: Box::new(error),
    };
    let Some(evidence) = evidence else {
        return Err(refuse(
            "has no base and policy evidence from its landing verdict".into(),
        ));
    };
    let Some(tip) = evidence.tip.as_deref() else {
        return Err(refuse(format!(
            "did not report the tip of base '{}' with its landing evidence",
            evidence.base
        )));
    };
    let mut input = json!({"pr": pr, "workspace_path": workspace.to_string_lossy()});
    if let Some(deadline_ms) = deadline_ms {
        input["deadline_ms"] = json!(deadline_ms);
    }
    let current = view
        .required_checks(input.clone())
        .and_then(|answer| RequiredChecks::from_response(&answer))
        .map_err(|error| unread("base", error))?;
    let base = current.reported_base.as_deref().unwrap_or("<none>");
    if base != evidence.base {
        return Err(refuse(format!(
            "now targets base '{base}', not '{}' as its landing evidence read",
            evidence.base
        )));
    }
    let Some(now) = current
        .base_sha
        .as_deref()
        .map(str::trim)
        .filter(|sha| !sha.is_empty())
    else {
        return Err(refuse(format!(
            "did not report the tip of base '{base}' when rechecking its landing evidence"
        )));
    };
    input["policy_rest_only"] = json!(true);
    input["base_branch"] = json!(evidence.base);
    input[operations::FINAL_PASS_FIELD] = json!(true);
    let policy = view
        .required_checks(input)
        .map_err(|error| unread("base policy", error))?;
    if policy_of(&policy) != evidence.policy {
        return Err(refuse(format!(
            "base '{base}' changed its required-check policy after its landing evidence was read"
        )));
    }
    if now != tip {
        return Err(MergeBaseRefusal::TipAdvanced {
            detail: format!(
                "pull request #{pr} base '{base}' moved from {tip} to {now} after its landing \
                 evidence was read"
            ),
            base: base.to_string(),
            from: tip.to_string(),
            to: now.to_string(),
        });
    }
    Ok(current)
}

/// Judge review-owed hosted checks on the final pre-merge read `current` and
/// the `earlier` check snapshot it supersedes. Costs no extra forge read.
pub(in crate::executor::automation::vcs) fn verify_final_owed_checks(
    head: &str,
    current: &RequiredChecks,
    earlier: &[StatusCheck],
    owed: &[String],
) -> Result<(), FinalOwedCheckRefusal> {
    if owed.is_empty() {
        return Ok(());
    }
    if current.head_sha != head || current.reported_head_sha.as_deref() != Some(head) {
        return Err(FinalOwedCheckRefusal::HeadMismatch);
    }
    match Requirements(owed).verify_pair(earlier, &current.contexts) {
        OwedHostedChecksComparison::Agreed(OwedHostedChecks::Passed) => Ok(()),
        OwedHostedChecksComparison::Agreed(OwedHostedChecks::Failed(reason)) => {
            Err(FinalOwedCheckRefusal::Failed(reason))
        }
        OwedHostedChecksComparison::Agreed(OwedHostedChecks::Waiting(names)) => {
            Err(FinalOwedCheckRefusal::Waiting(names))
        }
        OwedHostedChecksComparison::Disagreed(names) => {
            Err(FinalOwedCheckRefusal::Disagreed(names))
        }
    }
}

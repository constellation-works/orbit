//! PR merge policy and the evidence a batch needs before it can settle.

use orbit_common::OrbitError;
use orbit_types::workflow::DeliveryRefusal;
use serde_json::Value;
use std::path::Path;

use super::answer::{MergeCapabilities, ReviewedMergeOutcome};
use super::{DeliveryPin, PrMergeState, PullRequestStatus, ReadView, classify_pr_state};
use crate::context::pr_observation::StatusQuery;
use crate::executor::automation::vcs::operations;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) enum MergeStrategy {
    Squash,
    Rebase,
    Merge,
}

impl MergeStrategy {
    pub(in crate::executor::automation::vcs) const fn as_str(self) -> &'static str {
        match self {
            Self::Squash => "squash",
            Self::Rebase => "rebase",
            Self::Merge => "merge",
        }
    }
}

/// The merge method this run may request, with the provider's own name for
/// the repository it applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) struct PermittedMerge {
    pub(in crate::executor::automation::vcs) strategy: MergeStrategy,
    /// `owner/name` as the provider reports it. The owner landing consumer
    /// compares this to the repository the handoff claims [ORB-12499].
    pub(in crate::executor::automation::vcs) repository: String,
}

impl PermittedMerge {
    pub(in crate::executor::automation::vcs) fn resolve(
        view: &ReadView<'_>,
        workspace_path: &str,
        pr_number: &str,
    ) -> Result<Self, OrbitError> {
        Self::preferred(&view.capabilities(workspace_path, pr_number)?, pr_number)
    }

    fn preferred(capabilities: &MergeCapabilities, pr_number: &str) -> Result<Self, OrbitError> {
        let squash = capabilities.allow_squash_merge;
        let rebase = capabilities.allow_rebase_merge;
        let merge = capabilities.allow_merge_commit;
        let linear = capabilities.requires_linear_history;
        let permitted = |strategy| {
            let repository = capabilities.repository.clone().ok_or_else(|| {
                OrbitError::Execution(
                    "merge strategy resolution: repository capabilities omitted name_with_owner"
                        .to_string(),
                )
            })?;
            Ok(PermittedMerge {
                strategy,
                repository,
            })
        };

        if squash {
            return permitted(MergeStrategy::Squash);
        }
        if rebase {
            return permitted(MergeStrategy::Rebase);
        }
        if merge && !linear {
            return permitted(MergeStrategy::Merge);
        }

        let repository_name = capabilities.repository.as_deref().unwrap_or("repository");
        let base_branch = capabilities
            .base_branch
            .as_deref()
            .unwrap_or("target branch");
        Err(OrbitError::Execution(format!(
            "no permitted merge method for pull request #{pr_number} in {repository_name}: \
             squash={squash}, rebase={rebase}, merge_commit={merge}, \
             {base_branch}.requires_linear_history={linear}; repository settings were not changed \
             and no administrative bypass was attempted"
        )))
    }
}

/// The exact PR and candidate judged by the batch's required checks.
pub(in crate::executor::automation::vcs) struct BatchMerge<'a> {
    pub(in crate::executor::automation::vcs) workspace: &'a Path,
    pub(in crate::executor::automation::vcs) number: &'a str,
    pub(in crate::executor::automation::vcs) head: &'a str,
    pub(in crate::executor::automation::vcs) base: &'a str,
    pub(in crate::executor::automation::vcs) reviewed_head_sha: &'a str,
}

impl BatchMerge<'_> {
    pub(in crate::executor::automation::vcs) fn checked_head(
        &self,
        view: &ReadView<'_>,
    ) -> Result<PullRequestStatus, OrbitError> {
        let status = self.status(view)?;
        if status.head_sha.as_deref() != Some(self.reviewed_head_sha) {
            return Err(self.refuse(&format!(
                "reports head {} rather than the checked head {}",
                status.head_sha.as_deref().unwrap_or("<none>"),
                self.reviewed_head_sha,
            )));
        }
        Ok(status)
    }

    pub(in crate::executor::automation::vcs) fn unreadable_checks(
        &self,
        reason: &str,
    ) -> OrbitError {
        self.refuse(&format!(
            "required-check evidence could not be judged ({reason})"
        ))
    }

    /// The hold for a last base read lost to transport or quota: nothing was
    /// sent and no change was seen, so a later pass may read again. A local
    /// quota refusal keeps its typed reset.
    pub(in crate::executor::automation::vcs) fn unread_base(
        &self,
        detail: &str,
        error: &OrbitError,
    ) -> OrbitError {
        let refusal = DeliveryRefusal::ForgeObservationUnavailable;
        operations::process::carry_read_hold(
            error
                .private_vcs_failure()
                .and_then(|failure| failure.read_throttle.as_ref()),
            OrbitError::Execution(format!(
                "{}: merge_batch_pr: {detail}; no merge was sent and the tasks stay in review",
                refusal.error_code()
            )),
            refusal,
        )
    }

    pub(in crate::executor::automation::vcs) fn require_mergeable(
        &self,
        state: PrMergeState,
    ) -> Result<(), OrbitError> {
        match state {
            PrMergeState::Mergeable => Ok(()),
            PrMergeState::Pending => Err(self.refuse("still has required checks pending")),
            PrMergeState::Blocked(reason) => {
                Err(self.refuse(&format!("cannot be merged ({reason})")))
            }
            PrMergeState::Conflict => Err(self.refuse("has a merge conflict")),
            PrMergeState::Merged | PrMergeState::Closed | PrMergeState::Contradictory(_) => {
                Err(self.refuse("is not open for a merge"))
            }
        }
    }

    /// An in-progress reply allows one observation of the pinned head. It
    /// cannot authorize another merge or any settlement without evidence.
    pub(in crate::executor::automation::vcs) fn confirm(
        &self,
        view: &ReadView<'_>,
        response: &Value,
    ) -> Result<(), OrbitError> {
        let pr_number = self.number;
        let reviewed_head_sha = self.reviewed_head_sha;
        match ReviewedMergeOutcome::from_response(response) {
            ReviewedMergeOutcome::Accepted { .. } => Ok(()),
            ReviewedMergeOutcome::InProgress { diagnostic } => {
                let status = self.status(view)?;
                let delivered = matches!(classify_pr_state(&status), PrMergeState::Merged)
                    && DeliveryPin::pinned(self.head, self.base, reviewed_head_sha)
                        .ensure_delivered(&status, pr_number)
                        .is_ok();
                if delivered {
                    return Ok(());
                }
                Err(OrbitError::DeliveryRefused {
                    cause: None,
                    refusal: DeliveryRefusal::MergeInProgress,
                    message: format!(
                        "merge_batch_pr: pull request #{pr_number} merge is already in progress \
                         ({diagnostic}); a read-only observation did not show head \
                         {reviewed_head_sha} merged, so no merge evidence is recorded and the \
                         tasks stay in review"
                    ),
                })
            }
            ReviewedMergeOutcome::NotSent { diagnostic }
            | ReviewedMergeOutcome::BaseModified { diagnostic }
            | ReviewedMergeOutcome::Conflict { diagnostic }
            | ReviewedMergeOutcome::Throttled { diagnostic }
            | ReviewedMergeOutcome::Ambiguous { diagnostic } => {
                Err(OrbitError::Execution(format!(
                    "merge_batch_pr: pull request #{pr_number} merge was not accepted ({diagnostic}); \
                     the tasks stay in review"
                )))
            }
        }
    }

    fn status(&self, view: &ReadView<'_>) -> Result<PullRequestStatus, OrbitError> {
        view.status(StatusQuery {
            workspace: self.workspace,
            number: self.number,
            deadline_ms: None,
            final_pass: false,
        })
    }

    fn refuse(&self, why: &str) -> OrbitError {
        OrbitError::DeliveryRefused {
            cause: None,
            refusal: DeliveryRefusal::RequirementsUnsatisfied,
            message: format!(
                "merge_batch_pr: pull request #{} {why}; no merge was sent and the tasks \
                 stay in review",
                self.number,
            ),
        }
    }
}

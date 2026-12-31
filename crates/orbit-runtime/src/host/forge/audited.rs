//! The forge as the runtime hands it out: every request that changes
//! something on the forge (a merge, a branch refresh, a close, a check
//! rerun) is recorded as an effect of the reserved call making it, before it
//! is sent, and settled by the forge's answer (see
//! [`orbit_store::Store::run_audit_effect`]). Reads pass straight through.

use orbit_common::OrbitError;
use orbit_store::Store;
use orbit_store::contract::{AuditEffect, AuditEffectReceipt};
use orbit_types::workflow::MergeMessage;
use std::path::Path;
use std::sync::Arc;

use super::{
    CheckRerunOutcome, ForgePullRequest, HandoffLandingPullRequest, LeasePullRequest,
    MergedPullRequest, PullRequestBlockers, PullRequestIdentity, PullRequestMergeOutcome,
    PullRequestRefreshOutcome, ReviewDelivery, TaskPrForge,
};

/// A forge whose changes are recorded in `store` as effects of the reserved
/// call that makes them.
pub(crate) struct AuditedTaskPrForge {
    inner: Arc<dyn TaskPrForge>,
    store: Store,
}

impl AuditedTaskPrForge {
    pub(crate) fn wrap(inner: Arc<dyn TaskPrForge>, store: Store) -> Arc<dyn TaskPrForge> {
        Arc::new(Self { inner, store })
    }
}

// A method left to its default would never reach the forge, and a request that
// changes something would go unrecorded.
#[deny(clippy::missing_trait_methods)]
impl TaskPrForge for AuditedTaskPrForge {
    fn hosted_bubblewrap_tests(
        &self,
        repo_root: &Path,
        number: u64,
        head: &str,
        final_pass: bool,
    ) -> Result<Option<orbit_types::workflow::ObservedEvidence>, OrbitError> {
        self.inner
            .hosted_bubblewrap_tests(repo_root, number, head, final_pass)
    }

    fn lease_pull_request(
        &self,
        repo_root: &Path,
        binding: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        self.inner.lease_pull_request(repo_root, binding)
    }

    fn open_pull_requests(&self, repo_root: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        self.inner.open_pull_requests(repo_root)
    }

    fn open_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<ForgePullRequest>, OrbitError> {
        self.inner.open_pull_request(repo_root, number)
    }

    fn open_pull_request_url(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<String>, OrbitError> {
        self.inner.open_pull_request_url(repo_root, number)
    }

    fn merged_pull_requests(&self, repo_root: &Path) -> Result<Vec<MergedPullRequest>, OrbitError> {
        self.inner.merged_pull_requests(repo_root)
    }

    fn merged_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<MergedPullRequest>, OrbitError> {
        self.inner.merged_pull_request(repo_root, number)
    }

    fn pull_request_identity(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<PullRequestIdentity>, OrbitError> {
        self.inner.pull_request_identity(repo_root, number)
    }

    fn pull_request_blockers(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        self.inner.pull_request_blockers(repo_root, number)
    }

    fn handoff_landing_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<HandoffLandingPullRequest>, OrbitError> {
        self.inner.handoff_landing_pull_request(repo_root, number)
    }

    fn pull_request_required_checks(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        self.inner.pull_request_required_checks(repo_root, number)
    }

    fn merged_pull_request_checks(
        &self,
        repo_root: &Path,
        merge: &MergedPullRequest,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        self.inner.merged_pull_request_checks(repo_root, merge)
    }

    fn base_ci_runs(
        &self,
        repo_root: &Path,
        merge_commit: &str,
        landing_branch: &str,
    ) -> Result<Option<Vec<super::BaseCiRun>>, OrbitError> {
        self.inner
            .base_ci_runs(repo_root, merge_commit, landing_branch)
    }

    fn review_delivery(
        &self,
        repo_root: &Path,
        number: u64,
        deadline: std::time::Instant,
    ) -> Result<Option<ReviewDelivery>, OrbitError> {
        self.inner.review_delivery(repo_root, number, deadline)
    }

    fn cached_review_delivery(&self, repo_root: &Path, number: u64) -> Option<ReviewDelivery> {
        self.inner.cached_review_delivery(repo_root, number)
    }

    fn fresh_review_delivery(&self, repo_root: &Path, number: u64) -> Option<ReviewDelivery> {
        self.inner.fresh_review_delivery(repo_root, number)
    }

    fn base_branch_checks(
        &self,
        repo_root: &Path,
        branch: &str,
        deadline: std::time::Instant,
    ) -> Result<Option<super::BaseBranchChecks>, OrbitError> {
        self.inner.base_branch_checks(repo_root, branch, deadline)
    }

    fn base_branch_history(
        &self,
        repo_root: &Path,
        branch: &str,
        deadline: std::time::Instant,
    ) -> Result<Option<Vec<super::BaseCommitChecks>>, OrbitError> {
        self.inner.base_branch_history(repo_root, branch, deadline)
    }

    /// The trait's errors come before any request, so an error is a receipt
    /// that nothing was re-requested; an uncertain request is not.
    fn rerun_failed_checks(
        &self,
        repo_root: &Path,
        number: u64,
        head_sha: &str,
    ) -> Result<CheckRerunOutcome, OrbitError> {
        self.store.run_audit_effect(
            AuditEffect::CheckRerun,
            &format!(
                "checks of pull request #{number} at {head_sha} in {}",
                repo_root.display()
            ),
            || self.inner.rerun_failed_checks(repo_root, number, head_sha),
            |result| match result {
                Ok(outcome) if outcome.uncertain.is_some() => AuditEffectReceipt::Unknown,
                Ok(outcome) if outcome.requested.is_empty() => {
                    AuditEffectReceipt::NotMade("no check was re-requested".to_owned())
                }
                Ok(outcome) => AuditEffectReceipt::Made(format!(
                    "re-requested workflow runs {}",
                    outcome
                        .requested
                        .iter()
                        .map(|(run, _)| run.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
                Err(error) => AuditEffectReceipt::NotMade(format!("not requested: {error}")),
            },
        )?
    }

    fn merge_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
        head_sha: &str,
        message: &MergeMessage,
    ) -> Result<PullRequestMergeOutcome, OrbitError> {
        self.store.run_audit_effect(
            AuditEffect::PullRequestMerge,
            &format!(
                "pull request #{number} at {head_sha} in {}",
                repo_root.display()
            ),
            || {
                self.inner
                    .merge_pull_request(repo_root, number, head_sha, message)
            },
            |result| match result {
                Ok(PullRequestMergeOutcome::Merged { merge_commit }) => {
                    AuditEffectReceipt::Made(format!("merged as {merge_commit}"))
                }
                Ok(PullRequestMergeOutcome::NotSent { reason }) => {
                    AuditEffectReceipt::NotMade(format!("not sent: {reason}"))
                }
                Ok(PullRequestMergeOutcome::BaseModified { reason })
                | Ok(PullRequestMergeOutcome::Refused { reason }) => {
                    AuditEffectReceipt::NotMade(format!("refused by the forge: {reason}"))
                }
                Err(_) => AuditEffectReceipt::Unknown,
            },
        )?
    }

    fn update_pull_request_branch(
        &self,
        repo_root: &Path,
        number: u64,
        head_branch: &str,
        base_branch: &str,
        expected_head_sha: &str,
    ) -> Result<PullRequestRefreshOutcome, OrbitError> {
        self.store.run_audit_effect(
            AuditEffect::PullRequestRefresh,
            &format!(
                "pull request #{number} branch {head_branch} at {expected_head_sha} onto \
                 {base_branch} in {}",
                repo_root.display()
            ),
            || {
                self.inner.update_pull_request_branch(
                    repo_root,
                    number,
                    head_branch,
                    base_branch,
                    expected_head_sha,
                )
            },
            |result| match result {
                Ok(PullRequestRefreshOutcome::Updated { head_sha }) => {
                    AuditEffectReceipt::Made(format!("head now {head_sha}"))
                }
                Ok(PullRequestRefreshOutcome::AlreadyUpToDate { head_sha }) => {
                    AuditEffectReceipt::NotMade(format!("already up to date at {head_sha}"))
                }
                Ok(PullRequestRefreshOutcome::Conflicting { reason, .. }) => {
                    AuditEffectReceipt::NotMade(format!("would conflict: {reason}"))
                }
                Ok(PullRequestRefreshOutcome::Refused { reason }) => {
                    AuditEffectReceipt::NotMade(format!("refused: {reason}"))
                }
                Ok(PullRequestRefreshOutcome::ClosedAfterRequest { reason }) => {
                    AuditEffectReceipt::Made(format!("accepted by the forge: {reason}"))
                }
                Err(_) => AuditEffectReceipt::Unknown,
            },
        )?
    }

    fn authenticated_login(&self, repo_root: &Path) -> Result<String, OrbitError> {
        self.inner.authenticated_login(repo_root)
    }

    fn close_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
        comment: &str,
    ) -> Result<(), OrbitError> {
        self.store.run_audit_effect(
            AuditEffect::PullRequestClose,
            &format!("pull request #{number} in {}", repo_root.display()),
            || self.inner.close_pull_request(repo_root, number, comment),
            |result| match result {
                Ok(()) => AuditEffectReceipt::Made("the forge answered closed".to_owned()),
                Err(_) => AuditEffectReceipt::Unknown,
            },
        )?
    }

    fn add_pull_request_label(
        &self,
        repo_root: &Path,
        number: u64,
        label: &str,
    ) -> Result<(), OrbitError> {
        self.inner.add_pull_request_label(repo_root, number, label)
    }

    fn remove_pull_request_label(
        &self,
        repo_root: &Path,
        number: u64,
        label: &str,
    ) -> Result<(), OrbitError> {
        self.inner
            .remove_pull_request_label(repo_root, number, label)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn with_env(&self, env: &orbit_common::Env) -> Option<Arc<dyn TaskPrForge>> {
        self.inner
            .with_env(env)
            .map(|forge| Self::wrap(forge, self.store.clone()))
    }
}

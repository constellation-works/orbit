//! Merged evidence for a completion: the delivered outcome, and the strict
//! read-only reconciliation of an ambiguous or in-progress merge reply.

use orbit_common::OrbitError;
use orbit_types::workflow::DeliveryRefusal;
use serde_json::json;

use super::drive::{DeliveredMerge, Delivery};
use super::poll::state::{DriveScope, MergeState, WaitBudget};
use super::reviewed::{ensure_pr_head_is_reviewed, landing_owed_hosted_checks};
use crate::context::HostEnvironment;
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::pr::delivery::{OwedHostedChecks, owed_hosted_checks};
use crate::executor::automation::vcs::pr_answers::answer::{
    PullRequestStatus, RequiredChecksQuota, read_pr_status_final_before,
    read_required_checks_with_policy,
};
use crate::executor::automation::vcs::pr_answers::{DeliveryPin, PrMergeState, classify_pr_state};

/// The poll state a merged outcome is judged and reported from.
pub(super) struct MergeEvidence<'r, 'a, H: ?Sized> {
    pub(super) scope: &'r DriveScope<'a, H>,
    pub(super) budget: &'r WaitBudget,
    pub(super) pin: &'r DeliveryPin,
    pub(super) merge: &'r MergeState,
    pub(super) base_adopted: bool,
    pub(super) stale_head_observations: u32,
}

impl<H: ?Sized> MergeEvidence<'_, '_, H> {
    /// Shared landing evidence and truthful attribution for normal and
    /// reconciled reads.
    pub(super) fn delivered(&self, status: &PullRequestStatus) -> Result<Delivery, OrbitError>
    where
        H: HostEnvironment,
    {
        let scope = self.scope;
        if scope.exact_review_required {
            ensure_pr_head_is_reviewed(
                status,
                scope.pr_number,
                scope.reviewed_head_sha.as_deref(),
            )?;
        }
        let evidence = self.pin.ensure_delivered(status, scope.pr_number)?;
        let landed_commit = status.exact_merge_commit.as_deref();
        let managed_merge = self
            .merge
            .requested_landed_commit
            .as_deref()
            .is_some_and(|requested| Some(requested) == landed_commit);
        if status
            .number_selector
            .as_deref()
            .is_some_and(|number| number != scope.pr_number)
        {
            return Err(OrbitError::DeliveryRefused {
                cause: None,
                refusal: DeliveryRefusal::EvidenceStale,
                message: format!(
                    "the forge did not report the requested pull request #{}",
                    scope.pr_number
                ),
            });
        }
        if !managed_merge {
            if let Some(url) = self.merge.waited_pr_url.as_deref()
                && (status.url.as_deref() != Some(url)
                    || status.number_selector.as_deref() != Some(scope.pr_number)
                    || !status
                        .merged_at
                        .as_deref()
                        .is_some_and(|at| chrono::DateTime::parse_from_rfc3339(at).is_ok())
                    || !landed_commit.is_some_and(orbit_types::plugin::is_full_commit_id))
            {
                return Err(OrbitError::DeliveryRefused {
                    cause: None,
                    refusal: DeliveryRefusal::EvidenceStale,
                    message: format!(
                        "pull request #{} lacks an exact merge for the waiting publication",
                        scope.pr_number
                    ),
                });
            }
            self.verify_external_merge_checks(status)?;
        }
        let preflight_bubblewrap = self
            .merge
            .preflight_bubblewrap
            .as_ref()
            .filter(|preflight| {
                evidence
                    .head_sha()
                    .is_some_and(|head| preflight.matches(scope.pr_number, head))
            })
            .cloned();
        Ok(Delivery::Merged(DeliveredMerge {
            outcome: json!({
                "merged": true,
                "pr_number": scope.pr_number,
                "strategy": self.merge.strategy(),
                "auto_merge_requested": self.merge.auto_merge_requested,
                "waited_seconds": self.budget.waited_seconds,
                "max_wait_seconds": self.budget.max_wait_seconds,
                "poll_interval_seconds": self.budget.poll_interval_seconds,
                "landed_commit": landed_commit,
                "managed_merge": managed_merge,
                "base_modified_refusals": self.merge.base_modified_refusals,
                "stale_head_observations": self.stale_head_observations,
                "reviewed_head_sha": scope.reviewed_head_sha,
                "delivery_evidence": evidence.as_json(),
            }),
            evidence,
            preflight_bubblewrap,
        }))
    }

    /// The failure an inconclusive reconciliation of `diagnostic` retains.
    pub(super) fn reconciliation_error(&self, diagnostic: &str, error: OrbitError) -> OrbitError {
        OrbitError::Execution(format!(
            "pr_complete: could not request {} merge on pull request #{}: {diagnostic}; \
             read-only reconciliation was inconclusive: {error}; the task stays in review",
            self.merge.strategy().unwrap_or("synchronous"),
            self.scope.pr_number,
        ))
    }

    /// The same strict merged evidence for ambiguous and in-progress
    /// replies: one read within the original deadline, accepted only as
    /// MERGED for the same pinned pull request, branches and repository.
    pub(super) fn read_reconciled(
        &self,
        previous: &PullRequestStatus,
    ) -> Result<Option<Delivery>, OrbitError>
    where
        H: HostEnvironment,
    {
        let scope = self.scope;
        let repository = self
            .merge
            .capabilities
            .as_ref()
            .map(|capabilities| capabilities.repository.as_str())
            .ok_or_else(|| OrbitError::Execution("missing repository identity".into()))?;
        let suffix = format!("/{repository}/pull/{}", scope.pr_number);
        if previous.number_selector.as_deref() != Some(scope.pr_number)
            || !previous.url.as_deref().is_some_and(|url| {
                url.strip_suffix(&suffix)
                    .is_some_and(|host| host.starts_with("https://"))
            })
            || self.pin.candidate_sha().is_none()
            || self.pin.head().is_none()
            || input_string_field(scope.input, "base").is_none()
            || previous.base_branch.is_none()
        {
            return Err(OrbitError::Execution(
                "missing or inconsistent pinned PR identity".into(),
            ));
        }
        let status = read_pr_status_final_before(
            scope.host,
            scope.workspace(),
            scope.pr_number,
            self.budget.deadline_ms,
        )?;
        if status.number_selector != previous.number_selector || status.url != previous.url {
            return Err(OrbitError::Execution(
                "PR number or repository URL changed during reconciliation".into(),
            ));
        }
        if !matches!(classify_pr_state(&status), PrMergeState::Merged) {
            return Ok(None);
        }
        if status.state.as_deref() != Some("MERGED")
            || !status
                .merged_at
                .as_deref()
                .is_some_and(|timestamp| chrono::DateTime::parse_from_rfc3339(timestamp).is_ok())
            || !status.exact_merge_commit.as_deref().is_some_and(|sha| {
                matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            || status.base_branch != previous.base_branch
            || status.head_branch != previous.head_branch
        {
            return Err(OrbitError::Execution(
                "reconciliation did not confirm matching MERGED evidence".into(),
            ));
        }
        if !self.base_adopted {
            ensure_pr_head_is_reviewed(
                &status,
                scope.pr_number,
                scope.reviewed_head_sha.as_deref(),
            )?;
        }
        self.delivered(&status).map(Some)
    }

    /// Verify the review's named jobs and, when the worker was waiting for
    /// checks, re-read the complete branch policy on the landed head.
    fn verify_external_merge_checks(&self, status: &PullRequestStatus) -> Result<(), OrbitError>
    where
        H: HostEnvironment,
    {
        let hold = |reason| OrbitError::DeliveryRefused {
            cause: None,
            refusal: DeliveryRefusal::RequirementsUnsatisfied,
            message: format!(
                "pull request #{} merged without passing check evidence: {reason}; \
                 the task stays in review",
                self.scope.pr_number,
            ),
        };
        let owed = landing_owed_hosted_checks(self.scope.input);
        match owed_hosted_checks(status, &owed) {
            OwedHostedChecks::Passed => {}
            OwedHostedChecks::Waiting(names) => return Err(hold(names.join(", "))),
            OwedHostedChecks::Failed(reason) => return Err(hold(reason)),
        }
        if let Some(head) = self
            .pin
            .candidate_sha()
            .filter(|_| self.merge.waited_pr_url.is_some())
        {
            let required = read_required_checks_with_policy(
                self.scope.host,
                self.scope.workspace(),
                self.scope.pr_number,
                RequiredChecksQuota::FinalPass,
                self.budget.observation_budget(),
            )
            .map_err(|error| hold(error.to_string()))?;
            if required.reported_base.as_deref() != self.pin.base()
                || !required.complete_pass(head, false)
            {
                return Err(hold(format!(
                    "required checks on head {head} are incomplete or unverified"
                )));
            }
        }
        Ok(())
    }
}

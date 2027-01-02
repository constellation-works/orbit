//! Before publication and landing, compare fresh observations to the exact
//! evidence they must match. No decision here authorizes a write. Core owns
//! admission and settlement. Delivery owns observation, waits and dispatch.

pub(super) mod deferral;
mod hosted;
pub(super) mod interruption;
pub(super) mod landing;
pub(super) mod light_delivery;
pub(super) mod repair;

use orbit_common::OrbitError;

use super::candidate::{Revision, ValidationRecord};
use super::pr::answer::PullRequestStatus;

pub(super) use hosted::{OwedHostedChecks, OwedHostedChecksComparison, Requirements};

/// One expected candidate. A hosted head check carries no local base pin.
pub(super) struct Gate<'a> {
    pub(super) head: &'a str,
    pub(super) base: Option<&'a str>,
}

impl Gate<'_> {
    /// Validation evidence is descriptive. Omit stale results rather than
    /// presenting them as observations of this run and revision.
    pub(super) fn accepts(&self, run_id: &str, record: &ValidationRecord<'_>) -> bool {
        record.valid
            && record.run_id == run_id
            && record.tested.head == self.head
            && Some(record.tested.base) == self.base
    }

    /// Check a local publication against the settled review.
    pub(super) fn evaluate(&self, candidate: Revision<'_>) -> Result<(), OrbitError> {
        let reviewed_head = self.head;
        let Revision {
            head: head_sha,
            base: base_sha,
        } = candidate;
        if head_sha != reviewed_head {
            return Err(OrbitError::Execution(format!(
                "review_gate_stale: checked-out head {head_sha} is not the reviewed candidate \
                 {reviewed_head}; the gate must settle the current candidate before a PR is opened"
            )));
        }
        if let Some(reviewed_base) = self.base
            && reviewed_base != base_sha
        {
            return Err(OrbitError::Execution(format!(
                "review_gate_stale: base {base_sha} is not the reviewed base {reviewed_base}; a \
                 candidate rebased onto a different base needs a fresh review"
            )));
        }
        Ok(())
    }

    /// A missing or changed head cannot carry an earlier review forward.
    pub(super) fn verify_hosted(
        &self,
        pr_number: &str,
        status: &PullRequestStatus,
    ) -> Result<(), OrbitError> {
        let reviewed = self.head;
        let reported = status.head_sha.as_deref().ok_or_else(|| {
            OrbitError::Execution(format!(
                "review_gate_stale: pull request #{pr_number} did not report its head commit, so \
                 the reviewed candidate {reviewed} cannot be pinned before merging; the task stays \
                 in review"
            ))
        })?;
        if reported != reviewed {
            return Err(OrbitError::Execution(format!(
                "review_gate_stale: pull request #{pr_number} head {reported} is not the reviewed \
                 candidate {reviewed}; later revisions need a fresh review before managed \
                 completion, so the task stays in review"
            )));
        }
        Ok(())
    }
}

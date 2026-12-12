//! Pending-check poll cadence for landing and the review-left check watch.
//!
//! The configured poll interval is the base. While every required check stays
//! pending and the observation is unchanged, each later sleep doubles until
//! the cap: 120 seconds, or the base when the base is already longer, and
//! never above the existing 10-minute poll maximum. A check-status, head,
//! base-tip or review-decision change, and any wait that is not a pending
//! check wait, sleeps the base interval again. A sleep is never longer than
//! the time remaining until the caller's deadline.

use crate::executor::automation::vcs::pr_answers::answers::{PullRequestStatus, ReviewDecision};
use crate::executor::automation::vcs::pr_answers::check_run::CommitCheckRuns;

/// Cap for an unchanged pending-check wait, in seconds.
const PENDING_POLL_BACKOFF_CAP_SECONDS: u64 = 120;

/// Same ceiling as the landing and review-watch poll interval.
const PENDING_POLL_BACKOFF_MAX_SECONDS: u64 = 10 * 60;

/// One check's name and provider status, compared across polls.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct CheckPollState {
    name: String,
    status: String,
    conclusion: String,
}

impl CheckPollState {
    fn from_identity((name, status, conclusion): (String, String, String)) -> Self {
        Self {
            name,
            status,
            conclusion,
        }
    }
}

/// What one poll saw, for deciding whether the next wait may back off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingPollObservation {
    head_sha: String,
    /// Absent when this read does not report a base tip. An absent tip does
    /// not erase a tip the previous read reported.
    base_sha: Option<String>,
    /// Absent when this read does not report a review decision.
    review: Option<String>,
    checks: Vec<CheckPollState>,
}

impl PendingPollObservation {
    /// A full pull-request observation. `required` overwrites a rollup entry
    /// of the same name so a required-check status change is visible even
    /// when the rollup lags it, and adds a required check the rollup omitted.
    pub(super) fn from_status(
        status: &PullRequestStatus,
        base_sha: Option<String>,
        required: &[(String, String, String)],
    ) -> Self {
        let mut checks = status
            .status_checks
            .iter()
            .flatten()
            .filter_map(|check| check.poll_identity())
            .map(CheckPollState::from_identity)
            .collect::<Vec<_>>();
        for identity in required {
            let state = CheckPollState::from_identity(identity.clone());
            if let Some(existing) = checks.iter_mut().find(|check| check.name == state.name) {
                *existing = state;
            } else {
                checks.push(state);
            }
        }
        Self::from_parts(
            status.head_sha.clone().unwrap_or_default(),
            base_sha,
            Some(review_token(&status.review_decision)),
            checks,
        )
    }

    /// A cheap check-runs read. It has no base tip and no review decision;
    /// those stay as the last full read reported them.
    pub(super) fn from_check_runs(head_sha: &str, runs: &CommitCheckRuns) -> Self {
        let checks = runs
            .poll_identities()
            .into_iter()
            .map(CheckPollState::from_identity)
            .collect();
        Self::from_parts(head_sha.to_string(), None, None, checks)
    }

    fn from_parts(
        head_sha: String,
        base_sha: Option<String>,
        review: Option<String>,
        mut checks: Vec<CheckPollState>,
    ) -> Self {
        checks.sort();
        checks.dedup();
        Self {
            head_sha,
            base_sha: base_sha.filter(|sha| !sha.is_empty()),
            review,
            checks,
        }
    }

    /// Same head and check set. A base tip or review decision counts only
    /// when this observation reports one and a previous observation reported
    /// a different one.
    fn matches(&self, next: &Self) -> bool {
        if self.head_sha != next.head_sha || self.checks != next.checks {
            return false;
        }
        if let Some(base) = &next.base_sha
            && self.base_sha.as_ref().is_some_and(|known| known != base)
        {
            return false;
        }
        if let Some(review) = &next.review
            && self.review.as_ref().is_some_and(|known| known != review)
        {
            return false;
        }
        true
    }

    fn absorb(&mut self, next: &Self) {
        self.head_sha.clone_from(&next.head_sha);
        self.checks.clone_from(&next.checks);
        if next.base_sha.is_some() {
            self.base_sha.clone_from(&next.base_sha);
        }
        if next.review.is_some() {
            self.review.clone_from(&next.review);
        }
    }
}

/// Doubling wait for an unchanged pending-check poll.
pub(super) struct PendingPollCadence {
    base_ms: u64,
    cap_ms: u64,
    next_ms: u64,
    last: Option<PendingPollObservation>,
}

impl PendingPollCadence {
    /// `base_seconds` is the configured poll interval, already inside the
    /// landing minimum and maximum.
    pub(super) fn new(base_seconds: u64) -> Self {
        let cap_seconds = base_seconds.clamp(
            PENDING_POLL_BACKOFF_CAP_SECONDS,
            PENDING_POLL_BACKOFF_MAX_SECONDS,
        );
        let base_ms = base_seconds.saturating_mul(1000);
        Self {
            base_ms,
            cap_ms: cap_seconds.saturating_mul(1000),
            next_ms: base_ms,
            last: None,
        }
    }

    /// Milliseconds to sleep now. Never longer than `remaining_ms`.
    ///
    /// `Some` is an observation where every required check is still pending.
    /// An observation equal to the previous one doubles the following sleep,
    /// up to the cap. `None`, or any change, makes this sleep the base
    /// interval.
    pub(super) fn sleep_ms(
        &mut self,
        remaining_ms: u64,
        observation: Option<&PendingPollObservation>,
    ) -> u64 {
        let unchanged = observation
            .zip(self.last.as_ref())
            .is_some_and(|(next, previous)| previous.matches(next));
        if !unchanged {
            self.next_ms = self.base_ms;
        }
        let delay_ms = self.next_ms.min(remaining_ms);
        if unchanged {
            self.next_ms = self.next_ms.saturating_mul(2).min(self.cap_ms);
            if let (Some(previous), Some(next)) = (self.last.as_mut(), observation) {
                previous.absorb(next);
            }
        } else if let Some(next) = observation {
            self.next_ms = self.base_ms.saturating_mul(2).min(self.cap_ms);
            self.last = Some(next.clone());
        } else {
            self.next_ms = self.base_ms;
            self.last = None;
        }
        delay_ms
    }
}

fn review_token(decision: &ReviewDecision) -> String {
    match decision {
        ReviewDecision::NotApplicable => "not_applicable".to_string(),
        ReviewDecision::Approved => "approved".to_string(),
        ReviewDecision::ReviewRequired => "review_required".to_string(),
        ReviewDecision::ChangesRequested => "changes_requested".to_string(),
        ReviewDecision::Other(spelling) => format!("other:{spelling}"),
        ReviewDecision::Unavailable => "unavailable".to_string(),
    }
}

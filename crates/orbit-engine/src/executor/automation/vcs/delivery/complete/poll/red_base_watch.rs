//! The cheap wait on a red base.
//!
//! Proving that a failure is the base's own reads the workflow runs and jobs
//! of the head, of the base tip and of up to eight commits behind it. Reading
//! all of that on every poll spends an hour's API quota in minutes. While a
//! hold stands, a poll instead compares what it can see cheaply with what the
//! poll that proved the hold saw: the pull request (GraphQL), the base tip
//! (Git) and the tip's results for the failed checks (one core read).
//!
//! An unchanged comparison only waits. It never clears the hold, and no merge,
//! base refresh or repair follows from it: any difference, anything that could
//! not be read, and every [`REREAD_AFTER_MS`] sends the same poll through the
//! full evidence path.

use orbit_common::OrbitError;

use super::state::PollDriver;
use crate::context::HostEnvironment;
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::candidate::PrBase;
use crate::executor::automation::vcs::checks;
use crate::executor::automation::vcs::delivery::auto_fix;
use crate::executor::automation::vcs::delivery::poll_cadence::PendingPollObservation;
use crate::executor::automation::vcs::operations::completion_deadline::now_ms;
use crate::executor::automation::vcs::pr::answer::{CheckState, PullRequestStatus, ReviewDecision};
use crate::executor::automation::vcs::pr::{CommitCheckRun, read_commit_check_runs};

/// The longest a hold stands on one full read. It bounds what the comparison
/// cannot see, such as a rerun on a commit behind the tip.
const REREAD_AFTER_MS: u64 = 10 * 60 * 1000;

/// What one poll sees of a held pull request and its base without reading
/// workflow runs, jobs or logs.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct RedBaseSight {
    head_sha: String,
    base_branch: Option<String>,
    state: Option<String>,
    merge_state: Option<String>,
    is_draft: bool,
    auto_merge_enabled: Option<bool>,
    review: ReviewDecision,
    /// Every check on the head: name, status and conclusion.
    head_checks: Vec<(String, String, String)>,
    tip: String,
    /// The tip's latest runs of the checks that failed on the head.
    tip_checks: Vec<CommitCheckRun>,
}

impl RedBaseSight {
    /// Whether the tip passes every check that failed on the head. The hold
    /// is then about to end, so such a tip is always read in full.
    fn tip_passes(&self, failed: &[(Option<String>, String)]) -> bool {
        failed.iter().all(|(_, name)| {
            self.tip_checks
                .iter()
                .any(|run| run.name == *name && run.state == Some(CheckState::Passed))
        })
    }
}

/// A red-base hold the last full read established.
pub(in crate::executor::automation::vcs::delivery::complete) struct RedBaseHold {
    reason: String,
    /// What the poll saw just before it read that evidence. Absent for the
    /// first hold: the next poll then looks first and reads in full once more,
    /// so a change between the evidence and the look cannot be missed.
    sight: Option<RedBaseSight>,
    read_at_ms: u64,
}

impl RedBaseHold {
    pub(super) fn new(reason: String, sight: Option<RedBaseSight>) -> Result<Self, OrbitError> {
        Ok(Self {
            reason,
            sight,
            read_at_ms: now_ms()?,
        })
    }

    pub(super) fn reread_at_ms(&self) -> u64 {
        self.read_at_ms.saturating_add(REREAD_AFTER_MS)
    }
}

impl<'a, H: ?Sized> PollDriver<'a, H> {
    /// Look at the held pull request and its base. `None` without a hold, or
    /// when any part could not be read for certain.
    pub(super) fn red_base_sight(&self, status: &PullRequestStatus) -> Option<RedBaseSight>
    where
        H: HostEnvironment,
    {
        self.checks.red_base_hold.as_ref()?;
        let scope = &self.scope;
        let failed = checks::failed_checks(status);
        let head_sha = status.head_sha.clone()?;
        let head_checks = status.status_checks.as_ref()?;
        if failed.is_empty() {
            return None;
        }
        let base = input_string_field(scope.input, "base")?;
        let PrBase { tip, .. } =
            auto_fix::resolve_base(scope.host, scope.workspace(), scope.input, &base, None).ok()?;
        let runs = read_commit_check_runs(
            &scope.observation.pull_requests,
            scope.workspace(),
            &tip,
            self.budget.observation_budget(),
        )
        .inspect_err(|error| {
            tracing::warn!(
                pr_number = scope.pr_number,
                tip,
                %error,
                "pr_complete: the base tip's check runs could not be read; the hold is read in full"
            );
        })
        .ok()
        .filter(|runs| !runs.stale_head)?;
        let mut head_checks = head_checks
            .iter()
            .filter_map(|check| check.poll_identity())
            .collect::<Vec<_>>();
        head_checks.sort();
        let mut tip_checks = runs
            .check_runs
            .into_iter()
            .filter(|run| failed.iter().any(|(_, name)| *name == run.name))
            .collect::<Vec<_>>();
        tip_checks.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        Some(RedBaseSight {
            head_sha,
            base_branch: status.base_branch.clone(),
            state: status.state.clone(),
            merge_state: status.merge_state_status.clone(),
            is_draft: status.is_draft,
            auto_merge_enabled: status.auto_merge_enabled,
            review: status.review_decision.clone(),
            head_checks,
            tip,
            tip_checks,
        })
    }

    /// The reason to keep waiting, with what the wait may back off on, when
    /// this poll sees exactly what the hold was proven on.
    pub(super) fn unchanged_red_base(
        &self,
        status: &PullRequestStatus,
        sight: Option<&RedBaseSight>,
    ) -> Result<Option<(String, PendingPollObservation)>, OrbitError> {
        let (Some(hold), Some(sight)) = (self.checks.red_base_hold.as_ref(), sight) else {
            return Ok(None);
        };
        if self.merge.requested()
            || hold.sight.as_ref() != Some(sight)
            || sight.tip_passes(&checks::failed_checks(status))
            || now_ms()?.saturating_sub(hold.read_at_ms) >= REREAD_AFTER_MS
        {
            return Ok(None);
        }
        let seen = PendingPollObservation::from_status(status, Some(sight.tip.clone()), &[]);
        Ok(Some((hold.reason.clone(), seen)))
    }
}

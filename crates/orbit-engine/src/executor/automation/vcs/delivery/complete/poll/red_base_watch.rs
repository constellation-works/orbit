//! The cheap wait on a red base.
//!
//! Proving that a failure is the base's own reads the workflow runs and jobs
//! of the head, of the base tip and of up to eight commits behind it. Reading
//! all of that on every poll spends an hour's API quota in minutes. While a
//! hold stands, a poll instead compares what it can see cheaply with what the
//! poll that proved the hold saw: the pull request and its GraphQL rollup
//! (without falling back to the multi-call REST rollup), the base tip (Git)
//! and the tip's results for the failed checks. That is one core read, filtered
//! by name, when one check failed. When several failed no single filter covers
//! them, so it is one core read for each hundred check runs on the tip.
//!
//! An unchanged comparison only waits. It never clears the hold, and no merge,
//! base refresh or repair follows from it: any difference, anything that could
//! not be read, a head-moved or truncated answer, and every
//! [`REREAD_AFTER_MS`] sends the same poll through the full evidence path.
//!
//! A hold for another pull request's repair of the same failure waits the same
//! way. Its leader's task and run are read instead of taking a passing base as
//! its end: that base can pass the check all along, because the failure is in
//! what both heads carry and not in what the base last ran.

use orbit_common::OrbitError;
use orbit_types::workflow::{PrAutoFixLeadState, PrAutoFixLeadingRepair};

use super::state::PollDriver;
use crate::context::{HostEnvironment, RunLifecycle};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::candidate::PrBase;
use crate::executor::automation::vcs::checks;
use crate::executor::automation::vcs::delivery::auto_fix;
use crate::executor::automation::vcs::delivery::poll_cadence::PendingPollObservation;
use crate::executor::automation::vcs::operations::completion_deadline::now_ms;
use crate::executor::automation::vcs::pr::answer::{
    CheckState, PullRequestStatus, ReviewDecision, StatusCheck,
};
use crate::executor::automation::vcs::pr::{
    CommitCheckRun, HoldStatus, read_commit_check_runs, read_named_commit_check_runs,
};

/// The longest a hold stands on one full read. It bounds what the comparison
/// cannot see, such as a run that finishes on a commit behind the tip or a head check
/// change while GraphQL cannot serve the rollup.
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
    /// Distinct sorted names of the checks that failed on the head.
    failed_names: Vec<String>,
    pub(super) tip: String,
    /// The tip's latest runs of the checks that failed on the head.
    tip_checks: Vec<CommitCheckRun>,
}

impl RedBaseSight {
    fn metadata_matches(&self, status: &PullRequestStatus) -> bool {
        status.state.as_deref() == Some("OPEN")
            && status.head_sha.as_deref() == Some(self.head_sha.as_str())
            && self.base_branch == status.base_branch
            && self.state == status.state
            && self.merge_state == status.merge_state_status
            && self.is_draft == status.is_draft
            && self.auto_merge_enabled == status.auto_merge_enabled
            && self.review == status.review_decision
    }
}

/// Outcome of probing an established red-base hold before reading full status.
pub(super) enum HoldPoll {
    /// No hold is eligible for a cheap probe; run the full status read.
    Inactive,
    /// The hold stands unchanged; keep waiting with this backoff observation.
    Unchanged {
        reason: String,
        seen: PendingPollObservation,
    },
    /// Leave the cheap hold and read full evidence. `status` is reused only
    /// when its GraphQL rollup was complete without REST fallback.
    ReadFull {
        status: Option<Box<PullRequestStatus>>,
        sight: Option<RedBaseSight>,
    },
}

/// A red-base hold the last full read established.
pub(in crate::executor::automation::vcs::delivery::complete) struct RedBaseHold {
    reason: String,
    /// The repair of another pull request this hold waits for, if that and
    /// not the base is what it waits for.
    leader: Option<PrAutoFixLeadingRepair>,
    /// What the poll saw just before it read that evidence. Absent for the
    /// first hold: the next poll then looks first and reads in full once more,
    /// so a change between the evidence and the look cannot be missed.
    sight: Option<RedBaseSight>,
    /// Backoff observation captured with `sight`, reused when GraphQL defers
    /// the head rollup without a REST fallback.
    observation: Option<PendingPollObservation>,
    read_at_ms: u64,
}

impl RedBaseHold {
    pub(super) fn new(
        reason: String,
        leader: Option<PrAutoFixLeadingRepair>,
        sight: Option<RedBaseSight>,
        observation: Option<PendingPollObservation>,
    ) -> Result<Self, OrbitError> {
        Ok(Self {
            reason,
            leader,
            sight,
            observation,
            read_at_ms: now_ms()?,
        })
    }

    pub(super) fn reread_at_ms(&self) -> u64 {
        self.read_at_ms.saturating_add(REREAD_AFTER_MS)
    }

    /// Whether the tip passes every check that failed on the head. A red-base
    /// hold is then about to end, so such a tip is always read in full.
    fn ended_by_tip(&self, tip_checks: &[CommitCheckRun], failed_names: &[String]) -> bool {
        self.leader.is_none() && tip_passes_names(tip_checks, failed_names)
    }

    /// Whether the repair this hold waits for, if any, still runs. A leader
    /// that cannot be read is not known to, and is then read in full.
    fn leader_repairs<H: RunLifecycle + ?Sized>(&self, host: &H) -> bool {
        self.leader.as_ref().is_none_or(|leader| {
            let task = host.get_task(&leader.task_id).ok().map(|task| task.status);
            let run = host.job_run_state(&leader.run_id).ok().flatten();
            PrAutoFixLeadState::of(task, run) == PrAutoFixLeadState::Repairing
        })
    }

    fn can_probe(&self, merge_requested: bool) -> Result<bool, OrbitError> {
        Ok(self.sight.is_some() && !merge_requested && now_ms()? < self.reread_at_ms())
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
        let failed = checks::failed_checks(status);
        let head_sha = status.head_sha.clone()?;
        let head_checks = status.status_checks.as_deref()?;
        let failed_names = failed_check_names(&failed);
        if failed_names.is_empty() {
            return None;
        }
        let (tip, tip_checks) = self.read_base_tip_checks(&failed_names)?;
        Some(RedBaseSight {
            head_sha,
            base_branch: status.base_branch.clone(),
            state: status.state.clone(),
            merge_state: status.merge_state_status.clone(),
            is_draft: status.is_draft,
            auto_merge_enabled: status.auto_merge_enabled,
            review: status.review_decision.clone(),
            head_checks: sorted_head_checks(head_checks),
            failed_names,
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
    ) -> Result<Option<(String, PendingPollObservation)>, OrbitError>
    where
        H: RunLifecycle,
    {
        let (Some(hold), Some(sight)) = (self.checks.red_base_hold.as_ref(), sight) else {
            return Ok(None);
        };
        if self.merge.requested()
            || hold.sight.as_ref() != Some(sight)
            || hold.ended_by_tip(&sight.tip_checks, &sight.failed_names)
            || !hold.leader_repairs(self.scope.host)
            || now_ms()? >= hold.reread_at_ms()
        {
            return Ok(None);
        }
        let seen = PendingPollObservation::from_status(status, Some(sight.tip.clone()), &[]);
        Ok(Some((hold.reason.clone(), seen)))
    }

    /// Read the base tip's latest check runs for `failed_names`: one filtered
    /// REST page for one name, every page of the listing for several.
    fn read_base_tip_checks(&self, failed_names: &[String]) -> Option<(String, Vec<CommitCheckRun>)>
    where
        H: HostEnvironment,
    {
        let scope = &self.scope;
        let base = input_string_field(scope.input, "base")?;
        let PrBase { tip, .. } =
            auto_fix::resolve_base(scope.host, scope.workspace(), scope.input, &base, None).ok()?;
        let view = &scope.observation.pull_requests;
        let deadline = self.budget.observation_budget();
        let runs = match failed_names {
            [name] => read_named_commit_check_runs(view, scope.workspace(), &tip, name, deadline),
            _ => read_commit_check_runs(view, scope.workspace(), &tip, deadline),
        }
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
        let mut tip_checks = runs
            .check_runs
            .into_iter()
            .filter(|run| failed_names.iter().any(|name| name == &run.name))
            .collect::<Vec<_>>();
        tip_checks.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        Some((tip, tip_checks))
    }

    /// Probe an established red-base hold without falling back to the REST
    /// head rollup.
    pub(super) fn poll_red_base_hold(&mut self) -> Result<HoldPoll, OrbitError>
    where
        H: RunLifecycle + HostEnvironment,
    {
        let (reason, can_probe) = match self.checks.red_base_hold.as_ref() {
            Some(hold) => (hold.reason.clone(), hold.can_probe(self.merge.requested())?),
            None => return Ok(HoldPoll::Inactive),
        };
        if !can_probe {
            return Ok(HoldPoll::Inactive);
        }
        if self
            .checks
            .red_base_hold
            .as_ref()
            .is_some_and(|hold| !hold.leader_repairs(self.scope.host))
        {
            return Ok(HoldPoll::ReadFull {
                status: None,
                sight: None,
            });
        }
        self.budget.catch_up()?;
        self.mutated = self.merge.requested() || self.refresh.attempted();
        let scope = &self.scope;
        let answer = scope
            .observation
            .pull_requests
            .hold_status(
                scope.workspace(),
                scope.pr_number,
                self.budget.observation_budget(),
            )
            .map_err(|error| self.context().observation_error(error))?;
        let Some(hold) = self.checks.red_base_hold.as_ref() else {
            return Ok(HoldPoll::Inactive);
        };
        let Some(hold_sight) = hold.sight.as_ref() else {
            return Ok(HoldPoll::Inactive);
        };
        match answer {
            HoldStatus::HeadMoved => Ok(HoldPoll::ReadFull {
                status: None,
                sight: None,
            }),
            HoldStatus::Ready(status) => {
                if !hold_sight.metadata_matches(&status) {
                    let reusable = status.status_checks.is_some().then(|| Box::new(status));
                    return Ok(HoldPoll::ReadFull {
                        status: reusable,
                        sight: None,
                    });
                }
                let Some(raw_checks) = status.status_checks.as_deref() else {
                    return Ok(HoldPoll::ReadFull {
                        status: None,
                        sight: None,
                    });
                };
                let head_checks = sorted_head_checks(raw_checks);
                let failed_names = failed_check_names(&checks::failed_checks(&status));
                if failed_names.is_empty()
                    || head_checks != hold_sight.head_checks
                    || failed_names != hold_sight.failed_names
                {
                    return Ok(HoldPoll::ReadFull {
                        status: Some(Box::new(status)),
                        sight: None,
                    });
                }
                let Some((tip, tip_checks)) = self.read_base_tip_checks(&failed_names) else {
                    return Ok(HoldPoll::ReadFull {
                        status: Some(Box::new(status)),
                        sight: None,
                    });
                };
                let sight = RedBaseSight {
                    head_sha: hold_sight.head_sha.clone(),
                    base_branch: status.base_branch.clone(),
                    state: status.state.clone(),
                    merge_state: status.merge_state_status.clone(),
                    is_draft: status.is_draft,
                    auto_merge_enabled: status.auto_merge_enabled,
                    review: status.review_decision.clone(),
                    head_checks,
                    failed_names,
                    tip,
                    tip_checks,
                };
                if &sight != hold_sight || hold.ended_by_tip(&sight.tip_checks, &sight.failed_names)
                {
                    return Ok(HoldPoll::ReadFull {
                        status: Some(Box::new(status)),
                        sight: Some(sight),
                    });
                }
                let seen = PendingPollObservation::from_status(&status, Some(sight.tip), &[]);
                Ok(HoldPoll::Unchanged { reason, seen })
            }
            HoldStatus::RollupUnavailable(status) => {
                if !hold_sight.metadata_matches(&status) {
                    return Ok(HoldPoll::ReadFull {
                        status: None,
                        sight: None,
                    });
                }
                let Some((tip, tip_checks)) = self.read_base_tip_checks(&hold_sight.failed_names)
                else {
                    return Ok(HoldPoll::ReadFull {
                        status: None,
                        sight: None,
                    });
                };
                if tip != hold_sight.tip
                    || tip_checks != hold_sight.tip_checks
                    || hold.ended_by_tip(&tip_checks, &hold_sight.failed_names)
                {
                    return Ok(HoldPoll::ReadFull {
                        status: None,
                        sight: None,
                    });
                }
                let seen = hold.observation.clone().unwrap_or_else(|| {
                    PendingPollObservation::from_status(&status, Some(tip), &[])
                });
                Ok(HoldPoll::Unchanged { reason, seen })
            }
        }
    }
}

fn failed_check_names(failed: &[(Option<String>, String)]) -> Vec<String> {
    let mut names = failed
        .iter()
        .map(|(_, name)| name.clone())
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    names
}

fn sorted_head_checks(checks: &[StatusCheck]) -> Vec<(String, String, String)> {
    let mut identities = checks
        .iter()
        .filter_map(|check| check.poll_identity())
        .collect::<Vec<_>>();
    identities.sort();
    identities
}

fn tip_passes_names(tip_checks: &[CommitCheckRun], failed_names: &[String]) -> bool {
    !failed_names.is_empty()
        && failed_names.iter().all(|name| {
            tip_checks
                .iter()
                .any(|run| run.name == *name && run.state == Some(CheckState::Passed))
        })
}

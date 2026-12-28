//! The read-only view of one poll that its steps share: how a provider read
//! fails, how a throttled read defers to a repoll, and the red-base step.

use orbit_common::OrbitError;
use orbit_types::workflow::PrAutoFixBaseRed;
use std::time::Duration;

use super::state::{DriveScope, MergeState, RedBaseStep, WaitBudget};
use crate::context::retry_wait::fixed_wait as sleep;
use crate::context::{HostEnvironment, RunLifecycle};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::candidate::PrBase;
use crate::executor::automation::vcs::checks::{CheckReadGap, DeferredLogRead};
use crate::executor::automation::vcs::delivery::auto_fix::{
    self, AutoFix, defer_throttled_read, red_base_wait, stopped,
};
use crate::executor::automation::vcs::delivery::complete::mutation::{
    base_read_failure, observation_failure,
};
use crate::executor::automation::vcs::delivery::gate::LostBaseRead;
use crate::executor::automation::vcs::pr::answer::PullRequestStatus;

/// The drive scope and budget of one poll, with whether its reads follow a
/// merge request or any mutation by this completion.
pub(in crate::executor::automation::vcs::delivery::complete) struct PollContext<'r, 'a, H: ?Sized> {
    pub(in crate::executor::automation::vcs::delivery::complete) scope: &'r DriveScope<'a, H>,
    pub(in crate::executor::automation::vcs::delivery::complete) budget: &'r WaitBudget,
    merge_requested: bool,
    mutated: bool,
}

impl<'r, 'a, H: ?Sized> PollContext<'r, 'a, H> {
    pub(in crate::executor::automation::vcs::delivery::complete) fn new(
        scope: &'r DriveScope<'a, H>,
        budget: &'r WaitBudget,
        merge: &MergeState,
        mutated: bool,
    ) -> Self {
        Self {
            scope,
            budget,
            merge_requested: merge.requested(),
            mutated,
        }
    }

    /// A provider read failure under this poll's observation semantics.
    pub(in crate::executor::automation::vcs::delivery::complete) fn observation_error(
        &self,
        error: OrbitError,
    ) -> OrbitError
    where
        H: RunLifecycle,
    {
        observation_failure(
            self.scope.host,
            self.scope.input,
            self.merge_requested,
            self.budget.observation_budget(),
            error,
        )
    }

    /// The failure of a last base read that transport or quota lost.
    pub(in crate::executor::automation::vcs::delivery::complete) fn base_read_error(
        &self,
        lost: LostBaseRead,
    ) -> OrbitError
    where
        H: RunLifecycle,
    {
        base_read_failure(
            self.scope.host,
            self.scope.input,
            self.scope.auto_fix.is_some(),
            self.merge_requested,
            self.budget.observation_budget(),
            lost,
        )
    }

    /// Defer a throttled read and sleep for its wait; the caller repolls
    /// with its own flow enum.
    pub(in crate::executor::automation::vcs::delivery::complete) fn repoll_after_throttled_read(
        &self,
        auto_fix: &AutoFix,
        deferred: &DeferredLogRead,
    ) -> Result<(), OrbitError>
    where
        H: RunLifecycle,
    {
        let wait_ms = defer_throttled_read(
            self.scope.host,
            auto_fix,
            self.scope.pr_number,
            deferred,
            self.budget.observation_budget(),
            self.mutated,
        )?;
        sleep(Duration::from_millis(wait_ms));
        Ok(())
    }

    /// The shared red-base step: classify `failed` against the base,
    /// record an inherited hold, and defer a throttled read for a repoll.
    pub(in crate::executor::automation::vcs::delivery::complete) fn red_base_step(
        &self,
        auto_fix: &AutoFix,
        status: &PullRequestStatus,
        failed: &[(Option<String>, String)],
    ) -> Result<RedBaseStep, OrbitError>
    where
        H: RunLifecycle + HostEnvironment,
    {
        let scope = self.scope;
        let reason = match red_base_wait(
            scope.host,
            scope.pull(auto_fix, status),
            failed,
            self.budget.observation_budget(),
        ) {
            Ok(reason) => reason,
            Err(auto_fix::RequiredCheckGap::Stop(error)) => return Err(error),
            Err(auto_fix::RequiredCheckGap::Read(CheckReadGap::Unavailable(reason))) => {
                return Err(stopped(scope.pr_number, &reason));
            }
            Err(auto_fix::RequiredCheckGap::Read(CheckReadGap::Deferred(deferred))) => {
                self.repoll_after_throttled_read(auto_fix, &deferred)?;
                return Ok(RedBaseStep::Deferred);
            }
        };
        let Some((reason, evidence)) = reason else {
            return Ok(RedBaseStep::Clear);
        };
        let mut record = match evidence {
            Some(record) => record,
            None => PrAutoFixBaseRed::for_failed_head(
                status
                    .head_sha
                    .clone()
                    .ok_or_else(|| stopped(scope.pr_number, "missing failed head"))?,
                reason.clone(),
            ),
        };
        if record.landed_base.is_none()
            && let Some(base) = input_string_field(scope.input, "base")
            && let Ok(PrBase { branch, tip, .. }) =
                auto_fix::resolve_base(scope.host, scope.workspace(), scope.input, &base, None)
        {
            record.landed_base = Some(tip);
            record.base_branch = Some(branch);
        }
        auto_fix::record_base_red(scope.host, auto_fix, &record)?;
        Ok(RedBaseStep::Red(reason))
    }
}

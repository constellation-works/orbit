//! Preparing, validating and publishing a green-base merge during PR completion.

use orbit_common::OrbitError;
use orbit_types::workflow::handoff::HandoffCandidate;
use orbit_types::workflow::{DeliveryRefusal, PrAutoFixBlocker, PrAutoFixSharedRepairHold};
use serde_json::{Value, json};
use std::path::Path;

use super::mutation::record_completion_mutation;
use super::poll::state::{DriveScope, WaitBudget};
use crate::context::{HostEnvironment, Recovery, ReviewGate, RunLifecycle, VcsEnvironment};
use crate::executor::automation::vcs::candidate::{
    BaseMerge, Repair, push_batch_changes, refreshed_base_tip, remote_branch_sha,
    require_clean_checkout,
};
use crate::executor::automation::vcs::checks::BaseTipOutcome;
use crate::executor::automation::vcs::delivery::auto_fix::{
    AutoFix, hold_auto_fix_stop, record_landed_repair, record_published_repair,
    reserve_base_refresh, stopped,
};
use crate::executor::automation::vcs::delivery::complete::observation::Observation;
use crate::executor::automation::vcs::pr::DeliveryPin;
use crate::executor::automation::vcs::pr::StatusQuery;
use crate::executor::automation::vcs::pr::answer::PullRequestStatus;
use crate::executor::automation::vcs::worktree::{
    commit_at, commit_tree, commit_with_parents, head_commit, is_contained_in,
};

/// The pinned identities and refs for one base refresh.
struct RefreshContext<'a> {
    workspace_path: &'a str,
    pr_number: &'a str,
    source_branch: &'a str,
    base_branch: &'a str,
    base_ref: &'a str,
    previous_head: &'a str,
    base_head: &'a str,
}

impl RefreshContext<'_> {
    fn review_checkpoint(&self, head: &str) -> Value {
        json!({
            "head": self.source_branch,
            "head_sha": head,
            "head_sha_before": self.previous_head,
            "remote_sha_before": self.previous_head,
            "base": self.base_branch,
            "base_ref": self.base_ref,
            "base_sha": self.base_head,
            "rewritten": false,
            "auto_fix": true,
        })
    }
}

enum BaseRefresh {
    AlreadyUpToDate,
    Conflicting,
    Validated(String),
}

/// How a landed check repair's base refresh ended.
pub(super) enum LandedRefresh {
    /// Merging the base conflicts; the conflict path takes the head.
    Conflicting,
    /// The head already carries the base; repair the failed checks instead.
    AlreadyUpToDate,
    /// A reviewed candidate's validated merge, to review before publishing.
    ForReview(Value),
    /// The validated merge was published as this head.
    Published(String),
    /// The pull request's base update is spent or already reserved, for this
    /// reason; nothing was merged.
    NotReserved(String),
}

/// Why a failed head is refreshed onto `tip` of `branch`.
pub(super) struct LandedEvidence {
    record: Value,
    tip: String,
    branch: String,
    /// The head waited for another pull request's repair, and can be repaired
    /// on its own when it cannot be refreshed.
    pub(super) shared_repair: bool,
}

impl LandedEvidence {
    /// The evidence of a landed shared repair: the base tip read now, which
    /// contains it. `None` when the held head already contains that tip.
    pub(super) fn of_shared_repair<H>(
        scope: &DriveScope<'_, H>,
        hold: &PrAutoFixSharedRepairHold,
    ) -> Result<Option<Self>, OrbitError>
    where
        H: HostEnvironment + ?Sized,
    {
        let env = &scope.host.run_settings().execution.delivery;
        let workspace = scope.workspace();
        let base = refreshed_base_tip(env, workspace, scope.input, &hold.base_branch)?;
        if is_contained_in(env, workspace, &base.commit, &hold.failed_head)? {
            return Ok(None);
        }
        Ok(Some(Self {
            record: json!({
                "failed_head": hold.failed_head,
                "landed_base": base.commit,
                "base_branch": hold.base_branch,
                "source": "shared_repair",
                "leader": hold.leader,
                "checks": hold.checks,
                "path": "base_refresh",
            }),
            tip: base.commit,
            branch: hold.base_branch.clone(),
            shared_repair: true,
        }))
    }
}

impl From<&BaseTipOutcome> for LandedEvidence {
    fn from(outcome: &BaseTipOutcome) -> Self {
        Self {
            record: outcome.to_json(),
            tip: outcome.tip().to_string(),
            branch: outcome.branch().to_string(),
            shared_repair: false,
        }
    }
}

/// Confirm the prepared head has exactly the two parents and tree we checked.
fn verify_refresh(
    env: &dyn VcsEnvironment,
    refresh: &RefreshContext<'_>,
    refreshed_head: &str,
    merged_tree: &str,
) -> Result<(), OrbitError> {
    let workspace = Path::new(refresh.workspace_path);
    let commits = commit_with_parents(env, workspace, refreshed_head)
        .map_err(|error| stopped(refresh.pr_number, &error.to_string()))?;
    if commits != [refreshed_head, refresh.previous_head, refresh.base_head] {
        return Err(stopped(
            refresh.pr_number,
            "the refreshed head does not merge the diagnosed base",
        ));
    }
    let tree = commit_tree(env, workspace, refreshed_head)?;
    if tree != merged_tree {
        return Err(stopped(
            refresh.pr_number,
            "the refreshed head does not have the verified merge tree",
        ));
    }
    Ok(())
}

/// Require validation on the exact refreshed candidate and diagnosed base.
fn validate_refreshed_candidate<H>(
    host: &H,
    env: &dyn VcsEnvironment,
    input: &Value,
    refresh: &RefreshContext<'_>,
    refreshed_head: &str,
) -> Result<(), OrbitError>
where
    H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + ?Sized,
{
    let workspace = Path::new(refresh.workspace_path);
    if commit_at(env, workspace, refresh.base_ref)? != refresh.base_head {
        return Err(hold_auto_fix_stop(
            stopped(
                refresh.pr_number,
                "the base advanced after the diagnosed green checks; retry on its current head",
            ),
            DeliveryRefusal::BaseChaseExhausted,
        ));
    }
    Repair {
        workspace: refresh.workspace_path,
        branch: refresh.source_branch,
        revision: refreshed_head,
        base: refresh.base_head,
        base_ref: refresh.base_ref,
        on_drift: &|reason| stopped(refresh.pr_number, &reason),
    }
    .validate(host, input)
}

/// Prepare and validate the merge locally. Conflicts go to ordinary recovery.
fn merge_refreshed_candidate<H>(
    host: &H,
    env: &dyn VcsEnvironment,
    input: &Value,
    refresh: &RefreshContext<'_>,
) -> Result<BaseRefresh, OrbitError>
where
    H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + ?Sized,
{
    let workspace = Path::new(refresh.workspace_path);
    require_clean_checkout(
        host,
        workspace,
        refresh.source_branch,
        refresh.previous_head,
        "the candidate checkout",
    )?;
    if is_contained_in(env, workspace, refresh.base_head, refresh.previous_head)? {
        return Ok(BaseRefresh::AlreadyUpToDate);
    }
    let merge = BaseMerge {
        env,
        checkout: workspace,
        head: refresh.previous_head,
        base: refresh.base_head,
    };
    let Some(tree) = merge
        .check()
        .map_err(|error| stopped(refresh.pr_number, &error.to_string()))?
    else {
        return Ok(BaseRefresh::Conflicting);
    };
    record_completion_mutation(host, input, "base_refresh_merge")?;
    if !merge
        .apply()
        .map_err(|error| stopped(refresh.pr_number, &error.to_string()))?
    {
        return Ok(BaseRefresh::Conflicting);
    }
    let refreshed_head = head_commit(env, workspace)?;
    verify_refresh(env, refresh, &refreshed_head, &tree)?;
    validate_refreshed_candidate(host, env, input, refresh, &refreshed_head)?;
    Ok(BaseRefresh::Validated(refreshed_head))
}

/// Publish the exact validated merge after rechecking the PR and its base.
fn publish_refreshed_candidate<H>(
    host: &H,
    observation: &Observation<'_>,
    env: &dyn VcsEnvironment,
    input: &Value,
    refresh: &RefreshContext<'_>,
    refreshed_head: &str,
    deadline_ms: Option<u64>,
) -> Result<(), OrbitError>
where
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
{
    let workspace = Path::new(refresh.workspace_path);
    let number = refresh
        .pr_number
        .parse::<u64>()
        .map_err(|_| stopped(refresh.pr_number, "invalid pull request number"))?;
    let status = observation.pull_requests.status(StatusQuery {
        workspace,
        number: refresh.pr_number,
        deadline_ms,
        final_pass: false,
    })?;
    if status.state.as_deref() != Some("OPEN") || status.number != Some(number) {
        return Err(stopped(
            refresh.pr_number,
            "the pull request is no longer the same open delivery",
        ));
    }
    DeliveryPin::pinned(
        refresh.source_branch,
        refresh.base_branch,
        refresh.previous_head,
    )
    .ensure_pinned_candidate(&status, refresh.pr_number)?;
    if remote_branch_sha(env, workspace, refresh.base_branch)?.as_deref() != Some(refresh.base_head)
    {
        return Err(hold_auto_fix_stop(
            stopped(
                refresh.pr_number,
                "the base advanced after the diagnosed green checks; retry on its current head",
            ),
            DeliveryRefusal::BaseChaseExhausted,
        ));
    }
    push_batch_changes(
        host,
        &json!({
            "run_id": input["run_id"],
            "job_run_id": input["job_run_id"],
            "completed_task_ids": input["completed_task_ids"],
            "workspace_path": refresh.workspace_path,
            "branch": refresh.source_branch,
            "expected_local_sha": refreshed_head,
            "lease_remote_sha": refresh.previous_head,
        }),
    )?;
    Ok(())
}

/// Refresh a failed head onto the base tip whose checks passed: reserve
/// and record the repair, confirm the base has not moved past `evidence`,
/// merge and validate it locally, and publish it unless the candidate is
/// bound to a review.
pub(super) fn refresh_landed_base<H>(
    scope: &DriveScope<'_, H>,
    auto_fix: &AutoFix,
    status: &PullRequestStatus,
    candidate: Option<&HandoffCandidate>,
    evidence: &LandedEvidence,
    budget: &WaitBudget,
) -> Result<LandedRefresh, OrbitError>
where
    H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + ?Sized,
{
    let (host, input, pr_number) = (scope.host, scope.input, scope.pr_number);
    let from = status
        .head_sha
        .as_deref()
        .ok_or_else(|| stopped(pr_number, "missing failed head"))?;
    let candidate = candidate.ok_or_else(|| {
        stopped(
            pr_number,
            "the base refresh lacks an owned candidate identity",
        )
    })?;
    let record = evidence.record.clone();
    if let Some(reason) =
        reserve_base_refresh(host, auto_fix, candidate, budget.deadline_ms, &record)?
    {
        return Ok(LandedRefresh::NotReserved(reason));
    }
    record_landed_repair(host, auto_fix, pr_number, &record)?;
    let expected_base = evidence.tip.as_str();
    let base_branch = evidence.branch.as_str();
    let workspace = scope.workspace();
    let env = host.run_settings().execution.delivery.clone();
    let base = refreshed_base_tip(&env, workspace, input, base_branch)?;
    if base.commit != expected_base {
        return Err(hold_auto_fix_stop(
            stopped(
                pr_number,
                "the base advanced after the diagnosed green checks; retry on its current head",
            ),
            DeliveryRefusal::BaseChaseExhausted,
        ));
    }
    let refresh = RefreshContext {
        workspace_path: scope.workspace_path,
        pr_number,
        source_branch: &candidate.source_branch,
        base_branch,
        base_ref: &base.reference,
        previous_head: from,
        base_head: expected_base,
    };
    let to = match merge_refreshed_candidate(host, &env, input, &refresh)? {
        BaseRefresh::Validated(head) => head,
        BaseRefresh::Conflicting => return Ok(LandedRefresh::Conflicting),
        BaseRefresh::AlreadyUpToDate => return Ok(LandedRefresh::AlreadyUpToDate),
    };
    if scope.reviewed_head_sha.is_some() {
        return Ok(LandedRefresh::ForReview(refresh.review_checkpoint(&to)));
    }
    publish_refreshed_candidate(
        host,
        scope.observation,
        &env,
        input,
        &refresh,
        &to,
        budget.observation_budget(),
    )?;
    record_published_repair(
        host,
        auto_fix,
        pr_number,
        from,
        &to,
        PrAutoFixBlocker::FailedChecks,
    )?;
    Ok(LandedRefresh::Published(to))
}

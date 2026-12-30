//! One owner-reserved base update for proven absent workflow emission.

use orbit_common::OrbitError;
use orbit_types::workflow::handoff::HandoffCandidate;
use orbit_types::workflow::{
    PrBaseUpdateAdmission, PrBaseUpdateReservation, latest_pr_base_update_reservation,
};
use serde_json::{Value, json};
use std::path::Path;

use crate::context::{HostEnvironment, ReviewGate, RunLifecycle, VcsEnvironment};
use crate::executor::automation::vcs::candidate::{fork_point, refreshed_base_ref};
use crate::executor::automation::vcs::operations::completion_deadline::Deadline;
use crate::executor::automation::vcs::pr::ReviewDecision;
use crate::executor::automation::vcs::pr::{
    CheckState, DeliveryPin, PrMergeState, PullRequestStatus, classify_pr_state,
    read_pr_status_before,
};
use crate::executor::automation::vcs::worktree::{
    commit_tree, commit_with_parents, find_origin_repository, revision_at,
};
use crate::executor::automation::vcs::{checks, operations};

pub(in crate::executor::automation::vcs) enum RefreshStep {
    None,
    Wait,
    Changed,
    Adopted { waiting: bool },
}

/// Who owns one base update: the checkout, the owner tasks and execution,
/// the accepted candidate, and the handoff when a handoff reserves it
/// instead of its tasks.
pub(in crate::executor::automation::vcs) struct BaseRefreshOwner<'a> {
    pub(in crate::executor::automation::vcs) workspace: &'a Path,
    pub(in crate::executor::automation::vcs) tasks: &'a [String],
    pub(in crate::executor::automation::vcs) execution: &'a str,
    pub(in crate::executor::automation::vcs) candidate: &'a HandoffCandidate,
    pub(in crate::executor::automation::vcs) handoff_id: Option<&'a str>,
    /// Called immediately after `PR_UPDATE_BRANCH` with whether the provider
    /// answered the write (`true`) or failed with an unknown outcome (`false`).
    pub(in crate::executor::automation::vcs) on_branch_update: Option<&'a dyn Fn(bool)>,
}

/// Called only with captured auto-fix or accepted landing authority. The
/// provider's status and adapter proof are re-read after reserving, before
/// the single write. No caller-authored evidence reaches this operation.
pub(in crate::executor::automation::vcs) fn recover<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    owner: BaseRefreshOwner<'_>,
    status: &PullRequestStatus,
    deadline_ms: u64,
    diagnose: bool,
) -> Result<RefreshStep, OrbitError> {
    let BaseRefreshOwner {
        workspace,
        tasks,
        execution,
        candidate,
        handoff_id,
        on_branch_update,
    } = owner;
    let primary = tasks.iter().min().ok_or_else(|| refused("no owner task"))?;
    let history = host.get_task_history(primary)?;
    let prior = match status.number {
        Some(number) => latest_pr_base_update_reservation(&history, &candidate.repository, number)
            .map_err(|why| refused(&why))?,
        None => None,
    };
    if let Some(prior) = prior {
        // [ORB-26860] A base-inherited refresh is adopted by the completion
        // that reserved it, and inherited and auto-fix updates have their own
        // recovery. Their old deadline never bounds a later round, and they
        // are never diagnosed below as an absent check.
        if !prior.bounds_later_attempts() {
            return Ok(RefreshStep::None);
        }
        let deadline = Deadline(prior.deadline_ms.min(deadline_ms));
        // An expired mutation/wait budget cannot hide a delivery that already
        // happened. Existing-merge readback still proves the exact parents,
        // tree and fetched landing before ordinary native settlement.
        if !matches!(classify_pr_state(status), PrMergeState::Merged) {
            deadline.remaining()?;
        }
        if status.head_sha.as_deref() == Some(&prior.head_sha) {
            let observed = read_pr_status_before(host, workspace, &prior.pr_number, deadline.0)?;
            if observed.head_sha.as_deref() == Some(&prior.head_sha) {
                return Ok(RefreshStep::Wait);
            }
            return Ok(RefreshStep::Changed);
        }
        checks::verify_published_base_update(
            &host.run_settings().execution.delivery,
            workspace,
            candidate,
            status,
        )?;
        let lineage = commit_with_parents(
            &host.run_settings().execution.delivery,
            workspace,
            status
                .head_sha
                .as_deref()
                .ok_or_else(|| refused("head unreadable"))?,
        )?;
        if lineage
            .iter()
            .skip(1)
            .find(|parent| **parent != candidate.candidate.commit)
            != Some(&prior.base_sha)
        {
            return Err(refused(
                "provider base differs from reserved emission source",
            ));
        }
        let tree = commit_tree(
            &host.run_settings().execution.delivery,
            workspace,
            status
                .head_sha
                .as_deref()
                .ok_or_else(|| refused("head unreadable"))?,
        )?;
        if tree != prior.evidence["merged_tree"].as_str().unwrap_or_default() {
            return Err(refused("provider merge differs from reserved clean tree"));
        }
        if !matches!(classify_pr_state(status), PrMergeState::Merged) {
            let observed = host.run_private_vcs_operation(operations::CI_EMISSION_OBSERVE, json!({"workspace_path":workspace,"head_sha":status.head_sha,"evidence":prior.evidence,"deadline_ms":deadline.0}))?;
            if observed["gates_passed"] != true {
                return Ok(RefreshStep::Adopted { waiting: true });
            }
        }
        return Ok(RefreshStep::Adopted { waiting: false });
    }
    if !diagnose
        || status.is_draft
        || status.merge_state_status.as_deref() != Some("BLOCKED")
        || !matches!(classify_pr_state(status), PrMergeState::Blocked(_))
        || !status.status_checks.as_ref().is_some_and(|checks| {
            // [ORB-30362] An empty or null rollup has no passed check, so
            // "every check passed" must not hold vacuously for it.
            !checks.is_empty()
                && checks
                    .iter()
                    .all(|check| check.state == Some(CheckState::Passed))
        })
    {
        return Ok(RefreshStep::None);
    }
    match &status.review_decision {
        ReviewDecision::NotApplicable | ReviewDecision::Approved => {}
        ReviewDecision::ReviewRequired
        | ReviewDecision::ChangesRequested
        | ReviewDecision::Other(_)
        | ReviewDecision::Unavailable => {
            return Err(refused("required or unreadable review decision"));
        }
    }
    let number = status
        .number
        .ok_or_else(|| refused("PR number unavailable"))?
        .to_string();
    let deadline = Deadline(deadline_ms);
    deadline.remaining()?;
    let input = json!({"workspace_path":workspace,"pr":number,"head_sha":status.head_sha,"head_branch":status.head_branch,"base_branch":status.base_branch,"accepted_base":candidate.base.commit,"deadline_ms":deadline_ms});
    let response =
        host.run_private_vcs_operation(operations::CI_EMISSION_EVIDENCE, input.clone())?;
    if response["evidence"].is_null() {
        return Ok(RefreshStep::None);
    }
    let evidence = response["evidence"].clone();
    let field = |key: &str| {
        evidence[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| refused("incomplete emission proof"))
    };
    let request = PrBaseUpdateReservation {
        execution: execution.into(),
        repository: field("repository")?,
        pr_number: field("pr_number")?,
        head_sha: field("head_sha")?,
        head_branch: field("head_branch")?,
        base_branch: field("base_branch")?,
        base_sha: field("base_sha")?,
        deadline_ms,
        evidence,
    };
    if request.repository != candidate.repository
        || request.head_sha != candidate.candidate.commit
        || request.head_branch != candidate.source_branch
        || request.base_branch != candidate.base_branch
    {
        return Err(refused("emission proof differs from accepted identity"));
    }
    let admission = match handoff_id {
        Some(id) => host.admit_handoff_base_update(id, &request)?,
        None => host.admit_pr_base_update(tasks, &request)?,
    };
    match admission {
        PrBaseUpdateAdmission::Refused(why) => Err(refused(&why.to_string())),
        PrBaseUpdateAdmission::Observe(previous) => {
            Deadline(previous.deadline_ms).remaining()?;
            Ok(RefreshStep::Wait)
        }
        PrBaseUpdateAdmission::Reserved => {
            let fresh = host.run_private_vcs_operation(operations::CI_EMISSION_EVIDENCE, input)?;
            if fresh["evidence"] != request.evidence {
                return Err(refused(
                    "emission policy, head, base or workflow changed after reservation",
                ));
            }
            deadline.remaining()?;
            if let Some(id) = handoff_id
                && !matches!(
                    host.admit_handoff_base_update(id, &request)?,
                    PrBaseUpdateAdmission::Observe(_)
                )
            {
                return Err(refused(
                    "handoff base-update reservation changed before mutation",
                ));
            }
            let reply = host.run_private_vcs_operation(
                operations::PR_UPDATE_BRANCH,
                json!({
                    "workspace_path": workspace,
                    "pr": number,
                    "expected_head_sha": request.head_sha,
                }),
            );
            if let Some(on_update) = on_branch_update {
                on_update(reply.is_ok());
            }
            // Even an error may be an applied write with a lost response.
            let observed = read_pr_status_before(host, workspace, &number, deadline_ms)?;
            if observed.head_sha.as_deref() != Some(&request.head_sha) {
                checks::verify_published_base_update(
                    &host.run_settings().execution.delivery,
                    workspace,
                    candidate,
                    &observed,
                )?;
                return Ok(RefreshStep::Changed);
            }
            Ok(RefreshStep::Wait)
        }
    }
}

/// Returns the latest persisted base-update reservation for this task,
/// repository, and pull request when its original deadline has passed and
/// still limits later attempts.
pub(in crate::executor::automation::vcs) fn expired_reservation<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
    repository: &str,
    pr_number: u64,
) -> Result<Option<PrBaseUpdateReservation>, OrbitError> {
    let history = host.get_task_history(task_id)?;
    let prior = latest_pr_base_update_reservation(&history, repository, pr_number)
        .map_err(|why| refused(&why))?;
    Ok(prior.filter(|prior| {
        prior.bounds_later_attempts() && Deadline(prior.deadline_ms).remaining().is_err()
    }))
}

fn refused(reason: &str) -> OrbitError {
    OrbitError::Execution(format!(
        "absent required-context recovery refused: {reason}"
    ))
}

/// Owner-local completion has no accepted-handoff row. Its existing exact
/// published/review pins still supply the candidate; Git supplies its base.
/// Missing checkpoints leave recovery unavailable, never weaken those pins.
pub(in crate::executor::automation::vcs) fn owner_candidate(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    input: &Value,
    pin: &DeliveryPin,
    status: &PullRequestStatus,
) -> Result<Option<HandoffCandidate>, OrbitError> {
    let (Some(head), Some(branch), Some(base), Some(number)) = (
        pin.candidate_sha(),
        pin.head(),
        input["base"].as_str(),
        status.number,
    ) else {
        return Ok(None);
    };
    let base = base.strip_prefix("origin/").unwrap_or(base);
    let Some(repository) = find_origin_repository(process_env, workspace)? else {
        return Ok(None);
    };
    let base_ref = refreshed_base_ref(process_env, workspace, input, base)?;
    let base = fork_point(process_env, workspace, head, &base_ref)?;
    Ok(Some(HandoffCandidate {
        repository,
        source_branch: branch.into(),
        base_branch: status
            .base_branch
            .clone()
            .ok_or_else(|| refused("base branch unavailable"))?,
        landing_branch: status
            .base_branch
            .clone()
            .ok_or_else(|| refused("landing branch unavailable"))?,
        candidate: revision_at(process_env, workspace, head)?,
        base: revision_at(process_env, workspace, &base)?,
        delivery: orbit_types::workflow::handoff::HandoffDelivery::PullRequest { number },
    }))
}

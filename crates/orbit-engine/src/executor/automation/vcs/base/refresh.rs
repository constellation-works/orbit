//! One owner-reserved base update for proven absent workflow emission.

use orbit_common::OrbitError;
use orbit_types::workflow::handoff::HandoffCandidate;
use orbit_types::workflow::{
    PR_BASE_INHERITED_REFRESH_CAUSE, PrBaseUpdateAdmission, PrBaseUpdateReservation,
    pr_base_update_reservations,
};
use serde_json::{Value, json};
use std::path::Path;

use crate::context::{HostEnvironment, ReviewGate, RunLifecycle, VcsEnvironment};
use crate::executor::automation::vcs::completion_deadline::Deadline;
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::pr_answers::{
    CheckState, DeliveryPin, PrMergeState, PullRequestStatus, classify_pr_state,
    read_pr_status_before,
};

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
    } = owner;
    let primary = tasks.iter().min().ok_or_else(|| refused("no owner task"))?;
    let history = host.get_task_history(primary)?;
    let prior = pr_base_update_reservations(&history)
        .map_err(|why| refused(&why))?
        .into_iter()
        .rev()
        .find(|row| {
            row.repository == candidate.repository
                && row.pr_number.parse::<u64>().ok() == status.number
        });
    if let Some(prior) = prior {
        // [ORB-26860] A base-inherited refresh is adopted by the completion
        // that reserved it, after its own base-only verification; its old
        // deadline never bounds a later completion round.
        if prior.evidence.get("cause").and_then(Value::as_str)
            == Some(PR_BASE_INHERITED_REFRESH_CAUSE)
        {
            return Ok(RefreshStep::None);
        }
        let deadline = Deadline(prior.deadline_ms.min(deadline_ms));
        // An expired mutation/wait budget cannot hide a delivery that already
        // happened. Existing-merge readback still proves the exact parents,
        // tree and fetched landing before ordinary native settlement.
        if !matches!(classify_pr_state(status), PrMergeState::Merged) {
            deadline.remaining()?;
        }
        // The shared reservation also fences inherited-failure updates. Its
        // own recovery handles old-head failures and the bounded later updates.
        if matches!(
            prior.evidence.get("cause").and_then(Value::as_str),
            Some("inherited" | "auto_fix_landed")
        ) {
            return Ok(RefreshStep::None);
        }
        if status.head_sha.as_deref() == Some(&prior.head_sha) {
            let observed = read_pr_status_before(host, workspace, &prior.pr_number, deadline.0)?;
            if observed.head_sha.as_deref() == Some(&prior.head_sha) {
                return Ok(RefreshStep::Wait);
            }
            return Ok(RefreshStep::Changed);
        }
        crate::executor::automation::vcs::checks::verify_published_base_update(
            &host.run_settings().execution.delivery,
            workspace,
            candidate,
            status,
        )?;
        let parents = crate::executor::automation::vcs::git::git_output(
            &host.run_settings().execution.delivery,
            workspace,
            &[
                "rev-list",
                "--parents",
                "-n",
                "1",
                status
                    .head_sha
                    .as_deref()
                    .ok_or_else(|| refused("head unreadable"))?,
            ],
        )?;
        if parents
            .split_whitespace()
            .skip(1)
            .find(|parent| *parent != candidate.candidate.commit)
            != Some(prior.base_sha.as_str())
        {
            return Err(refused(
                "provider base differs from reserved emission source",
            ));
        }
        let tree = crate::executor::automation::vcs::git::git_output(
            &host.run_settings().execution.delivery,
            workspace,
            &[
                "rev-parse",
                &format!(
                    "{}^{{tree}}",
                    status
                        .head_sha
                        .as_deref()
                        .ok_or_else(|| refused("head unreadable"))?
                ),
            ],
        )?;
        if tree.trim() != prior.evidence["merged_tree"].as_str().unwrap_or_default() {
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
        crate::executor::automation::vcs::pr_answers::ReviewDecision::NotApplicable
        | crate::executor::automation::vcs::pr_answers::ReviewDecision::Approved => {}
        crate::executor::automation::vcs::pr_answers::ReviewDecision::ReviewRequired
        | crate::executor::automation::vcs::pr_answers::ReviewDecision::ChangesRequested
        | crate::executor::automation::vcs::pr_answers::ReviewDecision::Other(_)
        | crate::executor::automation::vcs::pr_answers::ReviewDecision::Unavailable => {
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
            let _reply = host.run_private_vcs_operation(operations::PR_UPDATE_BRANCH, json!({"workspace_path":workspace,"pr":number,"expected_head_sha":request.head_sha}));
            // Even an error may be an applied write with a lost response.
            let observed = read_pr_status_before(host, workspace, &number, deadline_ms)?;
            if observed.head_sha.as_deref() != Some(&request.head_sha) {
                crate::executor::automation::vcs::checks::verify_published_base_update(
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
    let origin = crate::executor::automation::vcs::git::git_output(
        process_env,
        workspace,
        &["remote", "get-url", "origin"],
    )?;
    let Some(repository) = crate::executor::automation::vcs::git::slug(&origin) else {
        return Ok(None);
    };
    let base_ref = crate::executor::automation::vcs::git::resolve_worktree_start_point(
        process_env,
        workspace,
        base,
        crate::executor::automation::vcs::git::base_sync_mode_from_input(input)?,
    )?;
    let base = crate::executor::automation::vcs::git::git_output(
        process_env,
        workspace,
        &["merge-base", head, &base_ref],
    )?;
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
        candidate: crate::executor::automation::vcs::review_gate::revision(
            process_env,
            workspace,
            head,
        )?,
        base: crate::executor::automation::vcs::review_gate::revision(
            process_env,
            workspace,
            base.trim(),
        )?,
        delivery: orbit_types::workflow::handoff::HandoffDelivery::PullRequest { number },
    }))
}

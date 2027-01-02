//! Read-only observations for the owner's bounded stopped-landing retry loop.

use orbit_common::OrbitError;
use orbit_tools::github_quota::{RESOURCE_CORE, RESOURCE_GRAPHQL, SharedReset};
use orbit_types::workflow::handoff::{HandoffDelivery, LandingWaitGate};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::observe::{EarlierDeliveriesCheck, check_earlier_delivered_prs};
use crate::context::{HandoffLandingContext, HostEnvironment, RunLifecycle};
use crate::executor::automation::vcs::checks;
use crate::executor::automation::vcs::delivery::{
    BlockedCheckWait, UnreportedChecks, checked_pr_state, resolve_permitted_merge,
};
use crate::executor::automation::vcs::operations::completion_deadline::now_ms;
use crate::executor::automation::vcs::operations::process;
use crate::executor::automation::vcs::operations::{
    self, CiCommitJobsAnswer, CiJobConclusion, CiJobStatus,
};
use crate::executor::automation::vcs::pr::answer::{
    ReviewDecision, read_pr_status, read_required_checks_observed,
};
use crate::executor::automation::vcs::pr::read_view;
use crate::executor::automation::vcs::pr::{
    PendingChecksVerdict, PrMergeState, classify_pr_state, read_commit_check_runs,
};
use crate::executor::automation::vcs::review::{
    OwedHostedChecks, OwedHostedChecksComparison, Requirements,
};
use crate::executor::automation::vcs::worktree::fetched_origin_tip;

/// Whether the pull request merged at a head past `reserved_head`. A new
/// attempt can still prove and settle that delivery after the base-update
/// reservation on `reserved_head` expired. A read that fails proves nothing.
pub fn landing_merged_past_head<H: HostEnvironment + ?Sized>(
    host: &H,
    context: &HandoffLandingContext,
    reserved_head: &str,
) -> bool {
    let HandoffDelivery::PullRequest { number } = context.candidate.delivery else {
        return false;
    };
    read_pr_status(host, &context.workspace_path, &number.to_string()).is_ok_and(|status| {
        matches!(classify_pr_state(&status), PrMergeState::Merged)
            && status
                .head_sha
                .as_deref()
                .is_some_and(|head| head != reserved_head)
    })
}

/// Observe whether a stopped waiting gate has cleared without mutating the
/// forge or candidate. This grants only a new attempt: normal landing rechecks
/// every gate and identity before it may merge.
pub fn landing_wait_gate_cleared<H: RunLifecycle + HostEnvironment + ?Sized>(
    host: &H,
    context: &HandoffLandingContext,
    gate: LandingWaitGate,
) -> Result<bool, OrbitError> {
    // The new attempt reads the pull request, its checks and its base anew.
    if gate == LandingWaitGate::TaskHeld {
        return Ok(host.get_task(&context.task_id)?.hold.is_none());
    }
    let HandoffDelivery::PullRequest { number } = context.candidate.delivery else {
        return Ok(false);
    };
    let workspace = &context.workspace_path;
    let pr = number.to_string();
    let process_env = host.run_settings().execution.delivery.clone();
    // A forge hold also covers exhausted GitHub quota. While the host's
    // shared record still holds either resource landing spends, the attempt
    // would only be refused again, so the gate stays closed until the reset.
    if gate == LandingWaitGate::ForgeObservationUnavailable
        && let SharedReset::Guarded(Some(_)) = process::shared_exhausted_reset(
            &process_env,
            workspace,
            15_000,
            &[RESOURCE_CORE, RESOURCE_GRAPHQL],
        )?
    {
        return Ok(false);
    }
    let status = match read_pr_status(host, workspace, &pr) {
        Ok(status) => status,
        Err(error)
            if gate == LandingWaitGate::ForgeObservationUnavailable
                && (super::run::transport_failure(&error)
                    || super::run::quota_failure(&error).is_some()) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    if status.head_sha.as_deref() != Some(&context.candidate.candidate.commit)
        && checks::verify_published_base_update(
            &process_env,
            workspace,
            &context.candidate,
            &status,
        )
        .is_err()
    {
        return Ok(false);
    }
    if status.head_branch.as_deref() != Some(&context.candidate.source_branch)
        || status.base_branch.as_deref() != Some(&context.candidate.base_branch)
        || status.is_draft
        || !matches!(
            status.review_decision,
            ReviewDecision::Approved | ReviewDecision::NotApplicable
        )
        || matches!(
            classify_pr_state(&status),
            PrMergeState::Closed | PrMergeState::Conflict | PrMergeState::Contradictory(_)
        )
    {
        return Ok(false);
    }
    if gate == LandingWaitGate::BaseChecksPending {
        // A base can turn green while the old candidate checks remain red.
        // Wake landing so its existing base-refresh machinery can act. Require
        // fresh exact-tip push evidence for every currently required check.
        let tip = fetched_origin_tip(&process_env, workspace, &context.candidate.base_branch)?;
        let required = read_required_checks_observed(host, workspace, &pr, &mut Value::Null)?;
        if Some(required.head_sha.as_str()) != status.head_sha.as_deref()
            || required.reported_head_sha.as_deref() != Some(&required.head_sha)
            || required.required.is_empty()
        {
            return Ok(false);
        }
        let tip = tip.as_str();
        let check_runs = read_commit_check_runs(&read_view(host), workspace, tip, None)?;
        let required_names: Vec<String> = required
            .required
            .iter()
            .map(|(_, name)| name.clone())
            .collect();
        match check_runs.assess_required(&required_names, &[], &BTreeMap::new()) {
            PendingChecksVerdict::Pending | PendingChecksVerdict::StaleHead => {
                return Ok(false);
            }
            PendingChecksVerdict::AllConcluded
            | PendingChecksVerdict::Unsuccessful
            | PendingChecksVerdict::NeedsFullRead => {}
        }
        let response = host.run_private_vcs_operation(
            operations::CI_COMMIT_JOBS,
            json!({"commit":tip, "workspace_path":workspace,
                "latest_push_branch":context.candidate.base_branch}),
        )?;
        let Some(answer) = CiCommitJobsAnswer::decode_response(response) else {
            return Ok(false);
        };
        return Ok(required.required.iter().all(|(workflow, name)| {
            let matches = answer
                .jobs
                .iter()
                .filter(|job| {
                    job.name.text() == Some(name.as_str())
                        && workflow
                            .as_deref()
                            .is_none_or(|workflow| job.workflow.text() == Some(workflow))
                })
                .collect::<Vec<_>>();
            matches.len() == 1
                && matches[0].status.value() == Some(&CiJobStatus::Completed)
                && matches[0].conclusion.value() == Some(&CiJobConclusion::Success)
        }));
    }
    if gate == LandingWaitGate::JobLogsUnavailable {
        let failed = checks::failed_checks(&status);
        if !failed.is_empty() {
            let Some(head) = status.head_sha.as_deref() else {
                return Ok(false);
            };
            // Keep each sweep observation bounded too. No repair or CI
            // mutation is admitted here, even if the newly readable log fails.
            let deadline_ms = now_ms()?.saturating_add(60_000);
            return checks::failed_job_logs_readable(host, workspace, head, &failed, deadline_ms);
        }
    }
    if gate == LandingWaitGate::ForgeObservationUnavailable {
        let mut unreported = UnreportedChecks::new();
        let Ok(state) = checked_pr_state(
            &read_view(host),
            workspace,
            &pr,
            &status,
            BlockedCheckWait::Owner(&context.owed_hosted_checks),
            &mut unreported,
            None,
        ) else {
            return Ok(false);
        };
        if !matches!(state, PrMergeState::Merged) {
            match check_earlier_delivered_prs(host, context, None) {
                Ok(EarlierDeliveriesCheck::Unread { .. }) => return Ok(false),
                Ok(EarlierDeliveriesCheck::Merged { .. }) => return Ok(true),
                Ok(EarlierDeliveriesCheck::NoneMerged) => {}
                Err(error)
                    if super::run::transport_failure(&error)
                        || super::run::quota_failure(&error).is_some() =>
                {
                    return Ok(false);
                }
                Err(error) => return Err(error),
            }
            match resolve_permitted_merge(host, &workspace.to_string_lossy(), &pr) {
                Ok(_) => {}
                Err(error)
                    if super::run::transport_failure(&error)
                        || super::run::quota_failure(&error).is_some() =>
                {
                    return Ok(false);
                }
                Err(error) => return Err(error),
            }
        }
        return Ok(true);
    }
    // Both required-check waits and reserved candidate reruns wake from the
    // current PR's mergeability and checks, independently of base CI.
    let mut unreported = UnreportedChecks::new();
    let state = checked_pr_state(
        &read_view(host),
        workspace,
        &pr,
        &status,
        BlockedCheckWait::Owner(&context.owed_hosted_checks),
        &mut unreported,
        None,
    );
    let owed_passed = match unreported.fresh_required_checks(status.head_sha.as_deref()) {
        Some(newer) => matches!(
            Requirements(&context.owed_hosted_checks).verify_pair(
                status.status_checks.as_deref().unwrap_or_default(),
                &newer.contexts,
            ),
            OwedHostedChecksComparison::Agreed(OwedHostedChecks::Passed)
        ),
        None => {
            Requirements(&context.owed_hosted_checks).verify(&status) == OwedHostedChecks::Passed
        }
    };
    Ok(matches!(state, Ok(PrMergeState::Mergeable)) && owed_passed)
}

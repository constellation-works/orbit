use orbit_common::{OrbitError, PrivateVcsFailureClass};
use orbit_types::workflow::DeliveryRefusal;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;

use super::refusal::CheckWaitRefusal;
use super::unreported::{UNSETTLED_BLOCKED_POLLS, UnreportedChecks, UnreportedWait};
use crate::executor::automation::vcs::delivery::gate::check_category::ObservedCheckPolicy;
use crate::executor::automation::vcs::delivery::gate::configured_gate::{self, describe_failure};
use crate::executor::automation::vcs::delivery::workflow_failure;
use crate::executor::automation::vcs::pr::ReadView;
use crate::executor::automation::vcs::pr::answer::{
    CheckState, PullRequestStatus, RequiredChecks, StatusCheck,
};
use crate::executor::automation::vcs::pr::current_gate::{
    CurrentGatesError, PolicyGates, read_current_gates,
};
use crate::executor::automation::vcs::pr::merge_state::{
    PrMergeBlock, blocked_checks, has_failed_pr_check,
};
use crate::executor::automation::vcs::pr::{PrMergeState, classify_pr_state, diagnostics};
use crate::executor::automation::vcs::review::{
    OwedHostedChecks, OwedHostedChecksComparison, Requirements,
};

/// Which consumer may refine a failed rollup into a bounded required-check wait.
#[derive(Clone, Copy)]
pub(in crate::executor::automation::vcs) enum BlockedCheckWait<'a> {
    /// Owner landing classifies failed checks against branch policy and
    /// captured review-owed checks so optional failures do not abort a
    /// required wait or trigger recovery.
    Owner(&'a [String]),
    /// Completion without auto-fix shares the bounded policy graces, but a
    /// running check current policy does not require never waits: the head
    /// stays BLOCKED and stops as requirements unsatisfied.
    Completion,
    /// Auto-fix classifies failures against policy before deciding to recover.
    AutoFix,
}

/// Require green required checks even on a provider-reported mergeable head.
/// Refine BLOCKED from authenticated current policy on the observed head,
/// an actually running owner-owed check, or an owner rollup still running
/// after policy rules out failed gates. A completed neutral/skipped result
/// is never pending. An absent check is pending only
/// while current branch policy names it as required [ORB-16339]; when that
/// policy is unreadable, `Owner` and `Completion` consumers get the bounded
/// unsettled-poll grace auto-fix already applies in its own verdict. When
/// readable policy names nothing missing or pending either and every
/// reported check explicitly succeeded, `Owner` and `Completion` consumers
/// get the same bounded grace, because the
/// provider's merge state can lag behind checks that have already passed.
/// This grants only another bounded observation
/// within the caller's deadline; only the provider's mergeable state can merge.
/// Owner landing also waits on a running rollup when neither required-check
/// view identifies a pending check, provided current policy reports no failure.
/// Completion without auto-fix never takes that wait: a running check that
/// policy does not require leaves the head BLOCKED, so it stops at once and
/// never reaches the pending dispatch that could arm auto-merge.
/// `None` performs the bounded immediate read used by zero-wait completion;
/// a watch always passes its original absolute deadline.
pub(in crate::executor::automation::vcs) fn checked_pr_state(
    view: &ReadView<'_>,
    workspace: &Path,
    pr: &str,
    status: &PullRequestStatus,
    wait: BlockedCheckWait<'_>,
    unreported: &mut UnreportedChecks,
    deadline_ms: Option<u64>,
) -> Result<PrMergeState, CheckWaitRefusal> {
    reset_per_poll_unreported(unreported);
    let state = classify_pr_state(status);
    // A draft is already refused. Refining BLOCKED into a check wait would
    // hand it to auto-merge or repair [ORB-16342].
    if status.is_draft
        || !(matches!(state, PrMergeState::Mergeable)
            || (status.merge_state_status.as_deref() == Some("BLOCKED")
                && matches!(state, PrMergeState::Blocked(_))))
    {
        return Ok(state);
    }
    if status.state.as_deref() != Some("OPEN") {
        return Err("pull request state is unavailable for a blocked check wait".into());
    }
    let checks = blocked_checks(status).map_err(|reason| {
        let mut refusal = CheckWaitRefusal::from(reason);
        if has_failed_pr_check(status) {
            refusal.refusal = None;
        }
        refusal
    })?;
    let owed = owed_checks(wait);
    let owed_pending = checks.iter().any(|check| {
        check.state == Some(CheckState::Pending) && owed.iter().any(|name| check.matches_name(name))
    });
    let owed_failed = checks.iter().any(|check| {
        (check.state == Some(CheckState::Failed) || check.owed_state == Some(CheckState::Failed))
            && owed.iter().any(|name| check.matches_name(name))
    });
    if matches!(wait, BlockedCheckWait::Completion)
        && !matches!(state, PrMergeState::Mergeable)
        && checks
            .iter()
            .any(|check| check.state == Some(CheckState::Failed))
    {
        return Ok(state);
    }
    if matches!(state, PrMergeState::Blocked(_))
        && try_reuse_cached_required_checks(status, checks, owed_pending, owed_failed, unreported)
    {
        return Ok(PrMergeState::Pending);
    }
    let required =
        fetch_verified_required_checks(view, workspace, pr, status, wait, unreported, deadline_ms)?;
    if let Some(verdict) = evaluate_required_checks(&required, &state, owed_pending, unreported)? {
        return Ok(verdict);
    }
    if matches!(state, PrMergeState::Mergeable) {
        return configured_gate::enforce(
            view,
            workspace,
            pr,
            status,
            &required,
            unreported,
            deadline_ms,
        );
    }
    // Auto-fix separates required and optional failures in its own route, and
    // a failed review-owed check stops owner landing directly for recovery.
    if (matches!(wait, BlockedCheckWait::AutoFix)
        && checks
            .iter()
            .any(|check| check.state == Some(CheckState::Failed)))
        || owed_failed
    {
        return Ok(state);
    }
    let missing = unreported_required_checks(view, workspace, pr, status, deadline_ms);
    if let Ok(assessment) = &missing
        && !assessment.failed_workflow_runs.is_empty()
    {
        unreported.failed_workflow_runs = assessment.failed_workflow_runs.clone();
        return Ok(PrMergeState::Blocked(
            workflow_failure::failed_workflow_diagnosis(&assessment.failed_workflow_runs[0]).into(),
        ));
    }
    unreported.policy_observation = match &missing {
        Ok(assessment) => json!({"state":"collected", "missing_checks":
            diagnostics::collection(&assessment.missing, |name| diagnostics::text(name)),
            "pending_checks":
            diagnostics::collection(&assessment.pending, |name| diagnostics::text(name))}),
        Err(why) => {
            json!({"state":"unreadable", "reason":diagnostics::text(&why.to_string())})
        }
    };
    match missing {
        Ok(assessment) => Ok(evaluate_unreported_policy_ok(
            status, checks, &required, assessment, wait, state, unreported,
        )),
        Err(why) => Ok(evaluate_unreported_policy_err(
            status, wait, state, unreported, why,
        )),
    }
}

fn owed_checks(wait: BlockedCheckWait<'_>) -> &[String] {
    match wait {
        BlockedCheckWait::Owner(owed) => owed,
        BlockedCheckWait::Completion | BlockedCheckWait::AutoFix => &[],
    }
}

fn reset_per_poll_unreported(unreported: &mut UnreportedChecks) {
    unreported.last = UnreportedWait::None;
    unreported.configured_policy_refusal = false;
    unreported.merge_base = None;
    unreported.forge_holds_pending = false;
    unreported.no_required_check_run = false;
    unreported.head_workflow_present = false;
    unreported.failed_workflow_runs.clear();
    unreported.required_observation = json!({"state":"not_collected"});
    unreported.policy_observation = json!({"state":"not_collected"});
    unreported.observed_policy = ObservedCheckPolicy::NotCollected;
    unreported.required_read_reused = false;
    unreported.required_read_fresh = false;
}

/// [ORB-24403] A required check still pending on the same head answers
/// this BLOCKED poll from the last head-verified answer: which checks
/// are required for a head does not change between polls, and Pending
/// authorizes nothing but another wait. Mergeable heads, a changed
/// head, a failed cached-required or review-owed check, and polls whose
/// rollup no longer shows a cached-required pending check all read fresh
/// below.
fn try_reuse_cached_required_checks(
    status: &PullRequestStatus,
    checks: &[StatusCheck],
    owed_pending: bool,
    owed_failed: bool,
    unreported: &mut UnreportedChecks,
) -> bool {
    if unreported
        .cached_required_checks
        .as_ref()
        .is_some_and(|cached| status.head_sha.as_deref() != Some(cached.head_sha.as_str()))
    {
        unreported.cached_required_checks = None;
        unreported.cached_required_observation = json!({"state":"not_collected"});
    }
    let cached_pending = (!owed_failed)
        .then(|| {
            unreported.cached_required_checks.as_ref().filter(|cached| {
                let cached_required_failed = checks.iter().any(|check| {
                    check.state == Some(CheckState::Failed)
                        && check.name.as_deref().is_some_and(|name| {
                            cached.requires(check.workflow_name.as_deref(), name)
                        })
                });
                !cached_required_failed
                    && checks.iter().any(|check| {
                        check.state == Some(CheckState::Pending)
                            && check.name.as_deref().is_some_and(|name| {
                                cached.requires(check.workflow_name.as_deref(), name)
                            })
                    })
            })
        })
        .flatten()
        .cloned();
    if let Some(cached) = cached_pending {
        unreported.note_branch_rule_policy(cached, Vec::new());
        unreported.required_read_reused = true;
        let mut observation = unreported.cached_required_observation.clone();
        observation["reused"] = json!(true);
        unreported.required_observation = observation;
        unreported.forge_holds_pending = !owed_pending;
        return true;
    }
    false
}

fn fetch_verified_required_checks(
    view: &ReadView<'_>,
    workspace: &Path,
    pr: &str,
    status: &PullRequestStatus,
    wait: BlockedCheckWait<'_>,
    unreported: &mut UnreportedChecks,
    deadline_ms: Option<u64>,
) -> Result<RequiredChecks, CheckWaitRefusal> {
    let mut required_input = json!({"pr":pr,"workspace_path":workspace.to_string_lossy()});
    if let Some(deadline_ms) = deadline_ms {
        required_input["deadline_ms"] = json!(deadline_ms);
    }
    let response = view.required_checks(required_input);
    let required = RequiredChecks::observe_response(response, &mut unreported.required_observation)
        .map_err(|error| {
            // [ORB-21412] A persistently unavailable required-checks read is
            // inconclusive evidence, not a verdict on the PR: auto-fix holds
            // (retryable by the next pass) instead of stopping for good. A
            // transient transport failure keeps its class so completion's
            // observation hold (ForgeObservationUnavailable) still applies,
            // and a cause carrying its own typed refusal (for example a
            // completion-budget expiry) keeps that refusal [ORB-21436].
            let refusal = match wait {
                BlockedCheckWait::AutoFix
                    if !matches!(error, OrbitError::DeliveryRefused { .. })
                        && !error.private_vcs_failure().is_some_and(|failure| {
                            failure.class == PrivateVcsFailureClass::TransientObservation
                        }) =>
                {
                    Some(DeliveryRefusal::CheckEvidenceInconclusive)
                }
                _ => None,
            };
            CheckWaitRefusal {
                reason: format!("required-check evidence is unavailable: {error}"),
                cause: Some(Box::new(error)),
                refusal,
            }
        })?;
    if status.head_sha.as_deref() != Some(required.head_sha.as_str())
        || required.reported_head_sha.as_deref() != Some(required.head_sha.as_str())
    {
        unreported.required_observation["outcome"] = json!("head_mismatch");
        return Err("required-check evidence does not identify the current head".into());
    }
    unreported.required_observation["head_matches"] = json!(true);
    // Only a head-verified answer may answer a later poll.
    unreported.cached_required_checks = Some(required.clone());
    unreported.required_read_fresh = true;
    unreported.cached_required_observation = unreported.required_observation.clone();
    if !required.checks.is_empty() {
        unreported.note_branch_rule_policy(required.clone(), Vec::new());
    }
    Ok(required)
}

fn evaluate_required_checks(
    required: &RequiredChecks,
    state: &PrMergeState,
    owed_pending: bool,
    unreported: &mut UnreportedChecks,
) -> Result<Option<PrMergeState>, CheckWaitRefusal> {
    let mut pending = false;
    let mut failed = None;
    for check in &required.checks {
        match check.state {
            Some(CheckState::Pending) => pending = true,
            Some(CheckState::Passed)
                if matches!(state, PrMergeState::Mergeable)
                    && check.owed_state != Some(CheckState::Passed)
                    && !required.never_failed(check) =>
            {
                // Branch protection accepts skipped/neutral conclusions, and
                // so does this gate for a check that never failed on this
                // head (a docs-only skip). Neither is a passing rerun of a
                // failed required check, and unreadable history cannot show
                // the check never failed. A refusal also prevents delegating
                // this head to auto-merge.
                failed = Some(format!(
                    "required check '{}' has no successful run on the current head",
                    check.name.as_deref().unwrap_or_default()
                ));
            }
            Some(CheckState::Passed) => {}
            Some(CheckState::Failed) => {
                let separate_pass = required.separate_pass(
                    required
                        .failed_checks()
                        .filter(|failure| failure.check.is_same_check(check)),
                );
                failed = Some(format!(
                    "required check '{}' {}",
                    check.name.as_deref().unwrap_or_default(),
                    describe_failure("failed", separate_pass)
                ));
            }
            None => {
                unreported.required_observation["outcome"] = json!("unreadable_state");
                return Err("required-check evidence is unreadable".into());
            }
        }
    }
    if pending || owed_pending {
        // Only a BLOCKED head waiting on its required checks is held by the
        // forge; an owed check is a local requirement it never enforces.
        unreported.forge_holds_pending =
            pending && !owed_pending && matches!(state, PrMergeState::Blocked(_));
        return Ok(Some(PrMergeState::Pending));
    }
    if let Some(reason) = failed {
        return Ok(Some(PrMergeState::Blocked(reason.into())));
    }
    Ok(None)
}

fn evaluate_unreported_policy_ok(
    status: &PullRequestStatus,
    checks: &[StatusCheck],
    required: &RequiredChecks,
    assessment: PolicyGates,
    wait: BlockedCheckWait<'_>,
    state: PrMergeState,
    unreported: &mut UnreportedChecks,
) -> PrMergeState {
    let owed = owed_checks(wait);
    if !required.checks.is_empty() || !assessment.required.is_empty() {
        unreported.note_branch_rule_policy(required.clone(), assessment.required.clone());
    } else {
        unreported.note_unrequired_base_policy(required.clone());
    }
    if !assessment.failed.is_empty() {
        return PrMergeState::Blocked(
            format!("required check '{}' failed", assessment.failed[0]).into(),
        );
    }
    if !assessment.missing.is_empty() || !assessment.pending.is_empty() {
        unreported.head_workflow_present = assessment.head_workflow_present;
        unreported.no_required_check_run = assessment.every_required_missing
            && assessment.pending.is_empty()
            && assessment.failed.is_empty()
            && required.checks.is_empty();
        unreported.last = if assessment.missing.is_empty() {
            UnreportedWait::Pending(assessment.pending)
        } else {
            UnreportedWait::Missing(assessment.missing)
        };
        return PrMergeState::Pending;
    }
    let gating_failed = unreported.gating_failed_checks(status, owed);
    if !gating_failed.is_empty() {
        return if unreported.observed_policy.has_branch_rules() {
            PrMergeState::Blocked(format!("required check '{}' failed", gating_failed[0].1).into())
        } else {
            state
        };
    }
    let optional_failed = unreported
        .observed_policy
        .optional_failed_names(status, owed);
    // The rollup can report checks still running before either policy
    // view identifies them as required. Owner landing may keep
    // observing within its existing deadline, but BLOCKED grants no
    // merge authority. Completion without auto-fix stops instead.
    // A failed policy gate still keeps its refusal.
    if matches!(wait, BlockedCheckWait::Owner(_))
        && optional_failed.is_empty()
        && checks
            .iter()
            .any(|check| check.state == Some(CheckState::Pending))
    {
        let running: Vec<String> = checks
            .iter()
            .filter(|check| check.state == Some(CheckState::Pending))
            .map(StatusCheck::display_name)
            .collect();
        unreported.last = UnreportedWait::RollupPending(running);
        return PrMergeState::Pending;
    }
    // Nothing is owed and every required check explicitly succeeded,
    // yet the provider still reads BLOCKED: its merge state can lag
    // seconds behind the last required check going green [ORB-22350].
    // Re-poll it for the same bounded grace an unreadable policy gets,
    // within the caller's existing deadline (this branch is only
    // reached with one); a genuine block still returns BLOCKED after
    // the bound and is never bypassed. Auto-fix keeps its own
    // unsettled grace.
    let required_passed = (!required.checks.is_empty()
        && required
            .checks
            .iter()
            .all(|check| check.owed_state == Some(CheckState::Passed)))
        || (!assessment.required.is_empty()
            && checks.iter().any(|check| {
                unreported.observed_policy.is_required(check)
                    && check.owed_state == Some(CheckState::Passed)
            }));
    let rollup_ready_for_lag = if optional_failed.is_empty() {
        !checks.is_empty()
            && checks
                .iter()
                .all(|check| check.owed_state == Some(CheckState::Passed))
    } else {
        matches!(wait, BlockedCheckWait::Owner(_))
            && checks.iter().any(|check| {
                unreported.observed_policy.is_required(check)
                    && check.owed_state == Some(CheckState::Passed)
            })
            && checks.iter().all(|check| {
                if unreported.observed_policy.is_required_on(status, check)
                    || ObservedCheckPolicy::is_review_owed(check, owed)
                {
                    check.owed_state == Some(CheckState::Passed)
                } else {
                    check.owed_state == Some(CheckState::Passed)
                        || check.state == Some(CheckState::Failed)
                }
            })
    };
    match wait {
        BlockedCheckWait::Owner(_) | BlockedCheckWait::Completion
            if required_passed
                && rollup_ready_for_lag
                && unreported.lagging_blocked_polls < UNSETTLED_BLOCKED_POLLS =>
        {
            unreported.lagging_blocked_polls += 1;
            unreported.last = UnreportedWait::LaggingMergeState;
            PrMergeState::Pending
        }
        BlockedCheckWait::Owner(_) if !optional_failed.is_empty() => {
            PrMergeState::Blocked(PrMergeBlock::held(
                format!(
                    "required reviews or checks are not satisfied (only optional check(s) failed: {})",
                    optional_failed.join(", ")
                ),
                DeliveryRefusal::RequirementsUnsatisfied,
            ))
        }
        _ => state,
    }
}

/// Auto-fix applies the same grace in its own BLOCKED verdict.
fn evaluate_unreported_policy_err(
    status: &PullRequestStatus,
    wait: BlockedCheckWait<'_>,
    state: PrMergeState,
    unreported: &mut UnreportedChecks,
    why: CurrentGatesError,
) -> PrMergeState {
    let owed = owed_checks(wait);
    let optional_failed = unreported
        .observed_policy
        .optional_failed_names(status, owed);
    let optional_only_owner = matches!(wait, BlockedCheckWait::Owner(_))
        && unreported.observed_policy.has_branch_rules()
        && !optional_failed.is_empty()
        && unreported.gating_failed_checks(status, owed).is_empty();
    if optional_only_owner && matches!(why, CurrentGatesError::NoWaitBudget) {
        return PrMergeState::Blocked(PrMergeBlock::held(
            format!(
                "required reviews or checks are not satisfied (only optional check(s) failed: {})",
                optional_failed.join(", ")
            ),
            DeliveryRefusal::RequirementsUnsatisfied,
        ));
    }
    match wait {
        BlockedCheckWait::Owner(_) | BlockedCheckWait::Completion
            if unreported.unsettled_polls < UNSETTLED_BLOCKED_POLLS =>
        {
            unreported.unsettled_polls += 1;
            unreported.last = UnreportedWait::Unsettled(why.to_string());
            PrMergeState::Pending
        }
        BlockedCheckWait::Owner(_) if optional_only_owner => {
            PrMergeState::Blocked(PrMergeBlock::held(
                format!(
                    "required reviews or checks are not satisfied (only optional check(s) failed: {}; branch policy is unreadable: {why})",
                    optional_failed.join(", ")
                ),
                DeliveryRefusal::RequirementsUnsatisfied,
            ))
        }
        _ => state,
    }
}

/// The checks current branch policy requires that the observed head has not
/// reported at all, and those it reported still running, from the same
/// authenticated current-gates read a base update is held to. A check the
/// head reported, in any state, is not missing.
fn unreported_required_checks(
    view: &ReadView<'_>,
    workspace: &Path,
    pr: &str,
    status: &PullRequestStatus,
    deadline_ms: Option<u64>,
) -> Result<PolicyGates, CurrentGatesError> {
    let deadline_ms = deadline_ms.ok_or(CurrentGatesError::NoWaitBudget)?;
    let (Some(head), Some(branch), Some(base)) = (
        status.head_sha.as_deref(),
        status.head_branch.as_deref(),
        status.base_branch.as_deref(),
    ) else {
        return Err(CurrentGatesError::NoHeadAndBase);
    };
    read_current_gates(
        view,
        json!({
            "workspace_path":workspace.to_string_lossy(),"pr":pr,"head_sha":head,
            "head_branch":branch,"base_branch":base,"deadline_ms":deadline_ms,
        }),
    )?
    .into_policy()
}

/// [ORB-34907] Hold a head the provider reports mergeable until every hosted
/// check the before-landing review owed the pull request reports an explicit
/// success. Branch protection counts a skipped or neutral required check as
/// satisfied, but the review left that job to run, not to be skipped, so the
/// head keeps waiting within the caller's budget instead of merging. A failed
/// or unreadable owed check blocks. Any state other than mergeable, and an
/// empty `owed`, pass through.
pub(in crate::executor::automation::vcs) fn hold_for_owed_hosted_checks(
    status: &PullRequestStatus,
    state: PrMergeState,
    owed: &[String],
    unreported: &mut UnreportedChecks,
) -> PrMergeState {
    if !matches!(state, PrMergeState::Mergeable) {
        return state;
    }
    let comparison = match unreported.fresh_required_checks(status.head_sha.as_deref()) {
        Some(newer) => Requirements(owed).verify_pair(
            status.status_checks.as_deref().unwrap_or_default(),
            &newer.contexts,
        ),
        None => OwedHostedChecksComparison::Agreed(Requirements(owed).verify(status)),
    };
    match comparison {
        OwedHostedChecksComparison::Agreed(OwedHostedChecks::Passed) => state,
        OwedHostedChecksComparison::Agreed(OwedHostedChecks::Waiting(names)) => {
            unreported.last = UnreportedWait::OwedHosted(names);
            PrMergeState::Pending
        }
        OwedHostedChecksComparison::Agreed(OwedHostedChecks::Failed(reason)) => {
            PrMergeState::Blocked(reason.into())
        }
        OwedHostedChecksComparison::Disagreed(names) => {
            unreported.note_inconsistent_evidence(names);
            PrMergeState::Pending
        }
    }
}

/// For each owner-owed check name that matched a check run only through its
/// `<workflow> / <job>` display name on the full pull-request status read,
/// record its bare check-run name when that bare name is unique among check
/// runs in the rollup. Exact matches need no alias, and ambiguous or absent
/// names stay unaliased so lightweight polling never guesses a `" / "` split.
pub(super) fn owed_check_run_aliases(
    checks: &[StatusCheck],
    owed: &[String],
) -> BTreeMap<String, String> {
    let mut bare_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for check in checks {
        if check.is_check_run
            && let Some(name) = check.name.as_deref()
        {
            *bare_counts.entry(name).or_insert(0) += 1;
        }
    }
    let mut aliases = BTreeMap::new();
    for raw_owed in owed {
        let owed_name = raw_owed.trim();
        if owed_name.is_empty() {
            continue;
        }
        let mut matched_bare: Option<&str> = None;
        let mut skip = false;
        for check in checks {
            if !check.is_check_run || !check.matches_name(owed_name) {
                continue;
            }
            let Some(bare) = check.name.as_deref() else {
                continue;
            };
            if bare == owed_name || bare_counts.get(bare).copied().unwrap_or(0) != 1 {
                skip = true;
                break;
            }
            if let Some(prev) = matched_bare
                && prev != bare
            {
                skip = true;
                break;
            }
            matched_bare = Some(bare);
        }
        if !skip && let Some(bare) = matched_bare {
            aliases.insert(owed_name.to_string(), bare.to_string());
        }
    }
    aliases
}

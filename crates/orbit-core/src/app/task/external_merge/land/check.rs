//! Required-check and Bubblewrap evidence on a head about to merge.

use orbit_common::OrbitError;
use orbit_types::workflow::{ObservedEvidence, PostHandoffEvidence, UnmetCriteriaReport};

use super::model::DeliveryMergeOutcome;
use crate::app::task;
use crate::app::task::external_merge::candidate::landing_checks_required;
use crate::app::task::external_merge::model::HeadObservedEvidence;
use crate::app::task::{TaskRecordUpdateParams, TaskRecords};
use crate::runtime::Host;
use crate::runtime::Stored;
use crate::runtime::task_pr_forge::PullRequestBlockers;

pub(super) fn bubblewrap_landing_evidence(
    rt: &Host,
    id: &str,
    number: u64,
    blockers: &PullRequestBlockers,
) -> Result<Option<ObservedEvidence>, OrbitError> {
    let history = task::get_task_history(rt.stored(), id)?;
    let report = match UnmetCriteriaReport::current_unmet(&history) {
        Ok(Some(report))
            if report
                .owed_kinds()
                .contains(&PostHandoffEvidence::BubblewrapTests) =>
        {
            report
        }
        Ok(_) => return Ok(None),
        Err(reason) => return Err(OrbitError::PolicyDenied(reason)),
    };
    let head = &blockers.head_sha;
    let pending = || {
        format!(
            "required checks and the deferred Bubblewrap tests must pass on pull request #{number} head {head}"
        )
    };
    if blockers.requires_status_checks != Some(true)
        || blockers.passed_required_checks.is_empty()
        || !blockers.unreported_required_checks.is_empty()
        || !blockers.inconclusive_required_checks.is_empty()
    {
        return Err(OrbitError::PolicyDenied(pending()));
    }
    let observed = match rt.task_pr_forge().hosted_bubblewrap_tests(
        &rt.base().paths().repo_root,
        number,
        head,
        false,
    ) {
        Ok(Some(observed)) => observed,
        Ok(None) => return Err(OrbitError::PolicyDenied(pending())),
        Err(error) => return Err(OrbitError::PolicyDenied(format!("{}: {error}", pending()))),
    };
    let mut observed = [
        observed,
        landing_checks_required(),
        ObservedEvidence::new(PostHandoffEvidence::Merged, ""),
    ];
    let settlement = report.settle_with(&observed);
    if let Some(hold) = settlement.hold {
        return Err(OrbitError::PolicyDenied(format!("{}: {hold}", pending())));
    }
    // Retain only evidence this task needed, rather than the complete CI inventory.
    observed[0].bubblewrap_tests.retain(|test| {
        report
            .criteria
            .iter()
            .any(|criterion| criterion.bubblewrap_tests.contains(test))
    });
    let [bubblewrap, ..] = observed;
    Ok(Some(bubblewrap))
}

/// Check whether `blockers` satisfies every required-check gate for merging
/// pull request `number`.
pub(super) fn check_required_checks_ready(
    number: u64,
    blockers: &PullRequestBlockers,
    require_passed_check: bool,
) -> Option<DeliveryMergeOutcome> {
    if !blockers.failed_required_checks.is_empty() || !blockers.pending_required_checks.is_empty() {
        return Some(DeliveryMergeOutcome::ChecksNotReady {
            failed: blockers.failed_required_checks.clone(),
            pending: blockers.pending_required_checks.clone(),
        });
    }
    if let Some(detail) = incomplete_required_checks_reason(blockers) {
        return Some(DeliveryMergeOutcome::CriteriaNotReady {
            reason: format!(
                "complete required-check proof is unavailable for pull request #{number} head {}: {detail}",
                blockers.head_sha
            ),
        });
    }
    if require_passed_check && blockers.passed_required_checks.is_empty() {
        return Some(DeliveryMergeOutcome::ChecksNotReady {
            failed: blockers.failed_required_checks.clone(),
            pending: blockers.pending_required_checks.clone(),
        });
    }
    None
}

/// Why `blockers` does not prove every required check from the base's rulesets
/// and classic branch protection passed explicitly on the head. Returns `None`
/// when the policy is readable and every required check passed explicitly
/// (including an empty policy with zero checks on the head).
pub(crate) fn incomplete_required_checks_reason(blockers: &PullRequestBlockers) -> Option<String> {
    if blockers.requires_status_checks.is_none() {
        return Some(match &blockers.policy_read_failure {
            Some(why) => format!("required-check policy could not be read ({why})"),
            None => "required-check policy is unreadable".to_string(),
        });
    }
    if !blockers.unreported_required_checks.is_empty() {
        return Some(format!(
            "required checks have not reported yet: {:?}",
            blockers.unreported_required_checks
        ));
    }
    if !blockers.inconclusive_required_checks.is_empty() {
        return Some(format!(
            "required checks are inconclusive (skipped or neutral): {:?}",
            blockers.inconclusive_required_checks
        ));
    }
    if blockers.requires_status_checks == Some(true) && blockers.passed_required_checks.is_empty() {
        return Some("no required check has passed on the head".to_string());
    }
    None
}

/// The checks in `owed` that have no explicit success among the required
/// checks on the head: not reported as passed, or only skipped or neutral.
/// Names compare ignoring case and surrounding space.
pub(super) fn unproven_owed_checks(owed: &[String], blockers: &PullRequestBlockers) -> Vec<String> {
    let same = |left: &str, right: &str| left.trim().eq_ignore_ascii_case(right.trim());
    owed.iter()
        .filter(|name| {
            !blockers
                .passed_required_checks
                .iter()
                .any(|passed| same(passed, name))
                || blockers
                    .inconclusive_required_checks
                    .iter()
                    .any(|inconclusive| same(inconclusive, name))
        })
        .cloned()
        .collect()
}

/// Every required check passed on the head about to merge: at least one
/// passed, and none failed, is pending, went unreported or is inconclusive. A
/// skipped or neutral check is inconclusive, so it withholds this evidence
/// even when the merge itself succeeds. `None` otherwise, so a criterion owed
/// to the required checks keeps holding. Other completion routes apply their
/// own documented rules.
pub(in crate::app::task::external_merge) fn required_checks_evidence(
    number: u64,
    blockers: &PullRequestBlockers,
    merge_commit: &str,
) -> Option<HeadObservedEvidence> {
    (blockers.failed_required_checks.is_empty()
        && blockers.pending_required_checks.is_empty()
        && blockers.unreported_required_checks.is_empty()
        && blockers.inconclusive_required_checks.is_empty()
        && !blockers.passed_required_checks.is_empty())
    .then(|| {
        HeadObservedEvidence::new(
            number,
            blockers.head_sha.clone(),
            Some(merge_commit.to_string()),
            ObservedEvidence::new(
                PostHandoffEvidence::RequiredChecks,
                format!(
                    "pull request #{number} required checks passed on head {}: {}",
                    blockers.head_sha,
                    blockers.passed_required_checks.join(", ")
                ),
            ),
        )
    })
}

/// Record on task `id` the required-check evidence of the merge Orbit just
/// made, so a settlement that cannot verify that merge in this call (a failed
/// post-merge read, a lost process) still proves its checks when it retries.
/// The merge has already happened, so a failed write is logged, not returned:
/// this call's settlement still carries the evidence, and a later one holds.
pub(super) fn record_pre_merge_evidence(rt: &Stored, id: &str, evidence: &HeadObservedEvidence) {
    let entry = evidence.history_entry(chrono::Utc::now(), task::SYSTEM_ACTOR_LABEL);
    if let Err(error) = rt.stores().task_records().update(
        id,
        TaskRecordUpdateParams {
            actor: task::SYSTEM_ACTOR_LABEL.to_string(),
            append_history: vec![entry],
            ..TaskRecordUpdateParams::default()
        },
    ) {
        tracing::warn!(
            target: "orbit.core.external_merge",
            task_id = id,
            error = %error,
            "merged a delivery pull request but could not record its required-check evidence"
        );
    }
}

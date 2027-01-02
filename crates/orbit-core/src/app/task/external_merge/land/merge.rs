//! Judge a delivery pull request a second time and ask the forge to merge it.

use orbit_common::OrbitError;
use orbit_types::task::Task;
use std::time::{Duration, Instant};

use super::check::{
    bubblewrap_landing_evidence, check_required_checks_ready, record_pre_merge_evidence,
    required_checks_evidence, unproven_owed_checks,
};
use super::model::{
    DeliveryMergeOutcome, DeliveryMergePin, KnownMergeBlockers, MERGEABILITY_UNKNOWN_BACKOFF_SECS,
    MERGEABILITY_UNKNOWN_BUDGET, ensure_delivery_target_branch, landing_refused,
};
use crate::app::port::TaskReview;
use crate::app::task;
use crate::app::task::TaskReviewPort;
use crate::app::task::external_merge::candidate::stopped_publication_mismatch;
use crate::app::task::external_merge::model::HeadObservedEvidence;
use crate::app::task::external_merge::{
    PullRequestMerge, PullRequestMergeAttribution, audited_forge_merge, clear_delivery_merge,
    confirm_forge_merge_base,
};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::task_pr_forge::{PullRequestMergeOutcome, TaskPrForge};

/// Merge at the checked head on the expected target. An owner may also
/// require a previously judged head or a complete required-check read.
pub(in crate::app::task::external_merge) fn merge_delivery_pull_request(
    rt: &Run,
    id: &str,
    number: u64,
    pin: DeliveryMergePin<'_>,
    require_passed_check: bool,
    attribution: &PullRequestMergeAttribution<'_>,
    before_merge: impl FnOnce(&str) -> Result<(), OrbitError>,
) -> Result<DeliveryMergeOutcome, OrbitError> {
    let repo_root = rt.base().paths().repo_root.clone();
    let forge = rt.host().task_pr_forge();
    let virtual_wait = cfg!(all(debug_assertions, any(test, feature = "test-support")))
        && rt.base().environment().virtual_mergeability_wait;
    let blockers = match await_known_merge_blockers(number, forge, &repo_root, virtual_wait)? {
        KnownMergeBlockers::Ready(blockers) => *blockers,
        KnownMergeBlockers::Unavailable(reason) => {
            return Ok(DeliveryMergeOutcome::BlockersUnavailable { reason });
        }
    };
    if let Some(publication) = pin.publication
        && let Some(reason) = stopped_publication_mismatch(
            rt,
            publication,
            &blockers.pull,
            Some(pin.base),
            &blockers.head_sha,
        )
    {
        return Err(landing_refused(id, reason));
    }
    if pin.head.is_some_and(|head| head != blockers.head_sha)
        || pin
            .head_branch
            .is_some_and(|branch| branch != blockers.pull.head_branch)
    {
        return Ok(DeliveryMergeOutcome::HeadChanged);
    }
    if blockers.conflicting {
        return Ok(DeliveryMergeOutcome::Conflicting);
    }
    let task = task::get_task(rt.stored(), id)?;
    if !TaskReview(rt).handoff_landing_review_ready(&task, Some(&blockers.head_sha), None)? {
        return Ok(DeliveryMergeOutcome::ReviewNotSettled);
    }
    let refreshed_head =
        head_is_refreshed_past_reviewed_commit(rt.stored(), &task, &blockers.head_sha)?;
    let require_passed_check = require_passed_check || refreshed_head;
    if let Some(outcome) = check_required_checks_ready(number, &blockers, require_passed_check) {
        return Ok(outcome);
    }
    // [ORB-34907] Branch protection counts a skipped or neutral required
    // check as satisfied. A hosted job the review owed the pull request
    // must have run: until it reports an explicit success, landing waits.
    let owed = TaskReview(rt).landing_owed_hosted_checks(&task)?;
    let unproven = unproven_owed_checks(&owed, &blockers);
    if !unproven.is_empty() {
        return Ok(DeliveryMergeOutcome::ChecksNotReady {
            failed: Vec::new(),
            pending: unproven,
        });
    }
    let base = forge
        .lease_pull_request(&repo_root, &format!("#{number}"))?
        .filter(|bound| bound.number == number && !bound.merged)
        .map(|bound| bound.base_branch);
    if let Err(reason) = ensure_delivery_target_branch(number, base.as_deref(), pin.base) {
        return Ok(DeliveryMergeOutcome::TargetBranchChanged { reason });
    }
    if let Some(url) = pin.url
        && forge.open_pull_request_url(&repo_root, number)?.as_deref() != Some(url)
    {
        return Ok(DeliveryMergeOutcome::BlockersUnavailable {
            reason: format!(
                "open pull request #{number} does not match the repository of its publication"
            ),
        });
    }
    let bubblewrap = match bubblewrap_landing_evidence(rt.host(), id, number, &blockers) {
        Ok(evidence) => evidence,
        Err(OrbitError::PolicyDenied(reason)) => {
            return Ok(DeliveryMergeOutcome::CriteriaNotReady { reason });
        }
        Err(error) => return Err(error),
    };
    let message = orbit_engine::compose_squash_merge_message(
        rt.base().env(),
        &repo_root,
        std::slice::from_ref(&task),
        crate::runtime::pr_config(rt.base()),
        base.as_deref(),
        &blockers.head_sha,
        number,
    );
    // Immediately before the merge, and before `before_merge` records any
    // durable merge intent, the blockers and base this pull request was
    // judged on are reread. `before_merge` only checks and writes local state.
    // GitHub conditions the merge only on the head: a change in the seconds
    // between this read and the request is not detected.
    let fresh = match confirm_forge_merge_base(forge, &repo_root, number, &blockers) {
        Ok(fresh) => fresh,
        Err(reason) => return Ok(DeliveryMergeOutcome::TargetBranchChanged { reason }),
    };
    if fresh.head_sha != blockers.head_sha || fresh.pull.head_branch != blockers.pull.head_branch {
        return Ok(DeliveryMergeOutcome::HeadChanged);
    }
    if fresh.conflicting {
        return Ok(DeliveryMergeOutcome::Conflicting);
    }
    if let Some(outcome) = check_required_checks_ready(number, &fresh, require_passed_check) {
        return Ok(outcome);
    }
    let unproven = unproven_owed_checks(&owed, &fresh);
    if !unproven.is_empty() {
        return Ok(DeliveryMergeOutcome::ChecksNotReady {
            failed: Vec::new(),
            pending: unproven,
        });
    }
    if bubblewrap.is_some()
        && (fresh.requires_status_checks != Some(true) || fresh.passed_required_checks.is_empty())
    {
        return Ok(DeliveryMergeOutcome::CriteriaNotReady {
            reason: format!(
                "required checks and the deferred Bubblewrap tests must pass on pull request #{number} head {}",
                fresh.head_sha
            ),
        });
    }
    before_merge(&fresh.head_sha)?;
    // The last read before the send. A refusal here sent nothing, and the caller
    // settles whatever intent `before_merge` recorded.
    let delivery_run = pin.delivery_run.or(attribution.run_id);
    let clearance = clear_delivery_merge(rt, id, delivery_run)?;
    match audited_forge_merge(
        rt.stored(),
        forge,
        &repo_root,
        &PullRequestMerge {
            number,
            head_sha: &fresh.head_sha,
            message: &message,
        },
        clearance,
        attribution,
    )? {
        PullRequestMergeOutcome::Merged { merge_commit } => {
            let mut pre_merge: Vec<_> = required_checks_evidence(number, &fresh, &merge_commit)
                .into_iter()
                .collect();
            if let Some(evidence) = bubblewrap {
                pre_merge.push(HeadObservedEvidence::new(
                    number,
                    &fresh.head_sha,
                    Some(merge_commit.clone()),
                    evidence,
                ));
            }
            for evidence in &pre_merge {
                record_pre_merge_evidence(rt.stored(), id, evidence);
            }
            Ok(DeliveryMergeOutcome::Merged {
                head_sha: fresh.head_sha,
                merge_commit,
                pre_merge,
            })
        }
        PullRequestMergeOutcome::BaseModified { reason } => {
            Ok(DeliveryMergeOutcome::BaseModified { reason })
        }
        PullRequestMergeOutcome::Refused { reason } => {
            Ok(DeliveryMergeOutcome::ForgeRefused { reason })
        }
        PullRequestMergeOutcome::NotSent { reason } => Ok(DeliveryMergeOutcome::NotSent { reason }),
    }
}

/// Whether `task` has a recorded review certificate whose reviewed commit
/// differs from `head_sha` (meaning `head_sha` is a refreshed head on
/// which required checks must explicitly pass before landing).
fn head_is_refreshed_past_reviewed_commit(
    rt: &Stored,
    task: &Task,
    head_sha: &str,
) -> Result<bool, OrbitError> {
    use orbit_types::workflow::{REVIEW_GATE_ARTIFACT, ReviewCertificate};
    let Some(artifact) = task::get_task_artifact(rt, &task.id, REVIEW_GATE_ARTIFACT)? else {
        return Ok(false);
    };
    let Ok(certificate) = serde_json::from_slice::<ReviewCertificate>(&artifact.content) else {
        return Ok(false);
    };
    Ok(certificate.final_candidate.commit != head_sha)
}

/// Read what holds `number` back, waiting out GitHub's `UNKNOWN` mergeability
/// window. A conflict, a closed pull request and any other forge error return
/// on the first read.
fn await_known_merge_blockers(
    number: u64,
    forge: &dyn TaskPrForge,
    repo_root: &std::path::Path,
    virtual_wait: bool,
) -> Result<KnownMergeBlockers, OrbitError> {
    let started = Instant::now();
    let mut virtual_elapsed = virtual_wait.then_some(Duration::ZERO);
    let mut attempt = 0_u32;
    loop {
        match forge.pull_request_blockers(repo_root, number) {
            Ok(Some(blockers)) => return Ok(KnownMergeBlockers::Ready(Box::new(blockers))),
            Ok(None) => {
                return Ok(KnownMergeBlockers::Unavailable(format!(
                    "the forge cannot say what holds pull request #{number} back"
                )));
            }
            Err(OrbitError::PullRequestMergeabilityUnknown { .. }) => {
                let elapsed = virtual_elapsed.unwrap_or_else(|| started.elapsed());
                let remaining = MERGEABILITY_UNKNOWN_BUDGET.saturating_sub(elapsed);
                // One more step than the documented backoff, so a clock that
                // does not advance cannot spin.
                if remaining.is_zero() || attempt > MERGEABILITY_UNKNOWN_BACKOFF_SECS.len() as u32 {
                    return Ok(KnownMergeBlockers::Unavailable(
                        OrbitError::PullRequestMergeabilityUnknown { number }.to_string(),
                    ));
                }
                let delay = mergeability_backoff(attempt, remaining);
                attempt = attempt.saturating_add(1);
                if delay.is_zero() {
                    return Ok(KnownMergeBlockers::Unavailable(
                        OrbitError::PullRequestMergeabilityUnknown { number }.to_string(),
                    ));
                }
                tracing::debug!(
                    target: "orbit.core.external_merge",
                    pull_request = number,
                    wait_secs = delay.as_secs(),
                    "landing waits while GitHub computes mergeability"
                );
                if let Some(elapsed) = virtual_elapsed.as_mut() {
                    *elapsed = elapsed.saturating_add(delay);
                } else {
                    std::thread::sleep(delay);
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn mergeability_backoff(attempt: u32, remaining: Duration) -> Duration {
    let step = MERGEABILITY_UNKNOWN_BACKOFF_SECS
        .get(usize::try_from(attempt).unwrap_or(usize::MAX))
        .copied()
        .unwrap_or(40);
    Duration::from_secs(step).min(remaining)
}

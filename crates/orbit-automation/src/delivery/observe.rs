//! Monotonic bounded observation; no observation certifies examination.

use orbit_types::workflow::automation::{
    AutomationState, CoverageClass, ExcludedDelivery, SecurityRiskPolicy, SourcePage,
};

use super::risk::SecurityRiskClassifier;
use crate::{AutomationError, DeferredReason};

pub(super) fn apply(
    state: &AutomationState,
    page: SourcePage,
    coverage: CoverageClass,
    security_policy: Option<&SecurityRiskPolicy>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<AutomationState, AutomationError> {
    apply_with_commit_limit(state, page, coverage, security_policy, now, 200)
}

/// Replay applies its full admitted range; ordinary observation keeps its
/// smaller page bound. All other page and debt checks are shared.
pub(super) fn apply_with_commit_limit(
    state: &AutomationState,
    page: SourcePage,
    coverage: CoverageClass,
    security_policy: Option<&SecurityRiskPolicy>,
    now: chrono::DateTime<chrono::Utc>,
    commit_limit: usize,
) -> Result<AutomationState, AutomationError> {
    let invalid = || AutomationError::Deferred(DeferredReason::SourcePageInvalid);
    let classifier =
        if coverage == CoverageClass::ScopedSecurityReviewV1 || security_policy.is_some() {
            Some(SecurityRiskClassifier::compile(security_policy)?)
        } else {
            None
        };

    // A page must resume exactly where the cursor stands, stay within its bounds,
    // and end on the revision it claims to reach.
    if page.from != state.observed
        || page.commits.len() > commit_limit
        || page.deliveries.len() > 50
        || page
            .commits
            .last()
            .is_some_and(|sha| sha != &page.through.commit)
        || (page.commits.is_empty() && page.from != page.through)
    {
        return Err(invalid());
    }

    let mut next = state.clone();

    for sha in &page.commits {
        if next.pending_commits.contains(sha) {
            return Err(invalid());
        }
        next.pending_commits.push(sha.clone());
    }

    if next.pending_commits.len() > 5000 {
        return Err(AutomationError::Deferred(
            DeferredReason::SourceBackpressure,
        ));
    }

    for (sha, association) in page.associations {
        if next.pending_commits.contains(&sha) {
            next.associations.insert(sha, association);
        }
    }

    for (sha, retry) in page.lookup_retries {
        if next.pending_commits.contains(&sha) {
            next.lookup_retries.insert(sha, retry);
        }
    }

    for delivery in page.deliveries {
        if delivery.key.is_empty()
            || delivery.repository != state.repository
            || delivery.branch != state.branch
            || delivery.commits.is_empty()
            || delivery.evidence_digest.is_empty()
            || delivery.evidence_reference.is_empty()
        {
            return Err(invalid());
        }

        if state.waived.iter().any(|old| old.key == delivery.key)
            || state
                .excluded
                .iter()
                .any(|old| old.delivery.key == delivery.key)
        {
            continue;
        }

        if delivery.before.tree == delivery.after.tree {
            continue;
        }

        // Late provider evidence only creates debt for still-unexamined content.
        if !delivery
            .commits
            .iter()
            .any(|sha| next.pending_commits.contains(sha))
        {
            continue;
        }

        if !delivery
            .commits
            .iter()
            .all(|sha| next.pending_commits.contains(sha))
        {
            return Err(AutomationError::Deferred(
                DeferredReason::DeliveryCrossesBoundary,
            ));
        }

        // A repeated key is only tolerable when the provider restated identical evidence.
        if let Some(old) = next.pending.iter().find(|old| old.key == delivery.key) {
            if old != &delivery {
                return Err(AutomationError::Deferred(
                    DeferredReason::DeliveryEvidenceChanged,
                ));
            }
            continue;
        }

        if next
            .pending
            .iter()
            .any(|old| old.commits.iter().any(|sha| delivery.commits.contains(sha)))
        {
            return Err(AutomationError::Deferred(
                DeferredReason::DeliveryGroupingAmbiguous,
            ));
        }

        for sha in &delivery.commits {
            next.unresolved.remove(sha);
        }

        // Proven before-PR coverage is an exclusion only for ordinary code review.
        // The retired `integrated_qa_v1` contract and `scoped_security_review_v1`
        // ignore it so a skipped/ordinary review never bypasses security coverage.
        if coverage == CoverageClass::LandedCodeReviewV1
            && let Some(exclusion) = page.exclusions.get(&delivery.key)
        {
            next.excluded.push(ExcludedDelivery {
                delivery,
                exclusion: exclusion.clone(),
                decided_at: now,
            });
            continue;
        }

        if let Some(classifier) = &classifier {
            let paths = page.delivery_paths.get(&delivery.key).map(Vec::as_slice);
            let classified = classifier.classify_delivery(&delivery, paths);
            next.risk_classifications
                .insert(delivery.key.clone(), classified);
        }

        next.pending.push(delivery);
    }

    // Only commits no delivery accounted for stay recorded as unresolved.
    for (sha, reason) in page.unresolved {
        if next.pending_commits.contains(&sha)
            && !next.pending.iter().any(|d| d.commits.contains(&sha))
            && !next
                .excluded
                .iter()
                .any(|excluded| excluded.delivery.commits.contains(&sha))
        {
            next.unresolved.insert(sha, reason);
        }
    }

    next.pending.sort_by_key(|d| {
        next.pending_commits
            .iter()
            .position(|sha| sha == &d.after.commit)
    });
    next.observed = page.through;
    next.lookup_retries
        .retain(|sha, _| next.unresolved.contains_key(sha) && !next.associations.contains_key(sha));

    if next.pending.len() > 1000 {
        return Err(AutomationError::Deferred(
            DeferredReason::SourceBackpressure,
        ));
    }

    Ok(next)
}

/// Drop a proven-covered prefix so it cannot stall later observation.
///
/// This advances the scheduling cursor only. It does not write an examination
/// receipt or turn excluded landings into review debt.
pub(super) fn retire_excluded_prefix(state: &AutomationState) -> Option<AutomationState> {
    crate::excluded_prefix::retire_longest(state)
}

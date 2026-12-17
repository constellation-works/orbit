//! State-member invariants use the same transaction and receipt tables.

use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_types::workflow::automation;
use orbit_types::workflow::automation::members::{
    MEMBER_CAPACITY, MemberAssessment, MemberAttempt, MemberBatchEvidence, MemberState,
};
use orbit_types::workflow::automation::{AcceptedCoverage, AutomationState};
use std::collections::BTreeSet;

pub(super) fn validate(
    previous: &AutomationState,
    next: &AutomationState,
    receipt: Option<&AcceptedCoverage>,
) -> Result<(), OrbitError> {
    let invalid = || OrbitError::InvalidInput("invalid member checkpoint transition".into());
    let old = previous.members.as_ref().ok_or_else(invalid)?;
    let new = next.members.as_ref().ok_or_else(invalid)?;

    // A member checkpoint touches member state only; the delivery projection and
    // its cursors must come through untouched.
    if previous.active.is_some()
        || next.active.is_some()
        || previous.covered != next.covered
        || previous.observed != next.observed
        || previous.pending != next.pending
        || previous.pending_commits != next.pending_commits
        || previous.waived != next.waived
        || previous.security_lookahead != next.security_lookahead
        || new.retained() > MEMBER_CAPACITY
        || new.failed.len() > MEMBER_CAPACITY
    {
        return Err(invalid());
    }

    // An in-flight attempt keeps its identity and may only advance by one retry;
    // before admission it may shrink to the members still admissible.
    if let Some(active) = &old.active {
        if let Some(updated) = &new.active {
            let batch_kept = active.members() == updated.members();
            let batch_shrunk = active.action_id.is_none()
                && updated.attempt == active.attempt
                && updated.batch_is_consistent()
                && updated.members().len() < active.members().len()
                && updated.members().iter().all(|member| {
                    active
                        .member_for(&member.key)
                        .is_some_and(|carried| carried == member)
                });
            if active.consumer != updated.consumer
                || active.kind != updated.kind
                || active.id != updated.id
                || !(batch_kept || batch_shrunk)
                || active.max_attempts != updated.max_attempts
                || active.deadline != updated.deadline
                || updated.attempt < active.attempt
                || updated.attempt > active.attempt + 1
                || (updated.attempt == active.attempt
                    && (updated.action_key != active.action_key
                        || (active.action_id.is_some() && updated.action_id != active.action_id)))
                || (updated.attempt > active.attempt
                    && (updated.action_id.is_some()
                        || updated.action_key
                            != automation::attempt_action_key(&active.id, updated.attempt)))
                || updated.attempt > active.max_attempts
            {
                return Err(invalid());
            }
        } else if receipt.is_none() && !every_member_settled(active, new, &BTreeSet::new()) {
            return Err(invalid());
        }
    }

    // A newly claimed attempt starts at attempt 1, unadmitted, over pending members.
    if old.active.is_none()
        && let Some(active) = &new.active
        && (active.consumer != previous.consumer
            || active.attempt != 1
            || active.max_attempts == 0
            || active.max_attempts > 6
            || !active.batch_is_consistent()
            || !active
                .members()
                .iter()
                .all(|member| new.pending.values().any(|pending| pending == member))
            || active.action_id.is_some()
            || active.exhausted
            || active.deadline <= active.retry_after)
    {
        return Err(invalid());
    }

    // Members a receipt certifies; the attempt's other members are the only
    // ones a new failed record may be written for.
    let mut certified = BTreeSet::new();
    if let Some(receipt) = receipt {
        let active = old.active.as_ref().ok_or_else(invalid)?;
        let evidence: MemberBatchEvidence =
            serde_json::from_slice(&receipt.evidence).map_err(|_| invalid())?;
        let bytes = active.identity_bytes().map_err(|_| invalid())?;

        if receipt.batch_id != active.id
            || active.action_id.as_ref() != Some(&receipt.action_id)
            || receipt.input_digest != sha256_hex(&bytes)
            || receipt.evidence_digest != sha256_hex(&receipt.evidence)
            || evidence.action_id != receipt.action_id
            || evidence.attempt_id != active.id
            || evidence.applied.is_empty()
            || new.active.is_some()
            || receipt.submitted_by != "system"
        {
            return Err(invalid());
        }

        // The receipt adds exactly one assessment per member it applied, each
        // certifying that member's own input, and retires every other member.
        let mut expected_assessments = old.assessed.clone();
        let mut applied = BTreeSet::new();
        for applied_member in &evidence.applied {
            let member = active
                .member_for(&applied_member.member_key)
                .ok_or_else(invalid)?;
            let assessment = new
                .assessed
                .get(&applied_member.member_key)
                .ok_or_else(invalid)?;
            if applied_member.action_id != receipt.action_id
                || applied_member.attempt_id != active.id
                || applied_member.input_fingerprint != member.fingerprint
                || applied_member.resulting_fingerprint.is_empty()
                || applied_member.result.is_null()
                || assessment.input_fingerprint != applied_member.input_fingerprint
                || assessment.resulting_fingerprint != applied_member.resulting_fingerprint
                || assessment.ready != applied_member.ready
                || assessment.receipt_id != active.id
                || !applied.insert(applied_member.member_key.clone())
            {
                return Err(invalid());
            }
            expected_assessments.insert(applied_member.member_key.clone(), assessment.clone());
        }

        if expected_assessments != new.assessed || !every_member_settled(active, new, &applied) {
            return Err(invalid());
        }
        certified = applied;
    } else if new.assessed.iter().any(|(key, assessment)| {
        old.assessed.get(key) != Some(assessment) && !rekeyed_assessment(old, new, key, assessment)
    }) {
        // Without a receipt an assessment may only be retired from working
        // state, or rekeyed unchanged from a legacy key to its own
        // `resulting_fingerprint`; its receipt stays durable.
        return Err(invalid());
    }

    let retiring = old.active.as_ref().filter(|_| new.active.is_none());
    if !failed_records_valid(old, new, retiring, &certified) {
        return Err(invalid());
    }

    Ok(())
}

/// Whether `(key, assessment)` is a one-to-one migration of an identical
/// assessment stored in `old` under a legacy key (e.g. a task id) to its own
/// `resulting_fingerprint` (e.g. a request id), with the legacy key removed
/// from `new`.
fn rekeyed_assessment(
    old: &MemberState,
    new: &MemberState,
    key: &str,
    assessment: &MemberAssessment,
) -> bool {
    key == assessment.resulting_fingerprint
        && old.assessed.iter().any(|(old_key, old_assessment)| {
            old_key != key && old_assessment == assessment && !new.assessed.contains_key(old_key)
        })
}

/// Failed records are append-only evidence [ORB-14177]. One may be written
/// only as the exact [`MemberAttempt::failure_record`] of the attempt this
/// checkpoint retires, for a member it carried and did not certify; a stored
/// record otherwise stays, is compacted to its own member's failure record,
/// or leaves once it suppresses nothing: its member is neither in flight nor
/// pending at the fingerprint it failed at.
fn failed_records_valid(
    old: &MemberState,
    new: &MemberState,
    retiring: Option<&MemberAttempt>,
    certified: &BTreeSet<String>,
) -> bool {
    let retired_record = |key: &str| {
        retiring
            .filter(|_| !certified.contains(key))
            .and_then(|active| active.failure_record(key))
    };

    let kept = old.failed.iter().all(|(key, failed)| {
        let Some(next) = new.failed.get(key) else {
            return new
                .active
                .as_ref()
                .is_none_or(|active| active.member_for(key).is_none())
                && !failed.member_for(key).is_some_and(|retired| {
                    new.pending
                        .get(key)
                        .is_some_and(|pending| pending.fingerprint == retired.fingerprint)
                });
        };
        next == failed
            || (failed.exhausted && failed.failure_record(key).as_ref() == Some(next))
            || retired_record(key).as_ref() == Some(next)
    });

    kept && new.failed.iter().all(|(key, next)| {
        old.failed.contains_key(key) || retired_record(key).as_ref() == Some(next)
    })
}

/// Whether every member of `active` outside `except` now holds this very
/// attempt's failure record, or was released for a fresh claim: the only ways
/// an attempt clears the slot without certifying a member. A released member
/// is no longer pending at the source the attempt froze [ORB-14476], so no
/// later claim can replay that source, and it needs no failure record.
fn every_member_settled(
    active: &MemberAttempt,
    new: &MemberState,
    except: &BTreeSet<String>,
) -> bool {
    active
        .members()
        .iter()
        .filter(|member| !except.contains(&member.key))
        .all(|member| {
            new.failed.get(&member.key) == active.failure_record(&member.key).as_ref()
                || new
                    .pending
                    .get(&member.key)
                    .is_none_or(|pending| pending.source != member.source)
        })
}

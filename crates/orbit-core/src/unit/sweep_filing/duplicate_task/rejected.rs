use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{
    Task, TaskComment, TaskHistoryEntry, TaskRelationType, TaskStatus, is_valid_orb_task_id,
};
use std::rc::Rc;

use super::lookup::DuplicateMatchKind;
use super::lookup::DuplicateTaskLookup;
use super::matching::{
    bounded_evidence, exact_anchors_match, exact_tokens, per_alert_ledger_bullets, recorded_alerts,
    searchable_task_raw_text,
};
use super::model::{
    CoverageAnchor, CoverageFingerprint, DuplicateCandidate, DuplicateMatchSource,
    DuplicateTaskMatch,
};

pub(super) enum RejectedTaskOwnership {
    SupersededBy(String),
    LegacyCoveredBy(String),
    OwnRejection,
}

/// A rejected task's creation history carries a decision other than
/// code-scanning alert evidence.
pub(super) struct MismatchedDecision;

pub(super) struct RejectedTaskOwner<'a> {
    pub(super) task: &'a Task,
    pub(super) ownership: RejectedTaskOwnership,
}

pub(super) fn resolve_rejected_task_ownership<'a, L>(
    lookup: &L,
    exact_tasks: &'a [Task],
) -> Result<Vec<RejectedTaskOwner<'a>>, OrbitError>
where
    L: DuplicateTaskLookup + ?Sized,
{
    let mut rejected = exact_tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Rejected)
        .collect::<Vec<_>>();
    if rejected.is_empty() {
        return Ok(Vec::new());
    }
    rejected.sort_by(|left, right| left.id.cmp(&right.id));
    let all_tasks = lookup.list_task_metadata()?;
    rejected
        .into_iter()
        .map(|task| {
            let superseding = all_tasks
                .iter()
                .filter(|owner| {
                    owner.relations.iter().any(|relation| {
                        matches!(relation.relation_type, TaskRelationType::Supersedes)
                            && relation.target == task.id
                    })
                })
                // Prefer a live owner, then use stable task order if several
                // replacements supersede the same source. Even a terminal
                // relation prevents fallback to misleading legacy prose.
                .min_by_key(|owner| (owner.status.is_terminal(), &owner.id));
            let ownership = if let Some(owner) = superseding {
                RejectedTaskOwnership::SupersededBy(owner.id.clone())
            } else {
                let comments = lookup.get_task_comments(&task.id)?;
                legacy_covering_owner_from_comments(&task.id, &comments).map_or(
                    RejectedTaskOwnership::OwnRejection,
                    RejectedTaskOwnership::LegacyCoveredBy,
                )
            };
            Ok(RejectedTaskOwner { task, ownership })
        })
        .collect()
}

pub(super) fn rejected_owner_match<L>(
    lookup: &L,
    candidate: &DuplicateCandidate,
    rejected: &[RejectedTaskOwner<'_>],
) -> Result<Option<DuplicateTaskMatch>, OrbitError>
where
    L: DuplicateTaskLookup + ?Sized,
{
    let Some(fingerprint) = &candidate.rejected_owner_fingerprint else {
        return Ok(None);
    };
    for owner in rejected {
        if !matches!(owner.ownership, RejectedTaskOwnership::OwnRejection) {
            continue;
        }
        let task = owner.task;
        let comments = lookup.get_task_comments(&task.id)?;
        let history = if fingerprint.colocated_alert.is_some() {
            lookup.get_task_history(&task.id)?
        } else {
            Rc::from([])
        };
        if !rejected_owner_fingerprint_matches(task, &comments, &history, fingerprint) {
            continue;
        }
        let mut anchors = vec![CoverageAnchor::new("rejected_task_id", task.id.as_str())];
        anchors.extend(fingerprint.anchors.iter().cloned());
        return Ok(Some(DuplicateTaskMatch {
            task_id: task.id.clone(),
            match_kind: DuplicateMatchKind::RejectedOwner,
            evidence: bounded_evidence(fingerprint.name, &anchors),
            source: DuplicateMatchSource::RejectedTask {
                task_id: task.id.clone(),
            },
        }));
    }
    Ok(None)
}

/// LEGACY READER — comment-only duplicate verdicts written before typed
/// ownership, including operator comments. Never called when an inbound
/// Supersedes relation exists, even if its owner has become terminal.
// compat-until: 2026-11-25 (04dc578243de, ORB-18752)
fn legacy_covering_owner_from_comments(
    rejected_id: &str,
    comments: &[TaskComment],
) -> Option<String> {
    let mut owner = None;
    for comment in comments {
        if let Some(found) = legacy_covering_owner_from_message(rejected_id, &comment.message) {
            owner = Some(found);
        }
    }
    owner
}

// Private to this module; exercised through the crate-root runtime tests.
fn legacy_covering_owner_from_message(rejected_id: &str, message: &str) -> Option<String> {
    const COVERING_OWNER_MARKERS: &[&str] = &[
        "duplicate of",
        "covering implementation",
        "covering task",
        "covering repair",
        "covering work",
        "covered by",
    ];
    let lowered = message.to_ascii_lowercase();
    let mut owner = None;
    for marker in COVERING_OWNER_MARKERS {
        let mut from = 0;
        while let Some(pos) = lowered[from..].find(marker) {
            let after = from + pos + marker.len();
            if let Some(id) = first_task_id_in(&message[after..])
                && id != rejected_id
            {
                owner = Some(id);
            }
            from = after;
        }
    }
    owner
}

fn first_task_id_in(text: &str) -> Option<String> {
    let mut current = String::new();
    for character in text.chars() {
        if character.is_ascii_alphanumeric() || character == '-' {
            current.push(character);
            continue;
        }
        if let Some(id) = take_task_id(&mut current) {
            return Some(id);
        }
    }
    take_task_id(&mut current)
}

fn take_task_id(current: &mut String) -> Option<String> {
    let candidate = std::mem::take(current);
    is_valid_orb_task_id(&candidate).then_some(candidate)
}

pub(super) fn is_task_not_found(error: &OrbitError) -> bool {
    matches!(
        error,
        OrbitError::NotFound {
            kind: NotFoundKind::Task,
            ..
        }
    )
}

pub(super) fn rejected_owner_fingerprint_matches(
    task: &Task,
    comments: &[TaskComment],
    history: &[TaskHistoryEntry],
    fingerprint: &CoverageFingerprint,
) -> bool {
    // Exact tokens, not `canonical_text`: a rule id or path that differs only
    // by `-`, `_`, `.` or case is a different finding, and the rejected-owner
    // contract files it again.
    let searchable = exact_tokens(&searchable_task_raw_text(task, comments));
    if fingerprint.colocated_fields.is_empty() {
        return exact_anchors_match(&searchable, fingerprint.anchors.iter());
    }
    // A binding that names an anchor this fingerprint does not carry cannot
    // be checked, so it must not suppress.
    if fingerprint.colocated_fields.iter().any(|field| {
        !fingerprint
            .anchors
            .iter()
            .any(|anchor| anchor.field == *field)
    }) {
        return false;
    }
    let (colocated, rest): (Vec<&CoverageAnchor>, Vec<&CoverageAnchor>) = fingerprint
        .anchors
        .iter()
        .partition(|anchor| fingerprint.colocated_fields.contains(&anchor.field));
    if !exact_anchors_match(&searchable, rest.iter().copied()) {
        return false;
    }
    if let Some(wanted) = &fingerprint.colocated_alert {
        match recorded_alerts(history) {
            Ok(Some(alerts)) => return alerts.contains(wanted),
            Ok(None) => {}
            // A mismatched creation decision never falls back to prose.
            Err(MismatchedDecision) => return false,
        }
    }
    match per_alert_ledger_bullets(&task.description) {
        Some(bullets) => bullets
            .iter()
            .any(|bullet| exact_anchors_match(&exact_tokens(bullet), colocated.iter().copied())),
        None => exact_anchors_match(&searchable, colocated.iter().copied()),
    }
}

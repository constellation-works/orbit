use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_types::task::{
    CodeScanningAlertEvidence, CodeScanningGroupEvidence, Task, TaskComment, TaskHistoryEntry,
    TaskStatus,
};
use serde_json::{Value, json};

use super::lookup::{DuplicateMatchKind, DuplicateTaskLookup};
use super::model::{
    ColocatedAlert, CoverageAnchor, CoverageFingerprint, DuplicateCandidate, DuplicateMatchSource,
    DuplicateTaskMatch, validate_candidate,
};
use super::rejected::{
    MismatchedDecision, RejectedTaskOwner, RejectedTaskOwnership, is_task_not_found,
    rejected_owner_match, resolve_rejected_task_ownership,
};

const MAX_EVIDENCE_FIELDS: usize = 6;

const MAX_EVIDENCE_CHARS: usize = 160;

/// Persisted heading written by `append_alert_ledger`. Rejected grouped tasks
/// already store these bytes; matching a renamed heading would stop binding
/// an alert to its own location and restore cross-alert suppression.
const PER_ALERT_LEDGER_HEADING: &str = "Per-alert evidence ledger";

/// Words the sweep writer emits as fixed labels. Their case is prose, so they
/// compare case-insensitively; every other token keeps its exact case.
const EXACT_LABEL_WORDS: [&str; 5] = ["alert", "rule", "location", "line", "lines"];

/// Find a still-open task covering `candidate`.
///
/// The tag query deliberately happens before the broader task listing. An
/// exact generated key is deterministic and sufficient by itself, so a broad
/// lookup is neither needed nor allowed to override it. Rejected exact-key
/// tasks are not coverage on their own; they may point at one still-open
/// owner through an inbound Supersedes relation (or a legacy duplicate comment),
/// or suppress the candidate when it opted into a rejected-owner fingerprint
/// that still matches.
pub(crate) fn find_covering_task<L>(
    lookup: &L,
    candidate: &DuplicateCandidate,
) -> Result<Option<DuplicateTaskMatch>, OrbitError>
where
    L: DuplicateTaskLookup + ?Sized,
{
    find_covering_task_at(lookup, candidate, chrono::Utc::now())
}

pub(crate) fn find_covering_task_at<L>(
    lookup: &L,
    candidate: &DuplicateCandidate,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<DuplicateTaskMatch>, OrbitError>
where
    L: DuplicateTaskLookup + ?Sized,
{
    let exact_metadata =
        lookup.list_task_metadata_by_tags(std::slice::from_ref(&candidate.exact_tag))?;
    if let Some(task) = exact_metadata
        .iter()
        .find(|task| !task.status.is_terminal())
    {
        return Ok(Some(DuplicateTaskMatch::owned(
            task.id.clone(),
            DuplicateMatchKind::ExactKey,
            bounded_evidence(
                "generated_key",
                &[CoverageAnchor::new("dedupe_tag", &candidate.exact_tag)],
            ),
        )));
    }

    // Only Rejected exact-key tasks can carry superseding/duplicate ownership
    // or rejected-owner text; skip hydrating Done and Archived bundles here.
    let rejected_tasks: Vec<Task> = exact_metadata
        .iter()
        .filter(|task| task.status == TaskStatus::Rejected)
        .map(|task| lookup.get_listed_task(&task.id))
        .collect::<Result<_, _>>()?;
    let rejected = resolve_rejected_task_ownership(lookup, &rejected_tasks)?;
    if let Some(confirmed) = confirmed_duplicate_match(lookup, candidate, &rejected)? {
        return Ok(Some(confirmed));
    }

    validate_candidate(candidate)?;
    // Select covering candidates on envelope fields first and hydrate only the
    // selected live or recent tasks, never calling the unfiltered listing so an
    // excluded expired bundle's unreadable event log cannot abort the scan.
    let metadata = lookup.list_task_metadata()?;
    let mut selected: Vec<&Task> = metadata
        .iter()
        .filter(|task| !task.status.is_terminal() || recently_completed(task, now))
        .collect();
    selected.sort_by(|left, right| left.id.cmp(&right.id));

    for meta in selected {
        let task = lookup.get_listed_task(&meta.id)?;
        let fingerprints = if !task.status.is_terminal() {
            &candidate.fingerprints
        } else if recently_completed(&task, now) {
            &candidate.completed_fingerprints
        } else {
            continue;
        };
        // No fingerprint can match, so comments and text are not read.
        if fingerprints.is_empty() {
            continue;
        }
        let searchable = lookup.searchable_text(&task)?;
        if let Some(fingerprint) = fingerprints
            .iter()
            .find(|fingerprint| fingerprint_matches(&searchable, fingerprint))
        {
            return Ok(Some(DuplicateTaskMatch::owned(
                task.id.clone(),
                DuplicateMatchKind::MaterialCoverage,
                bounded_evidence(fingerprint.name, &fingerprint.anchors),
            )));
        }
    }

    rejected_owner_match(lookup, candidate, &rejected)
}

fn confirmed_duplicate_match<L>(
    lookup: &L,
    candidate: &DuplicateCandidate,
    rejected: &[RejectedTaskOwner<'_>],
) -> Result<Option<DuplicateTaskMatch>, OrbitError>
where
    L: DuplicateTaskLookup + ?Sized,
{
    if rejected.is_empty() {
        return Ok(None);
    }
    let metadata = lookup.list_task_metadata()?;
    for rejected_owner in rejected {
        let task = rejected_owner.task;
        let (owner_id, evidence_name) = match &rejected_owner.ownership {
            RejectedTaskOwnership::SupersededBy(id) => (id, "rejected_duplicate_relation"),
            RejectedTaskOwnership::LegacyCoveredBy(id) => (id, "rejected_duplicate_comment"),
            RejectedTaskOwnership::OwnRejection => continue,
        };
        // Terminal owners cannot cover a duplicate. Their history or artifact
        // payloads need not be readable to make that envelope-only decision.
        if metadata
            .iter()
            .any(|owner| owner.id == *owner_id && owner.status.is_terminal())
        {
            continue;
        }
        match lookup.get_listed_task(owner_id) {
            Ok(owner) if !owner.status.is_terminal() => {
                return Ok(Some(DuplicateTaskMatch {
                    task_id: owner.id.clone(),
                    match_kind: DuplicateMatchKind::ConfirmedDuplicate,
                    evidence: bounded_evidence(
                        evidence_name,
                        &[
                            CoverageAnchor::new("rejected_task_id", task.id.as_str()),
                            CoverageAnchor::new("covering_task_id", owner.id.as_str()),
                            CoverageAnchor::new("dedupe_tag", &candidate.exact_tag),
                        ],
                    ),
                    source: DuplicateMatchSource::RejectedTask {
                        task_id: task.id.clone(),
                    },
                }));
            }
            Ok(_) => continue,
            Err(error) if is_task_not_found(&error) => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

pub(super) fn fingerprint_matches(searchable: &str, fingerprint: &CoverageFingerprint) -> bool {
    anchors_match(searchable, fingerprint.anchors.iter())
}

/// The alerts a code-scanning task's typed creation decision owns: every
/// member of a group, or the one alert of a per-alert task. `Ok(None)` when
/// the task was filed before its identity was typed, so the legacy ledger
/// reader decides.
pub(super) fn recorded_alerts(
    history: &[TaskHistoryEntry],
) -> Result<Option<Vec<ColocatedAlert>>, MismatchedDecision> {
    match CodeScanningGroupEvidence::from_history(history) {
        Ok(Some(group)) => return Ok(Some(group.alerts.iter().map(ColocatedAlert::of).collect())),
        Ok(None) => return Ok(None),
        Err(_) => {}
    }
    match CodeScanningAlertEvidence::from_history(history) {
        Ok(Some(alert)) => Ok(Some(vec![ColocatedAlert::of(&alert)])),
        Ok(None) => Ok(None),
        Err(_) => Err(MismatchedDecision),
    }
}

/// Split text on whitespace and Markdown framing (backticks, `:`, `#`, `*`,
/// commas, semicolons, brackets, pipes) only. Unlike `canonical_text`,
/// `-`, `_`, `.`, `/` and case stay part of a token, so `foo-bar` and
/// `foo_bar` are different tokens.
pub(super) fn exact_tokens(value: &str) -> Vec<String> {
    value
        .split(|character: char| {
            character.is_whitespace()
                || matches!(
                    character,
                    '`' | ':' | '#' | '*' | ',' | ';' | '(' | ')' | '[' | ']' | '|'
                )
        })
        .filter(|token| !token.is_empty())
        .map(|token| {
            if EXACT_LABEL_WORDS
                .iter()
                .any(|label| token.eq_ignore_ascii_case(label))
            {
                token.to_ascii_lowercase()
            } else {
                token.to_string()
            }
        })
        .collect()
}

/// Every anchor must appear as a contiguous run of whole exact tokens, so
/// `line 12` cannot match `line 120` nor a rule match its `-v2` sibling.
pub(super) fn exact_anchors_match<'a>(
    tokens: &[String],
    anchors: impl IntoIterator<Item = &'a CoverageAnchor>,
) -> bool {
    anchors.into_iter().all(|anchor| {
        let needle = exact_tokens(&anchor.value);
        !needle.is_empty() && tokens.windows(needle.len()).any(|window| window == needle)
    })
}

/// Legacy reader for tasks filed before their alerts were typed: bullets
/// under the per-alert ledger, or `None` when the description has no such
/// section. `Some` of an empty list means the heading was present and
/// nothing may satisfy a colocated binding.
// compat-until: 2026-12-28 (d3e01746acf9, ORB-30147)
pub(super) fn per_alert_ledger_bullets(description: &str) -> Option<Vec<&str>> {
    let mut bullets = None;
    for line in description.lines() {
        let trimmed = line.trim();
        if let Some(heading) = trimmed.strip_prefix("## ") {
            if bullets.is_some() {
                break;
            }
            if heading.trim() == PER_ALERT_LEDGER_HEADING {
                bullets = Some(Vec::new());
            }
            continue;
        }
        if let Some(found) = bullets.as_mut()
            && let Some(bullet) = trimmed.strip_prefix("- ")
            && !bullet.is_empty()
        {
            found.push(trimmed);
        }
    }
    bullets
}

fn anchors_match<'a>(
    searchable: &str,
    anchors: impl IntoIterator<Item = &'a CoverageAnchor>,
) -> bool {
    anchors.into_iter().all(|anchor| {
        let needle = canonical_text(&anchor.value);
        searchable.contains(&needle)
    })
}

pub(super) fn searchable_task_text(task: &Task, comments: &[TaskComment]) -> String {
    canonical_text(&searchable_task_raw_text(task, comments))
}

pub(super) fn searchable_task_raw_text(task: &Task, comments: &[TaskComment]) -> String {
    let mut text = String::new();
    for value in std::iter::once(task.title.as_str())
        .chain(std::iter::once(task.description.as_str()))
        .chain(task.acceptance_criteria.iter().map(String::as_str))
        .chain(std::iter::once(task.plan.as_str()))
        .chain(task.tags.iter().map(String::as_str))
        .chain(task.context_files.iter().map(String::as_str))
        .chain(task.external_refs.iter().flat_map(|reference| {
            [
                reference.system.as_str(),
                reference.id.as_str(),
                reference.url.as_deref().unwrap_or(""),
            ]
        }))
        .chain(comments.iter().map(|comment| comment.message.as_str()))
    {
        text.push(' ');
        text.push_str(value);
    }
    text
}

/// Lowercase text into a token sequence with a leading and trailing space.
/// Searching canonical anchors in canonical task text therefore preserves
/// token boundaries (`time` cannot match `runtime`) while tolerating normal
/// prose and Markdown punctuation differences.
// Private to this module; exercised through the crate-root runtime tests.
pub(super) fn canonical_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len().saturating_add(2));
    out.push(' ');
    let mut separated = true;
    for character in value.chars().flat_map(char::to_lowercase) {
        if character.is_alphanumeric() {
            out.push(character);
            separated = false;
        } else if !separated {
            out.push(' ');
            separated = true;
        }
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

pub(super) fn bounded_evidence(kind: &str, anchors: &[CoverageAnchor]) -> Value {
    let fields = anchors
        .iter()
        .take(MAX_EVIDENCE_FIELDS)
        .map(|anchor| {
            json!({
                "field": anchor.field,
                "value": bounded_redacted(&anchor.value),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "fingerprint": kind,
        "matched_fields": fields,
    })
}

fn bounded_redacted(value: &str) -> String {
    redact_all(value).chars().take(MAX_EVIDENCE_CHARS).collect()
}

fn recently_completed(task: &Task, now: chrono::DateTime<chrono::Utc>) -> bool {
    task.status == TaskStatus::Done && task.updated_at >= now - chrono::Duration::days(30)
}

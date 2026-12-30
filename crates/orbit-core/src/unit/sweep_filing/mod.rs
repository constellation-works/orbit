//! Sweep filing: turning external evidence into tasks.
//!
//! `ci_failure` files CI failures as proposed repair tasks and admits piloted
//! repairs to the backlog; `dependabot` files Dependabot, code scanning and
//! secret scanning alerts. `duplicate_task` decides whether an existing task
//! already owns a finding. This module holds the helpers both sweeps share.

mod ci_failure;
mod dependabot;
mod duplicate_task;
mod task_port;

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::fs::selector::canonical_selector_in_workspace;
use orbit_common::security::redaction::redact_all;
use orbit_types::identity::lower_hex;
use orbit_types::plugin::is_sha1_commit_id;
use orbit_types::task::{TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::handoff::LandingCompletedNote;
use orbit_types::workflow::{LandingObservationStatus, RunDeliveryStatus};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::Path;

use crate::app::run::find_task_delivery;
use crate::app::task;
use crate::runtime::Run;

pub(crate) use ci_failure::filing::file_ci_failure_tasks;
pub(crate) use dependabot::consolidate::consolidate_code_scanning_tasks;
pub(crate) use dependabot::filing::file_dependabot_alert_tasks;
pub(crate) use task_port::TaskPort;

/// Hex characters of a signature digest kept in a tag. Full-width digests
/// make a tag unreadable in a task list; this is a dedupe key, not a security
/// boundary.
const KEY_LEN: usize = 16;

/// Short stable key over `parts`, NUL-separated so part boundaries matter.
pub(crate) fn digest(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0u8]);
    }
    lower_hex(hasher.finalize()).chars().take(KEY_LEN).collect()
}

/// Read optional positive integer `input.<key>` (number or numeric string),
/// defaulting when absent and capping at `max`.
pub(crate) fn bounded_u64(
    input: &Value,
    key: &str,
    default: u64,
    max: u64,
) -> Result<u64, OrbitError> {
    let Some(value) = input.get(key).filter(|value| !value.is_null()) else {
        return Ok(default);
    };
    let raw = match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
    .ok_or_else(|| OrbitError::InvalidInput(format!("input.{key} must be a positive integer")))?;
    if raw == 0 {
        return Err(OrbitError::InvalidInput(format!(
            "input.{key} must be greater than zero"
        )));
    }
    Ok(raw.min(max))
}

pub(crate) fn display(value: &str) -> &str {
    if value.is_empty() { "unknown" } else { value }
}

pub(crate) fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    value.chars().take(max_chars).collect::<String>() + "…"
}

/// Seed `file:` selectors from alert-reported repository paths, keeping only
/// the starting footprint a fresh sweep task may lock.
///
/// Every candidate is canonicalized against the filing base, then dropped when
/// it does not name an existing file there or when it falls inside `.git` or
/// `.orbit`. The result is sorted and deduplicated. A missing filing base
/// canonicalizes nowhere, so every candidate is dropped and the task files
/// with an empty footprint rather than a dead selector. The task pilot and the
/// run's own widening still add the real repair site on top of this seed.
pub(crate) fn seeded_file_selectors(
    paths: impl IntoIterator<Item = String>,
    repo_root: &Path,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let candidate = format!("file:{}", trimmed.replace('\\', "/"));
        let Ok(canonical) = canonical_selector_in_workspace(&candidate, repo_root) else {
            continue;
        };
        let Some(anchor) = canonical.strip_prefix("file:") else {
            continue;
        };
        if anchor.is_empty() || anchor == "." {
            continue;
        }
        if anchor
            .split('/')
            .any(|part| part == ".git" || part == ".orbit")
        {
            continue;
        }
        if !repo_root.join(anchor).is_file() {
            continue;
        }
        seen.insert(canonical);
    }
    seen.into_iter().collect()
}

/// Redact and bound an error message included in a sweep result.
pub(crate) fn bounded_error(message: &str) -> String {
    redact_all(message).chars().take(500).collect()
}

/// Whether `value` is a full 40-character hexadecimal revision.
pub(crate) fn full_revision(value: &str) -> bool {
    is_sha1_commit_id(value)
}

/// Read the merged landed commit for `task_id`, if delivery evidence is valid.
///
/// An owner-run delivery is read from this workspace's run store. A pull
/// follower's run is not in that store, so when no local delivery run exists,
/// or when the newest terminal local delivery run did not merge (and its
/// delivery evidence is readable), fall back to the owner's `landing_completed`
/// note. After an unmerged local run, only a note recorded strictly after
/// `run_finished_at` counts; older notes and runs without a finish timestamp
/// stay unlanded. A merged local run keeps its own commit, and unreadable
/// delivery evidence stays refused.
pub(crate) fn landed_task_commit(runtime: &Run, task_id: &str) -> Option<String> {
    let not_before = match find_task_delivery(runtime, task_id) {
        // A job without a landing step reports NotApplicable even when
        // its commit evidence is unreadable.
        Ok(Some(observation)) if observation.delivery_status == RunDeliveryStatus::Unavailable => {
            return None;
        }
        Ok(Some(observation)) => match observation.landing.status {
            LandingObservationStatus::Merged => {
                return observation
                    .landing
                    .landed_commit
                    .filter(|commit| full_revision(commit));
            }
            LandingObservationStatus::Pending | LandingObservationStatus::Unavailable => {
                return None;
            }
            LandingObservationStatus::NotRequested
            | LandingObservationStatus::NotApplicable
            | LandingObservationStatus::NotReached => {
                if !observation.run_state.is_terminal() {
                    return None;
                }
                Some(observation.run_finished_at?)
            }
        },
        Ok(None) => None,
        Err(_) => return None,
    };
    let history = task::get_task_history(runtime.stored(), task_id).ok()?;
    owner_landing_commit(&history, not_before).filter(|commit| full_revision(commit))
}

/// Merge commit on the latest owner `landing_completed` note, optionally
/// requiring the entry timestamp to be strictly after `not_before`.
///
/// Pull-request evidence is `delivery.merge_commit`. A local landing records
/// `delivery` as `local_candidate`, or `reconciled` as
/// `local_target_contains_candidate`, and the commit in `candidate`. The
/// codebase landing receipt reads the same note; the sweep only needs the
/// commit.
fn owner_landing_commit(
    history: &[TaskHistoryEntry],
    not_before: Option<DateTime<Utc>>,
) -> Option<String> {
    history.iter().rev().find_map(|entry| {
        if let Some(cutoff) = not_before
            && entry.at <= cutoff
        {
            return None;
        }
        LandingCompletedNote::from_history_entry(entry)?
            .landed_commit()
            .map(str::to_string)
    })
}

/// Whether a task status can still own an open CI-failure sweep finding.
pub(crate) fn is_open_ci_owner_status(status: TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Proposed
            | TaskStatus::Backlog
            | TaskStatus::InProgress
            | TaskStatus::Review
            | TaskStatus::Blocked
    )
}

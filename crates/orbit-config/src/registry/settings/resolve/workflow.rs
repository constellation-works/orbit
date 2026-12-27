use orbit_common::OrbitError;
use orbit_types::task::{APPROVAL_HOLD_TAGS_KEY, DEFAULT_APPROVAL_HOLD_TAGS, normalize_task_tags};
use std::collections::{BTreeMap, BTreeSet};

use super::primitive::{resolve_bounded_range, resolve_name_list};

/// Default `workflow.standing_drain.window`: the 24-hour drain window cap.
pub(in crate::registry::settings) const DEFAULT_STANDING_DRAIN_WINDOW_SECONDS: u64 = 86_400;

/// Default `workflow.standing_drain.min_resubmit_interval`: ten minutes.
pub(in crate::registry::settings) const DEFAULT_STANDING_DRAIN_MIN_RESUBMIT_SECONDS: u64 = 600;

/// Default `[decision_channel] notice_after`: one hour.
const NOTICE_AFTER_DEFAULT_SECONDS: u64 = 3600;

/// Shortest admitted `notice_after` wait.
const NOTICE_AFTER_MIN_SECONDS: u64 = 60;

/// Longest admitted `notice_after` wait: 30 days.
const NOTICE_AFTER_MAX_SECONDS: u64 = 30 * 24 * 60 * 60;

/// Default `resident.shift_start`: 07:00 local time.
pub(in crate::registry::settings) const DEFAULT_RESIDENT_SHIFT_START: &str = "07:00";

/// `workflow.approval_hold_tags`: unset is Orbit's default list and `[]` holds
/// no tag. Each entry takes the persisted task-tag form, so a leading hyphen is
/// a valid tag and matching ignores case and surrounding whitespace.
pub(in crate::registry::settings) fn resolve_approval_hold_tags(
    raw: Option<Vec<String>>,
) -> Result<Vec<String>, OrbitError> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_APPROVAL_HOLD_TAGS
            .iter()
            .map(|tag| (*tag).to_string())
            .collect());
    };
    if raw.iter().any(|tag| tag.trim().is_empty()) {
        return Err(OrbitError::InvalidInput(format!(
            "{APPROVAL_HOLD_TAGS_KEY} must not contain an empty entry"
        )));
    }
    Ok(normalize_task_tags(raw))
}

/// Tag matching is exact, including case: unlike static forge names, keep
/// differently cased entries so neither configured tag is lost.
pub(in crate::registry::settings) fn resolve_task_tag_labels(
    raw: Option<Vec<String>>,
) -> Result<Vec<String>, OrbitError> {
    let mut labels = BTreeSet::new();
    for label in raw.unwrap_or_default() {
        labels.extend(resolve_name_list(Some(vec![label]), "pr.task_tag_labels")?);
    }
    Ok(labels.into_iter().collect())
}

/// Only canonical task types may map to non-empty, option-safe label names.
pub(in crate::registry::settings) fn resolve_task_type_labels(
    raw: Option<BTreeMap<String, String>>,
) -> Result<BTreeMap<String, String>, OrbitError> {
    let mut labels = BTreeMap::new();
    for (task_type, label) in raw.unwrap_or_default() {
        task_type
            .parse::<orbit_types::task::TaskType>()
            .map_err(|error| OrbitError::InvalidInput(format!("pr.task_type_labels: {error}")))?;
        let key = format!("pr.task_type_labels.{task_type}");
        let label = resolve_name_list(Some(vec![label]), &key)?;
        labels.insert(task_type, label[0].clone());
    }
    Ok(labels)
}

/// Admit exact activity names with finite, positive wall-clock budgets.
pub(in crate::registry::settings) fn resolve_activity_timeouts(
    raw: Option<BTreeMap<String, u64>>,
) -> Result<BTreeMap<String, u64>, OrbitError> {
    let timeouts = raw.unwrap_or_default();
    for (activity, seconds) in &timeouts {
        if activity.is_empty() || activity.chars().any(char::is_whitespace) {
            return Err(OrbitError::InvalidInput(format!(
                "workflow.activity_timeouts: activity name '{activity}' must be non-empty and contain no whitespace"
            )));
        }
        if !(1..=43200).contains(seconds) {
            return Err(OrbitError::InvalidInput(format!(
                "workflow.activity_timeouts.{activity} must be between 1 and 43200 seconds (12 hours), got {seconds}"
            )));
        }
    }
    Ok(timeouts)
}

/// Admit the shared tag-to-host-capability policy at config load.
pub(in crate::registry::settings) fn resolve_tag_requires_labels(
    raw: Option<BTreeMap<String, Vec<String>>>,
) -> Result<orbit_types::task::TagLabelRequirements, OrbitError> {
    orbit_types::task::TagLabelRequirements::try_from(raw.unwrap_or_default())
        .map_err(|error| OrbitError::InvalidInput(error.to_string()))
}

/// `[decision_channel] notice_after`: `Some(seconds)` when a warn notice
/// must stand that long before it is observed, `None` for `off`.
///
/// Unset is the default hour. `off` in any ASCII case observes nothing.
/// Any other value is a duration from one minute through 30 days.
pub(in crate::registry::settings) fn resolve_notice_after(
    raw: Option<String>,
) -> Result<Option<u64>, OrbitError> {
    let Some(raw) = raw else {
        return Ok(Some(NOTICE_AFTER_DEFAULT_SECONDS));
    };
    if raw.eq_ignore_ascii_case("off") {
        return Ok(None);
    }
    let seconds =
        orbit_common::protocol::tool_input::parse_duration_seconds(&raw).map_err(|error| {
            OrbitError::InvalidInput(format!("decision_channel.notice_after: {error}"))
        })?;
    if (NOTICE_AFTER_MIN_SECONDS..=NOTICE_AFTER_MAX_SECONDS).contains(&seconds) {
        Ok(Some(seconds))
    } else {
        Err(OrbitError::InvalidInput(format!(
            "decision_channel.notice_after has invalid value {raw:?}; expected \"off\" or a duration from {NOTICE_AFTER_MIN_SECONDS} to {NOTICE_AFTER_MAX_SECONDS} seconds"
        )))
    }
}

/// A `workflow.standing_drain.*` duration (`30m`, `24h`): `default_seconds`
/// when unset, else the parsed value within `min..=max` seconds.
pub(in crate::registry::settings) fn resolve_standing_drain_duration(
    raw: Option<String>,
    default_seconds: u64,
    (min, max): (u64, u64),
    key: &str,
) -> Result<u64, OrbitError> {
    let Some(raw) = raw else {
        return Ok(default_seconds);
    };
    let seconds = orbit_common::protocol::tool_input::parse_duration_seconds(&raw)
        .map_err(|error| OrbitError::InvalidInput(format!("{key}: {error}")))?;
    if (min..=max).contains(&seconds) {
        Ok(seconds)
    } else {
        Err(OrbitError::InvalidInput(format!(
            "{key} has invalid value {raw:?}; expected a duration from {min} to {max} seconds"
        )))
    }
}

/// `workflow.standing_drain.concurrency`: unset leaves the drain job's own
/// default ceiling; a set value is the bounded worker ceiling.
pub(in crate::registry::settings) fn resolve_standing_drain_concurrency(
    raw: Option<u32>,
) -> Result<Option<u32>, OrbitError> {
    raw.map(|value| {
        resolve_bounded_range(Some(value), value, "workflow.standing_drain.concurrency")
    })
    .transpose()
}

/// `resident.default_rights`: canonicalized rights from [`ResidentRight`],
/// refusing any unknown entry. Empty when unset.
pub(in crate::registry::settings) fn resolve_resident_default_rights(
    raw: Option<Vec<String>>,
) -> Result<Vec<orbit_types::workflow::ResidentRight>, OrbitError> {
    let Some(entries) = raw else {
        return Ok(Vec::new());
    };
    let mut rights = Vec::new();
    for entry in entries {
        let right = orbit_types::workflow::ResidentRight::parse(&entry).ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "resident.default_rights has invalid entry '{}'; expected one of: {}",
                entry.trim(),
                orbit_types::workflow::ResidentRight::NAMES
            ))
        })?;
        rights.push(right);
    }
    Ok(orbit_types::workflow::canonical_rights(&rights))
}

/// `resident.seats`: trimmed workspace-to-crew entries; empty keys or values
/// are refused. Crew resolution runs in [`ConfigSnapshot::finish_admission`].
pub(in crate::registry::settings) fn resolve_resident_seats(
    raw: Option<BTreeMap<String, String>>,
) -> Result<BTreeMap<String, String>, OrbitError> {
    let mut seats = BTreeMap::new();
    for (workspace, crew) in raw.unwrap_or_default() {
        let seat = workspace.trim();
        if seat.is_empty() {
            return Err(OrbitError::InvalidInput(
                "resident.seats must not contain an empty workspace name".into(),
            ));
        }
        let crew_ref = crew.trim();
        if crew_ref.is_empty() {
            return Err(OrbitError::InvalidInput(format!(
                "resident.seats: workspace '{seat}' names an empty crew reference"
            )));
        }
        if seats
            .insert(seat.to_string(), crew_ref.to_string())
            .is_some()
        {
            return Err(OrbitError::InvalidInput(format!(
                "resident.seats contains duplicate workspace '{seat}'"
            )));
        }
    }
    Ok(seats)
}

/// Parse a 24-hour local time of day (`HH:MM`) into `(hour, minute)`.
pub fn parse_resident_shift_start(raw: &str) -> Result<(u8, u8), OrbitError> {
    let trimmed = raw.trim();
    let invalid = || {
        OrbitError::InvalidInput(format!(
            "resident.shift_start has invalid value '{trimmed}'; expected a 24-hour local time of day as HH:MM, such as 07:00"
        ))
    };
    let Some((hour_str, minute_str)) = trimmed.split_once(':') else {
        return Err(invalid());
    };
    if hour_str.len() != 2
        || minute_str.len() != 2
        || !hour_str.bytes().all(|b| b.is_ascii_digit())
        || !minute_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(invalid());
    }
    let hour: u8 = hour_str.parse().map_err(|_| invalid())?;
    let minute: u8 = minute_str.parse().map_err(|_| invalid())?;
    if hour > 23 || minute > 59 {
        return Err(invalid());
    }
    Ok((hour, minute))
}

/// `resident.shift_start`: 24-hour local time of day (`HH:MM`), defaulting to
/// [`DEFAULT_RESIDENT_SHIFT_START`].
pub(in crate::registry::settings) fn resolve_resident_shift_start(
    raw: Option<String>,
) -> Result<String, OrbitError> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_RESIDENT_SHIFT_START.to_string());
    };
    let (hour, minute) = parse_resident_shift_start(&raw)?;
    Ok(format!("{hour:02}:{minute:02}"))
}

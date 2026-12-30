use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_home_dir;
use orbit_types::workflow::automation::members::MaterialField;
use std::path::Path;

use crate::registry::{ConfigAllowedValues, describe};

/// Add the physical layer to value-admission errors while preserving other
/// error kinds for callers that distinguish I/O and store failures.
pub(in crate::registry::settings) fn resolve_at<T>(
    result: Result<T, OrbitError>,
    config_path: &Path,
) -> Result<T, OrbitError> {
    result.map_err(|error| match error {
        OrbitError::InvalidInput(message) => OrbitError::InvalidInput(format!(
            "{}: {message}",
            redact_home_dir(&config_path.display().to_string())
        )),
        other => other,
    })
}

/// Trim forge logins, drop blanks and duplicates, and keep a stable order.
/// Forge logins are case-insensitive, so they are compared lowercased.
pub(in crate::registry::settings) fn normalize_logins(raw: Vec<String>) -> Vec<String> {
    let mut logins = raw
        .iter()
        .map(|login| login.trim().to_ascii_lowercase())
        .filter(|login| !login.is_empty())
        .collect::<Vec<_>>();
    logins.sort();
    logins.dedup();
    logins
}

/// Trim an optional value and refuse a blank one, then run `validate` on the
/// trimmed value. `validate` owns the refusal wording, so each key keeps its
/// own message.
pub(super) fn resolve_validated_optional<T>(
    raw: Option<String>,
    key: &str,
    validate: impl FnOnce(&str) -> Result<T, OrbitError>,
) -> Result<Option<String>, OrbitError> {
    let Some(value) = resolve_optional_non_empty(raw, key)? else {
        return Ok(None);
    };
    validate(&value)?;
    Ok(Some(value))
}

/// One of the key's declared [`ConfigAllowedValues::OneOf`] choices,
/// `default` when unset.
pub(in crate::registry::settings) fn resolve_choice(
    raw: Option<String>,
    default: &str,
    key: &str,
) -> Result<String, OrbitError> {
    let choices = declared_choices(key)?;
    let value = raw.as_deref().unwrap_or(default).trim();
    if choices.contains(&value) {
        Ok(value.to_string())
    } else {
        Err(OrbitError::InvalidInput(format!(
            "{key} has invalid value '{value}'; expected one of: {}",
            choices.join(", ")
        )))
    }
}

pub(in crate::registry::settings) fn resolve_optional_choice(
    raw: Option<String>,
    key: &str,
) -> Result<Option<String>, OrbitError> {
    raw.map(|value| resolve_choice(Some(value), "", key))
        .transpose()
}

pub(in crate::registry::settings) fn resolve_non_empty(
    raw: Option<String>,
    default: &str,
    key: &str,
) -> Result<String, OrbitError> {
    let value = raw.as_deref().unwrap_or(default).trim();
    if value.is_empty() {
        Err(OrbitError::InvalidInput(format!("{key} must not be empty")))
    } else {
        Ok(value.to_string())
    }
}

/// The default material set when unset; an explicit list must name a field.
pub(in crate::registry::settings) fn resolve_material_fields(
    raw: Option<Vec<MaterialField>>,
) -> Result<Vec<MaterialField>, OrbitError> {
    match raw {
        None => Ok(MaterialField::DEFAULT.to_vec()),
        Some(fields) if fields.is_empty() => Err(OrbitError::InvalidInput(
            "workflow.task_pilot_freshness.material_fields must name at least one field"
                .to_string(),
        )),
        Some(fields) => Ok(fields),
    }
}

pub(in crate::registry::settings) fn resolve_optional_non_empty(
    raw: Option<String>,
    key: &str,
) -> Result<Option<String>, OrbitError> {
    raw.map(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            Err(OrbitError::InvalidInput(format!("{key} must not be empty")))
        } else {
            Ok(trimmed.to_string())
        }
    })
    .transpose()
}

/// A bounded whole-number setting: `default` when unset, else a value within
/// the key's declared [`ConfigAllowedValues::Integer`] bounds, so what
/// `orbit config keys` shows is what load accepts [ORB-22809].
pub(crate) fn resolve_bounded_range<T>(
    raw: Option<T>,
    default: T,
    key: &str,
) -> Result<T, OrbitError>
where
    T: Copy + Into<u64> + std::fmt::Display,
{
    let (min, max) = declared_integer_bounds(key)?;
    let value = raw.unwrap_or(default);
    if value.into() >= min && max.is_none_or(|max| value.into() <= max) {
        Ok(value)
    } else {
        Err(OrbitError::InvalidInput(format!(
            "{key} has invalid value {value}; expected {}",
            expected_range(min, max)
        )))
    }
}

/// The declared integer bounds of registry key `key`.
pub(super) fn declared_integer_bounds(key: &str) -> Result<(u64, Option<u64>), OrbitError> {
    match describe(key).map(|descriptor| descriptor.allowed) {
        Some(ConfigAllowedValues::Integer { min, max, .. }) => Ok((min, max)),
        _ => Err(undeclared(key, "an integer range")),
    }
}

/// The declared choices of registry key `key`.
fn declared_choices(key: &str) -> Result<&'static [&'static str], OrbitError> {
    describe(key)
        .and_then(|descriptor| descriptor.allowed.choices())
        .ok_or_else(|| undeclared(key, "a choice list"))
}

/// A resolver asked for allowed values its registry row does not declare: a
/// registry defect, reported on every load so no build ships it.
fn undeclared(key: &str, shape: &str) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "{key}: the config registry declares no {shape} for this key; report this Orbit defect"
    ))
}

fn expected_range<T: std::fmt::Display>(min: T, max: Option<T>) -> String {
    match max {
        Some(max) => format!("{min}..={max}"),
        None => format!("at least {min}"),
    }
}

pub(in crate::registry::settings) fn resolve_name_list(
    raw: Option<Vec<String>>,
    key: &str,
) -> Result<Vec<String>, OrbitError> {
    let mut names: Vec<String> = Vec::new();
    for name in raw.unwrap_or_default() {
        let name = name.trim();
        if name.is_empty() {
            return Err(OrbitError::InvalidInput(format!(
                "{key} must not contain an empty entry"
            )));
        }
        // Labels and reviewers reach `gh` as option values.
        if name.starts_with('-') {
            return Err(OrbitError::InvalidInput(format!(
                "{key} entry '{name}' must not start with '-'"
            )));
        }
        if !names.iter().any(|known| known.eq_ignore_ascii_case(name)) {
            names.push(name.to_string());
        }
    }
    Ok(names)
}

/// Trim step-name patterns and keep the first occurrence of each exact pattern.
pub(in crate::registry::settings) fn resolve_step_name_patterns(
    raw: Option<Vec<String>>,
    key: &str,
) -> Result<Vec<String>, OrbitError> {
    let mut patterns = Vec::new();
    for pattern in raw.unwrap_or_default() {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            return Err(OrbitError::InvalidInput(format!(
                "{key} must not contain an empty entry"
            )));
        }
        if !patterns.iter().any(|known| known == pattern) {
            patterns.push(pattern.to_string());
        }
    }
    Ok(patterns)
}

/// One optional label name, admitted by the rules of [`resolve_name_list`]. The
/// name is also one segment of a request path, so a dot segment is refused, and
/// so is a control character.
pub(in crate::registry::settings) fn resolve_label(
    raw: Option<String>,
    key: &str,
) -> Result<Option<String>, OrbitError> {
    let label = resolve_name_list(raw.map(|label| vec![label]), key)?.pop();
    if let Some(name) = &label
        && (matches!(name.as_str(), "." | "..") || name.chars().any(char::is_control))
    {
        return Err(OrbitError::InvalidInput(format!(
            "{key} {name:?} must not be '.' or '..' or contain a control character"
        )));
    }
    Ok(label)
}

pub(in crate::registry::settings) fn resolve_required_fields(
    raw: Option<Vec<String>>,
    key: &str,
) -> Result<Vec<String>, OrbitError> {
    let names = resolve_name_list(raw, key)?;
    for name in &names {
        if name.contains([':', '\r', '\n']) {
            return Err(OrbitError::InvalidInput(format!(
                "{key} entry '{name}' must not contain ':' or line breaks"
            )));
        }
    }
    Ok(names)
}

/// A text template keeps its whitespace: a body template may begin or end
/// with blank lines on purpose. Only an all-blank value is refused.
pub(super) fn resolve_optional_non_empty_raw(
    raw: Option<String>,
    key: &str,
) -> Result<Option<String>, OrbitError> {
    match raw {
        Some(value) if value.trim().is_empty() => {
            Err(OrbitError::InvalidInput(format!("{key} must not be empty")))
        }
        other => Ok(other),
    }
}

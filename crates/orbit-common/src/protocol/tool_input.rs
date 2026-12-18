use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::{OrbitError, text};

/// Top-level key carrying consensus justification (`reason`, `evidence`,
/// `undo`) on a resident write call. Stripped before operational input
/// digesting and tool execution.
pub const TOOL_INPUT_CONSENSUS_KEY: &str = "consensus";

/// Top-level keys that are transport/session wrappers, not tool arguments.
///
/// MCP `_meta`, the workspace routing selector and the resident `consensus`
/// envelope may appear beside the advertised parameters. They stay allowed
/// even when the tool's JSON Schema sets `additionalProperties: false` on the
/// argument object.
pub const TOOL_INPUT_TRANSPORT_WRAPPER_KEYS: &[&str] = &[
    "_meta",
    "workspace",
    "task_list_compact",
    TOOL_INPUT_CONSENSUS_KEY,
];

/// Top-level attribution keys the tool boundary reads for every Orbit builtin.
///
/// Identity resolution takes a model id from this key when the session asserts
/// none, so it is meaningful input even for an operation that does not
/// advertise a `model` parameter. The MCP schema does not list it. `agent` is
/// not an identity key; operations that used to accept it refuse it.
pub const TOOL_INPUT_IDENTITY_KEYS: &[&str] = &["model"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlankEntries {
    Refuse,
    Keep,
}

/// Refuse unknown top-level tool-argument keys with corrective guidance.
///
/// Transport wrappers in [`TOOL_INPUT_TRANSPORT_WRAPPER_KEYS`] are ignored.
/// All unknown keys are reported; a close match against `allowed` is
/// included in the message and on [`OrbitError::did_you_mean`]. Without a
/// close match, the message lists the allowed names when available.
pub fn reject_unknown_tool_fields(input: &Value, allowed: &[&str]) -> Result<(), OrbitError> {
    reject_unknown_tool_fields_with_schema(input, allowed, allowed)
}

/// Refuse unknown top-level fields while limiting fallback guidance to the
/// advertised schema fields.
///
/// `allowed` also includes accepted wire-only keys that are not advertised
/// parameters. Close-match suggestions may use all allowed keys, while a
/// no-match refusal lists only `schema_fields`.
pub fn reject_unknown_tool_fields_with_schema(
    input: &Value,
    allowed: &[&str],
    schema_fields: &[&str],
) -> Result<(), OrbitError> {
    let Some(object) = input.as_object() else {
        return Ok(());
    };

    let unknown = object
        .keys()
        .filter(|key| {
            let key = key.as_str();
            !TOOL_INPUT_TRANSPORT_WRAPPER_KEYS.contains(&key) && !allowed.contains(&key)
        })
        .cloned()
        .collect::<Vec<_>>();
    if unknown.is_empty() {
        return Ok(());
    }

    Err(unknown_tool_fields_error(&unknown, allowed, schema_fields))
}

pub(crate) fn unknown_tool_fields_error(
    unknown: &[String],
    suggestion_fields: &[&str],
    schema_fields: &[&str],
) -> OrbitError {
    let suggestion = unknown
        .iter()
        .filter_map(|key| suggest_tool_field(key, suggestion_fields))
        // Schema order keeps identifier corrections ahead of new artifact
        // metadata hints, regardless of the JSON object's key ordering.
        .min_by_key(|suggestion| suggestion_fields.iter().position(|name| name == suggestion));
    OrbitError::invalid_input_with_suggestions(
        unknown_tool_field_message(unknown, suggestion, schema_fields),
        suggestion
            .map(|name| vec![name.to_string()])
            .unwrap_or_default(),
    )
}

fn unknown_tool_field_message(
    unknown: &[String],
    suggestion: Option<&str>,
    schema_fields: &[&str],
) -> String {
    let hint = match suggestion {
        Some(name) => format!(" (did you mean '{name}'?)"),
        None if !schema_fields.is_empty() => {
            format!(". Valid values: {}", schema_fields.join(", "))
        }
        None => String::new(),
    };
    if unknown.len() == 1 {
        format!("unknown field '{}'{}", unknown[0], hint)
    } else {
        format!("unknown fields '{}'{}", unknown.join("', '"), hint)
    }
}

pub(crate) fn suggest_tool_field<'a>(unknown: &str, allowed: &[&'a str]) -> Option<&'a str> {
    let normalized = normalize_tool_field_name(unknown);
    if let Some(name) = allowed.iter().find(|name| **name == normalized) {
        return Some(*name);
    }
    let synonyms = synonym_tool_fields(unknown);
    let synonyms = if synonyms.is_empty() {
        synonym_tool_fields(&normalized)
    } else {
        synonyms
    };
    if let Some(canonical) = synonyms
        .iter()
        .find_map(|candidate| allowed.iter().find(|name| *name == candidate).copied())
    {
        return Some(canonical);
    }

    let mut best: Option<(&'a str, usize)> = None;
    for name in allowed {
        let distance = text::unicode_edit_distance(unknown, name)
            .min(text::unicode_edit_distance(&normalized, name));
        if best.is_none_or(|(_, best_distance)| distance < best_distance) {
            best = Some((*name, distance));
        }
    }
    best.and_then(|(name, distance)| {
        let threshold = unknown.len().max(name.len()).div_ceil(3).max(1);
        (distance <= threshold).then_some(name)
    })
}

fn synonym_tool_fields(unknown: &str) -> &'static [&'static str] {
    match unknown {
        "task" => &["task_id", "task_ids", "id"],
        "task_id" => &["id", "task", "linked_task", "subject"],
        "q" => &["query"],
        "run_id" => &["run", "run_ids", "id"],
        "timeout_secs" => &["timeout_seconds"],
        "task_type" => &["type"],
        "note" | "notes" | "message" | "msg" => &["comment"],
        "deps" | "depends_on" | "depends-on" => &["dependencies"],
        "acceptancecriteria" => &["acceptance_criteria"],
        "contextfiles" => &["context_files"],
        "requiredtools" => &["required_tools"],
        "content" | "file" | "file_path" | "src" => &["source_path"],
        "name" => &["path"],
        "ref" => &["branch"],
        _ => &[],
    }
}

fn primary_synonym_tool_field(unknown: &str) -> Option<&'static str> {
    synonym_tool_fields(unknown).first().copied()
}

fn normalize_tool_field_name(raw: &str) -> String {
    let mut normalized = String::with_capacity(raw.len() + 4);
    for (index, ch) in raw.chars().enumerate() {
        if ch == '-' {
            if !normalized.ends_with('_') {
                normalized.push('_');
            }
            continue;
        }
        if ch.is_ascii_uppercase() {
            if index > 0 && !normalized.ends_with('_') {
                normalized.push('_');
            }
            normalized.push(ch.to_ascii_lowercase());
            continue;
        }
        normalized.push(ch);
    }
    normalized
}

/// Read the first present key as a trimmed nonempty string. Missing keys are diagnosed using the
/// canonical field name.
pub fn required_string(
    input: &Value,
    keys: &[&str],
    canonical: &str,
) -> Result<String, OrbitError> {
    required_untrimmed_string(input, keys, canonical).map(|value| value.trim().to_string())
}

/// Read the first present key as a nonempty string, validated after trimming but returned exactly
/// as sent. Use it when the value is echoed back and must match what the caller passed. Missing
/// keys are diagnosed using the canonical field name.
pub fn required_untrimmed_string(
    input: &Value,
    keys: &[&str],
    canonical: &str,
) -> Result<String, OrbitError> {
    for key in keys {
        if let Some(value) = input.get(*key) {
            let raw = value
                .as_str()
                .ok_or_else(|| OrbitError::InvalidInput(format!("`{key}` must be a string")))?;
            if raw.trim().is_empty() {
                return Err(OrbitError::InvalidInput(format!(
                    "`{key}` must not be empty"
                )));
            }
            return Ok(raw.to_string());
        }
    }
    Err(missing_tool_field(input, canonical))
}

/// The refusal for input that omits the required field `canonical`.
///
/// When the input carries a known synonym of the field instead (`task_id` for
/// `id`), the refusal names it and suggests the field.
pub fn missing_tool_field(input: &Value, canonical: &str) -> OrbitError {
    // Task-owner routing reads required fields before dispatch can reject
    // unknown arguments. Preserve the field hint on that early error path.
    if let Some(object) = input.as_object()
        && let Some(unknown) = object.keys().find(|key| {
            primary_synonym_tool_field(key)
                .or_else(|| primary_synonym_tool_field(&normalize_tool_field_name(key)))
                == Some(canonical)
        })
    {
        return OrbitError::invalid_input_with_suggestions(
            format!(
                "missing `{canonical}`; {}",
                unknown_tool_field_message(std::slice::from_ref(unknown), Some(canonical), &[]),
            ),
            vec![canonical.to_string()],
        );
    }
    OrbitError::InvalidInput(format!("missing `{canonical}`"))
}

/// Read a trimmed nonempty string. Missing and null both mean absent.
pub fn optional_string(input: &Value, key: &str) -> Result<Option<String>, OrbitError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let raw = value
                .as_str()
                .ok_or_else(|| OrbitError::InvalidInput(format!("`{key}` must be a string")))?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(OrbitError::InvalidInput(format!(
                    "`{key}` must not be empty"
                )));
            }
            Ok(Some(trimmed.to_string()))
        }
    }
}

/// Read a string byte-for-byte, including empty or whitespace-only text. Missing and null mean
/// absent.
pub fn optional_raw_string(input: &Value, key: &str) -> Result<Option<String>, OrbitError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let raw = value
                .as_str()
                .ok_or_else(|| OrbitError::InvalidInput(format!("`{key}` must be a string")))?;
            Ok(Some(raw.to_string()))
        }
    }
}

/// Read the first present alias as a trimmed nonempty string. A malformed value, including null,
/// stops lookup.
pub fn optional_string_alias(input: &Value, keys: &[&str]) -> Result<Option<String>, OrbitError> {
    for key in keys {
        if let Some(value) = input.get(*key) {
            let raw = value
                .as_str()
                .ok_or_else(|| OrbitError::InvalidInput(format!("`{key}` must be a string")))?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(OrbitError::InvalidInput(format!(
                    "`{key}` must not be empty"
                )));
            }
            return Ok(Some(trimmed.to_string()));
        }
    }
    Ok(None)
}

/// Read the first present alias as a JSON number or trimmed decimal string in the `u32` range.
pub fn optional_u32_alias(input: &Value, keys: &[&str]) -> Result<Option<u32>, OrbitError> {
    for key in keys {
        if let Some(value) = input.get(*key) {
            let raw = match value {
                Value::String(value) => value.trim().to_string(),
                Value::Number(value) => value.to_string(),
                _ => {
                    return Err(OrbitError::InvalidInput(format!(
                        "`{key}` must be a string or integer"
                    )));
                }
            };
            if raw.is_empty() {
                return Err(OrbitError::InvalidInput(format!(
                    "`{key}` must not be empty"
                )));
            }
            return raw.parse::<u32>().map(Some).map_err(|error| {
                OrbitError::InvalidInput(format!("`{key}` must be an unsigned integer: {error}"))
            });
        }
    }
    Ok(None)
}

/// Read the first present alias as a string or list of strings. Also recover a JSON array
/// flattened into one string by a client.
pub fn optional_string_list_alias(
    input: &Value,
    keys: &[&str],
) -> Result<Option<Vec<String>>, OrbitError> {
    string_list_alias(input, keys, BlankEntries::Refuse)
}

/// Like [`optional_string_list_alias`], but a blank scalar or entry is kept as an empty string
/// rather than refused, so the caller's own validation can name the accepted forms.
pub fn optional_string_list_alias_keeping_blank(
    input: &Value,
    keys: &[&str],
) -> Result<Option<Vec<String>>, OrbitError> {
    string_list_alias(input, keys, BlankEntries::Keep)
}

fn string_list_alias(
    input: &Value,
    keys: &[&str],
    blank: BlankEntries,
) -> Result<Option<Vec<String>>, OrbitError> {
    for key in keys {
        if let Some(value) = input.get(*key) {
            return match value {
                Value::String(raw) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        if blank == BlankEntries::Keep {
                            return Ok(Some(vec![String::new()]));
                        }
                        Err(OrbitError::InvalidInput(format!(
                            "`{key}` must not be empty"
                        )))
                    } else if let Some(recovered) = decode_json_string_array(trimmed) {
                        Ok(Some(recovered))
                    } else {
                        Ok(Some(vec![trimmed.to_string()]))
                    }
                }
                Value::Array(items) => {
                    if let [Value::String(raw)] = items.as_slice()
                        && let Some(recovered) = decode_json_string_array(raw.trim())
                    {
                        return Ok(Some(recovered));
                    }
                    let mut values = Vec::with_capacity(items.len());
                    for item in items {
                        let raw = item.as_str().ok_or_else(|| {
                            OrbitError::InvalidInput(format!("`{key}` entries must be strings"))
                        })?;
                        let trimmed = raw.trim();
                        if trimmed.is_empty() && blank == BlankEntries::Refuse {
                            return Err(OrbitError::InvalidInput(format!(
                                "`{key}` entries must not be empty"
                            )));
                        }
                        values.push(trimmed.to_string());
                    }
                    Ok(Some(values))
                }
                _ => Err(OrbitError::InvalidInput(format!(
                    "`{key}` must be a string or array of strings"
                ))),
            };
        }
    }
    Ok(None)
}

/// Read the first present alias, splitting a plain scalar on commas while preserving list entries.
pub fn optional_csv_or_string_list_alias(
    input: &Value,
    keys: &[&str],
) -> Result<Option<Vec<String>>, OrbitError> {
    for key in keys {
        let Some(value) = input.get(*key) else {
            continue;
        };
        let values = optional_string_list_alias(input, &[*key])?;
        return Ok(values.map(|items| match value {
            Value::String(raw) if decode_json_string_array(raw.trim()).is_none() => items
                .into_iter()
                .flat_map(|item| split_csv(&item))
                .collect(),
            _ => items,
        }));
    }
    Ok(None)
}

/// Split on commas, trim each item, and discard empty entries without changing the order.
pub fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Recover a string array that an MCP client serialized as a JSON-encoded
/// scalar string. Some clients flatten arrays into JSON strings when a tool
/// schema is `anyOf:[array,string]`; without this recovery, the parser would
/// store the entire JSON blob as a single list element. Returns `Some(values)`
/// only when `raw` decodes to a JSON array of non-empty strings; otherwise
/// returns `None` so callers fall back to treating `raw` as plain text.
fn decode_json_string_array(raw: &str) -> Option<Vec<String>> {
    if !(raw.starts_with('[') && raw.ends_with(']')) {
        return None;
    }
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let Value::Array(items) = parsed else {
        return None;
    };
    if items.is_empty() {
        return None;
    }
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        let Value::String(text) = item else {
            return None;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        values.push(trimmed.to_string());
    }
    Some(values)
}

/// Parse a bounded human duration (`30m`, `2h`, `1d`) into seconds.
///
/// One vocabulary for every surface that accepts a window: `s`, `m`, `h`,
/// `d`, and `w`. Empty, unitless, unknown-unit, and overflowing inputs are
/// refused with the offending text; malformed forms include the accepted
/// syntax and an example.
pub fn parse_duration_seconds(raw: &str) -> Result<u64, OrbitError> {
    let value = raw.trim();
    if value.is_empty() {
        return Err(OrbitError::InvalidInput(
            "duration must not be empty (expected <integer><unit>, e.g. 30m; units: s/m/h/d/w)"
                .to_string(),
        ));
    }
    let split_at = value.find(|c: char| c.is_alphabetic()).ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "invalid duration: {raw} (expected <integer><unit>, e.g. 30m; units: s/m/h/d/w)"
        ))
    })?;
    let (number, unit) = value.split_at(split_at);
    let number: u64 = number.parse().map_err(|_| {
        OrbitError::InvalidInput(format!(
            "invalid duration number: {raw} (expected <integer><unit>, e.g. 30m; units: s/m/h/d/w)"
        ))
    })?;
    let seconds = match unit {
        "s" => Some(number),
        "m" => number.checked_mul(60),
        "h" => number.checked_mul(3600),
        "d" => number.checked_mul(86_400),
        "w" => number.checked_mul(604_800),
        _ => {
            return Err(OrbitError::InvalidInput(format!(
                "invalid duration unit: {unit} (expected s/m/h/d/w)"
            )));
        }
    };
    seconds.ok_or_else(|| {
        OrbitError::InvalidInput(format!("duration '{raw}' is too large to represent"))
    })
}

/// Parse a `since` window into an instant: an RFC3339 timestamp, a naive
/// `YYYY-MM-DDTHH:MM:SS` or `YYYY-MM-DD HH:MM:SS` timestamp read as UTC, or a
/// duration measured back from now.
///
/// The caller supplies the duration grammar as `parse_duration`, so each
/// surface keeps its own rule for bare numbers. Overflowing durations are
/// refused with the input as the caller wrote it.
pub fn parse_since_with(
    raw: &str,
    parse_duration: impl FnOnce(&str) -> Result<u64, OrbitError>,
) -> Result<DateTime<Utc>, OrbitError> {
    let value = raw.trim();

    if let Ok(parsed) = DateTime::parse_from_rfc3339(value) {
        return Ok(parsed.with_timezone(&Utc));
    }

    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S") {
        return Ok(naive.and_utc());
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S") {
        return Ok(naive.and_utc());
    }

    let seconds = parse_duration(value)?;
    let seconds = i64::try_from(seconds).map_err(|_| {
        OrbitError::InvalidInput(format!(
            "duration '{raw}' is too large to convert into a timestamp"
        ))
    })?;
    let duration = chrono::Duration::try_seconds(seconds).ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "duration '{raw}' is too large to convert into a timestamp"
        ))
    })?;
    Utc::now().checked_sub_signed(duration).ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "duration '{raw}' is too large to convert into a timestamp"
        ))
    })
}

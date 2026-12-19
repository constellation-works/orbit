use orbit_common::OrbitError;
use orbit_types::task::{
    DEFAULT_TASK_LIST_LIMIT, TaskArtifact, TaskComplexity, TaskHoldInput, TaskHoldText, TaskOrigin,
    TaskRelation, TaskType, media_type_for_artifact_path,
};
use serde_json::Value;
use std::str::FromStr;

/// Resolve the `limit` for a task listing: the caller-supplied value when
/// present (accepting a JSON number or numeric string), otherwise the
/// status-neutral default. A zero limit is rejected with a clear input error
/// (ORB-10310).
pub(crate) fn task_list_limit(input: &Value) -> Result<usize, OrbitError> {
    let Some(value) = input.get("limit") else {
        return Ok(DEFAULT_TASK_LIST_LIMIT);
    };
    let limit = match value {
        Value::Null => return Ok(DEFAULT_TASK_LIST_LIMIT),
        Value::Number(number) => number
            .as_u64()
            .ok_or_else(|| {
                OrbitError::InvalidInput("`limit` must be a positive integer".to_string())
            })
            .and_then(|value| {
                usize::try_from(value)
                    .map_err(|_| OrbitError::InvalidInput("`limit` is too large".to_string()))
            })?,
        Value::String(raw) => raw.trim().parse::<usize>().map_err(|error| {
            OrbitError::InvalidInput(format!("`limit` must be a positive integer: {error}"))
        })?,
        _ => {
            return Err(OrbitError::InvalidInput(
                "`limit` must be a positive integer".to_string(),
            ));
        }
    };
    if limit == 0 {
        return Err(OrbitError::InvalidInput(
            "`limit` must be at least 1".to_string(),
        ));
    }
    Ok(limit)
}

pub(crate) fn parse_artifacts(input: &Value) -> Result<Vec<TaskArtifact>, OrbitError> {
    let Some(value) = input.get("artifacts").or_else(|| input.get("artifact")) else {
        return Ok(Vec::new());
    };

    match value {
        Value::Null => Ok(Vec::new()),
        Value::Object(map) => map
            .iter()
            .map(|(path, content)| {
                let path = path.trim();
                if path.is_empty() {
                    return Err(OrbitError::InvalidInput(
                        "`artifacts` keys must not be empty".to_string(),
                    ));
                }
                let content = content.as_str().ok_or_else(|| {
                    OrbitError::InvalidInput("`artifacts` values must be strings".to_string())
                })?;
                Ok(TaskArtifact::from_text(path, content))
            })
            .collect(),
        Value::Array(items) => items.iter().map(parse_artifact_array_entry).collect(),
        _ => Err(OrbitError::InvalidInput(
            "`artifacts` must be an object or array".to_string(),
        )),
    }
}

fn parse_artifact_array_entry(item: &Value) -> Result<TaskArtifact, OrbitError> {
    let path = item.get("path").and_then(Value::as_str).ok_or_else(|| {
        OrbitError::InvalidInput(
            "`artifacts` entries must include string `path` values".to_string(),
        )
    })?;
    let path = path.trim();
    if path.is_empty() {
        return Err(OrbitError::InvalidInput(
            "`artifacts` entry paths must not be empty".to_string(),
        ));
    }

    let content_value = item.get("content").ok_or_else(|| {
        OrbitError::InvalidInput("`artifacts` entries must include `content` values".to_string())
    })?;
    let content = parse_artifact_content(content_value)?;
    let media_type = item
        .get("media_type")
        .or_else(|| item.get("mediaType"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| media_type_for_artifact_path(path).to_string());

    Ok(TaskArtifact {
        path: path.to_string(),
        content,
        media_type,
        created_by: None,
    })
}

fn parse_artifact_content(value: &Value) -> Result<Vec<u8>, OrbitError> {
    match value {
        Value::String(content) => Ok(content.as_bytes().to_vec()),
        Value::Array(bytes) => bytes
            .iter()
            .map(|byte| {
                let value = byte.as_u64().ok_or_else(|| {
                    OrbitError::InvalidInput(
                        "`artifacts` byte content must contain unsigned integers".to_string(),
                    )
                })?;
                u8::try_from(value).map_err(|_| {
                    OrbitError::InvalidInput(
                        "`artifacts` byte content values must be between 0 and 255".to_string(),
                    )
                })
            })
            .collect(),
        _ => Err(OrbitError::InvalidInput(
            "`artifacts` entries must include string or byte-array `content` values".to_string(),
        )),
    }
}

pub(crate) fn parse_relations(input: &Value) -> Result<Option<Vec<TaskRelation>>, OrbitError> {
    let Some(value) = input.get("relations").or_else(|| input.get("relation")) else {
        return Ok(None);
    };

    match value {
        Value::Null => Ok(Some(Vec::new())),
        Value::Array(_) => serde_json::from_value::<Vec<TaskRelation>>(value.clone())
            .map(Some)
            .map_err(|error| OrbitError::InvalidInput(format!("invalid `relations`: {error}"))),
        Value::Object(_) => serde_json::from_value::<TaskRelation>(value.clone())
            .map(|relation| Some(vec![relation]))
            .map_err(|error| OrbitError::InvalidInput(format!("invalid `relations`: {error}"))),
        _ => Err(OrbitError::InvalidInput(
            "`relations` must be an array of {type, target, regression?} objects".to_string(),
        )),
    }
}

pub(crate) fn parse_task_complexity(field: &str, raw: &str) -> Result<TaskComplexity, OrbitError> {
    let lowercase = raw.trim().to_ascii_lowercase();
    let normalized = match lowercase.as_str() {
        "easy" | "small" | "trivial" => "low",
        "large" | "big" => "hard",
        _ => lowercase.as_str(),
    };
    TaskComplexity::from_str(normalized)
        .map_err(|error| OrbitError::InvalidInput(format!("`{field}` {error}")))
}

/// Parse an optional JSON `hold` value into a [`TaskHoldInput`].
///
/// Absent or `null` leaves the hold untouched (`None`); `{}` releases it;
/// an object with exact string fields `reason` and `until` sets it after
/// [`TaskHoldText::validate`]. Any other shape — including arrays, extra or
/// missing keys, or non-string fields — is refused with one shared error.
pub fn parse_task_hold(value: Option<&Value>) -> Result<Option<TaskHoldInput>, OrbitError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let invalid = || {
        OrbitError::InvalidInput(
            "hold must be an object with string fields reason and until".into(),
        )
    };
    let Value::Object(fields) = value else {
        return Err(invalid());
    };
    if fields.is_empty() {
        return Ok(Some(TaskHoldInput::Release));
    }
    if fields.len() != 2 {
        return Err(invalid());
    }
    let (Some(Value::String(reason)), Some(Value::String(until))) =
        (fields.get("reason"), fields.get("until"))
    else {
        return Err(invalid());
    };
    let text = TaskHoldText {
        reason: reason.clone(),
        until: until.clone(),
    };
    text.validate()?;
    Ok(Some(TaskHoldInput::Set(text)))
}

pub(crate) fn parse_task_type(field: &str, raw: &str) -> Result<TaskType, OrbitError> {
    TaskType::from_str(raw).map_err(|error| {
        if raw.trim().eq_ignore_ascii_case("fix") {
            OrbitError::invalid_input_with_suggestions(
                format!("`{field}` {error}; did you mean `bug`?"),
                vec!["bug".to_string()],
            )
        } else {
            OrbitError::InvalidInput(format!("`{field}` {error}"))
        }
    })
}

/// An optional `origin` from the closed enum; an unknown value is refused
/// with the allowed list and directed to `description` (ORB-24229).
pub(crate) fn parse_optional_task_origin(
    input: &Value,
    field: &str,
) -> Result<Option<TaskOrigin>, OrbitError> {
    orbit_common::protocol::tool_input::optional_string(input, field)?
        .map(|raw| {
            TaskOrigin::from_str(&raw).map_err(|_| {
                OrbitError::invalid_input_with_suggestions(
                    format!(
                        "`{field}` must be one of: {}; got `{raw}`. Put the reason in `description`, not `{field}`",
                        TaskOrigin::valid_names().join(", ")
                    ),
                    TaskOrigin::valid_names()
                        .iter()
                        .map(|name| name.to_string())
                        .collect(),
                )
            })
        })
        .transpose()
}

/// Normalize an update-time `not_before` string: `None` leaves it unchanged,
/// an empty or whitespace-only string clears it (`Some(None)`), and an
/// RFC 3339 instant with an offset sets it (`Some(Some(dt))`).
pub(crate) fn parse_update_not_before(
    raw: Option<String>,
) -> Result<Option<Option<chrono::DateTime<chrono::Utc>>>, OrbitError> {
    raw.map(|raw| {
        if raw.trim().is_empty() {
            Ok(None)
        } else {
            orbit_types::task::parse_not_before(&raw).map(Some)
        }
    })
    .transpose()
    .map_err(OrbitError::from)
}

use orbit_common::OrbitError;
use serde_json::Value;

use crate::require_str;

/// Extract a required numeric GitHub identifier (a workflow-run or job ID).
///
/// Numeric-only is a hardening rule, not a formatting preference: the value is
/// appended to a `gh` argv, and a leading `-` would otherwise be parsed as a
/// flag.
///
/// Leading zeros are dropped, so the value matches the number `gh` reports back:
/// the log fallbacks compare identifiers as strings, and `0123` is run `123`.
pub(in crate::builtin::github) fn require_numeric_id(
    input: &Value,
    key: &str,
) -> Result<String, OrbitError> {
    let raw = require_str(input, key)?;
    if !raw.is_empty() && raw.chars().all(|c| c.is_ascii_digit()) {
        let significant = raw.trim_start_matches('0');
        return Ok(if significant.is_empty() {
            "0"
        } else {
            significant
        }
        .to_string());
    }
    Err(OrbitError::InvalidInput(format!(
        "invalid `{key}`: \"{raw}\"; must be a numeric GitHub identifier"
    )))
}

/// Append `--repo <owner/name>` when the caller supplied one.
pub(in crate::builtin::github) fn push_repo_flag(
    args: &mut Vec<String>,
    input: &Value,
) -> Result<(), OrbitError> {
    push_optional_flag(args, input, "repo", "--repo")
}

/// Append `<flag> <value>` when `key` is present, rejecting a value that would
/// be read as another `gh` flag.
pub(in crate::builtin::github) fn push_optional_flag(
    args: &mut Vec<String>,
    input: &Value,
    key: &str,
    flag: &str,
) -> Result<(), OrbitError> {
    let Some(value) = optional_gh_value(input, key)? else {
        return Ok(());
    };
    args.push(flag.to_string());
    args.push(value);
    Ok(())
}

/// Append one positional argument when `key` is present.
///
/// `gh repo view` takes `[HOST/]OWNER/REPO` as a positional argument and has
/// no `--repo` flag. The value uses the same leading-`-` rejection as
/// [`push_optional_flag`]: `gh` would otherwise parse it as a flag.
pub(in crate::builtin::github) fn push_optional_positional(
    args: &mut Vec<String>,
    input: &Value,
    key: &str,
) -> Result<(), OrbitError> {
    let Some(value) = optional_gh_value(input, key)? else {
        return Ok(());
    };
    args.push(value);
    Ok(())
}

/// Read an optional `gh` argument, or reject one that starts with `-`.
///
/// Missing, non-string, and blank values are absent. A present value is
/// trimmed; the rejection message quotes that trimmed text.
fn optional_gh_value(input: &Value, key: &str) -> Result<Option<String>, OrbitError> {
    let Some(value) = input.get(key).and_then(Value::as_str) else {
        return Ok(None);
    };
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.starts_with('-') {
        return Err(OrbitError::InvalidInput(format!(
            "invalid `{key}`: \"{value}\"; must not start with `-`"
        )));
    }
    Ok(Some(value.to_string()))
}

/// Refuse a present `key` that is neither a string nor null.
///
/// [`push_optional_flag`] treats any other JSON type as absent, which would turn
/// a narrowed query into an unfiltered one.
pub(in crate::builtin::github) fn require_string_if_present(
    input: &Value,
    key: &str,
    example: &str,
) -> Result<(), OrbitError> {
    match input.get(key) {
        None | Some(Value::Null | Value::String(_)) => Ok(()),
        Some(_) => Err(OrbitError::InvalidInput(format!(
            "invalid `{key}`: pass a string, for example {example}; a JSON number or other type is not accepted"
        ))),
    }
}

/// The optional run `attempt`, a positive integer. `None` means the latest.
pub(in crate::builtin::github) fn optional_attempt(
    input: &Value,
) -> Result<Option<u64>, OrbitError> {
    let attempt = match input.get("attempt") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Number(number)) => number.as_u64(),
        Some(Value::String(text)) => text.trim().parse::<u64>().ok(),
        Some(_) => None,
    };
    attempt
        .filter(|attempt| *attempt > 0)
        .map(Some)
        .ok_or_else(|| OrbitError::InvalidInput("`attempt` must be a positive integer".to_string()))
}

/// Append `--attempt <n>` when the caller chose a run attempt.
pub(in crate::builtin::github) fn push_attempt_flag(
    args: &mut Vec<String>,
    input: &Value,
) -> Result<(), OrbitError> {
    if let Some(attempt) = optional_attempt(input)? {
        args.push("--attempt".to_string());
        args.push(attempt.to_string());
    }
    Ok(())
}

/// A run URL without the trailing `/attempts/<n>` GitHub adds for one attempt.
pub(in crate::builtin::github) fn without_attempt_suffix(url: &str) -> &str {
    match url.rsplit_once("/attempts/") {
        Some((run, attempt))
            if !attempt.is_empty() && attempt.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            run
        }
        _ => url,
    }
}

/// The `owner/name` path segment for a `gh api repos/...` endpoint.
///
/// Without an explicit `repo`, `gh` resolves its own `{owner}/{repo}`
/// placeholders from the working directory. With one, every character is
/// checked before it reaches a URL path: an unvalidated value would let a
/// caller append query parameters or traverse to another endpoint.
pub(in crate::builtin::github) fn repository_path(input: &Value) -> Result<String, OrbitError> {
    let Some(raw) = input.get("repo").and_then(Value::as_str) else {
        return Ok("{owner}/{repo}".to_string());
    };
    let repo = raw.trim();
    if !is_repository_path(repo) {
        return Err(OrbitError::InvalidInput(format!(
            "invalid `repo`: \"{repo}\"; expected owner/name using ASCII letters, digits, '.', '-', or '_'"
        )));
    }
    Ok(repo.to_string())
}

/// The `owner` and `name` GraphQL variables for the caller's `repo`, or `gh`'s
/// `{owner}` and `{repo}` placeholders, which it resolves from its working
/// directory, when the caller named none.
pub(in crate::builtin::github) fn owner_and_name(
    input: &Value,
) -> Result<(String, String), OrbitError> {
    let repo = repository_path(input)?;
    Ok(repo
        .split_once('/')
        .map(|(owner, name)| (owner.to_string(), name.to_string()))
        .unwrap_or_else(|| ("{owner}".to_string(), "{repo}".to_string())))
}

/// Whether `repo` is exactly `owner/name`, each a non-empty run of ASCII letters,
/// digits, `-`, `_` and `.` that is not made only of dots. GitHub forbids `.` and
/// `..` as owner or repository names, and either would walk out of the
/// `repos/<owner>/<name>` endpoint.
pub(in crate::builtin::github) fn is_repository_path(repo: &str) -> bool {
    let valid_part = |part: &str| {
        !part.is_empty()
            && !part.chars().all(|ch| ch == '.')
            && part
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    };
    let mut parts = repo.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(owner), Some(name), None) if valid_part(owner) && valid_part(name)
    )
}

/// Read an optional positive bound, clamped into `[1, max]`.
pub(in crate::builtin::github) fn bounded_limit(
    input: &Value,
    key: &str,
    default: u64,
    max: u64,
) -> Result<u64, OrbitError> {
    let Some(value) = input.get(key) else {
        return Ok(default);
    };
    let raw = match value {
        Value::Number(number) => number.as_u64().ok_or_else(|| {
            OrbitError::InvalidInput(format!("`{key}` must be a positive integer"))
        })?,
        Value::String(text) => text.trim().parse::<u64>().map_err(|error| {
            OrbitError::InvalidInput(format!("`{key}` must be a positive integer: {error}"))
        })?,
        Value::Null => return Ok(default),
        _ => {
            return Err(OrbitError::InvalidInput(format!(
                "`{key}` must be a positive integer"
            )));
        }
    };
    if raw == 0 {
        return Err(OrbitError::InvalidInput(format!(
            "`{key}` must be greater than zero"
        )));
    }
    Ok(raw.min(max))
}

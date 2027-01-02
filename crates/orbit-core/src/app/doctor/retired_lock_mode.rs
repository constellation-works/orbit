//! The move from `[[workflow.lock_modes]]` to `workflow.unlocked_context_paths`.
//!
//! A lock mode was a regex and the list holds globs, so only a rule that names
//! exact paths is moved. Everything else is refused with the key kept: a guess
//! would change which tasks run side by side.

use orbit_common::OrbitError;
use orbit_common::fs::unlocked_path::{
    DEFAULT_UNLOCKED_CONTEXT_PATHS, UNLOCKED_CONTEXT_PATHS_KEY, UnlockedContextPaths,
};
use orbit_common::security::redaction::redact_home_dir;
use orbit_config::ConfigScope;
use std::path::Path;

/// More optional parts than this in one pattern are refused, not expanded.
const MAX_OPTIONAL_PARTS: usize = 4;

/// The `workflow.unlocked_context_paths` value that keeps what the file's
/// shared lock modes mean, or `None` when it has none. `document` is the file
/// at `path` and `lower` the global file beneath a workspace one.
pub(super) fn unlocked_paths_replacing_lock_modes(
    document: &toml::Value,
    lower: Option<&toml::Value>,
    scope: ConfigScope,
    path: &Path,
) -> Result<Option<Vec<String>>, OrbitError> {
    let Some(entries) = setting(document, "lock_modes") else {
        return Ok(None);
    };
    let refuse = |reason: String| {
        OrbitError::InvalidInput(format!(
            "cannot automatically move workflow.lock_modes from {} to \
             {UNLOCKED_CONTEXT_PATHS_KEY}: {reason}. List the shared paths there yourself, \
             a whole folder as `folder/**`, delete workflow.lock_modes, then rerun the repair; \
             no config files were changed",
            redact_home_dir(&path.display().to_string())
        ))
    };
    let (shared, exclusive) = read_entries(entries).map_err(refuse)?;
    // Without a shared entry every overlap already blocks, as without the key.
    if shared.is_empty() {
        return Ok(None);
    }
    if scope == ConfigScope::Global {
        return Err(refuse(
            "the global file also applies to workspaces this repair does not see, and one that \
             sets its own list would lose the shared paths"
                .to_string(),
        ));
    }
    if exclusive {
        return Err(refuse(
            "it mixes shared and exclusive entries, whose order the list cannot express"
                .to_string(),
        ));
    }
    let in_force = |key| setting(document, key).or_else(|| lower.and_then(|low| setting(low, key)));
    if in_force("unlocked_path_validation_commands")
        .and_then(toml::Value::as_array)
        .is_some_and(|commands| !commands.is_empty())
    {
        return Err(refuse(
            "workflow.unlocked_path_validation_commands is set, so a change to these paths \
             would also get shorter validation"
                .to_string(),
        ));
    }
    let mut patterns = match in_force("unlocked_context_paths") {
        Some(listed) => strings(listed)
            .ok_or_else(|| refuse(format!("{UNLOCKED_CONTEXT_PATHS_KEY} is not a list")))?,
        None => DEFAULT_UNLOCKED_CONTEXT_PATHS
            .iter()
            .map(|pattern| (*pattern).to_string())
            .collect(),
    };
    let mut moved = Vec::new();
    for pattern in shared {
        moved.extend(
            exact_paths(pattern).ok_or_else(|| {
                refuse(format!("the pattern `{pattern}` does not name exact paths"))
            })?,
        );
    }
    for path in &moved {
        if !patterns.contains(path) {
            patterns.push(path.clone());
        }
    }
    let unlocked =
        UnlockedContextPaths::new(&patterns, []).map_err(|error| refuse(error.to_string()))?;
    if let Some(locked) = moved
        .iter()
        .find(|path| !unlocked.unlocks(&format!("file:{path}")))
    {
        return Err(refuse(format!(
            "a `!` pattern in {UNLOCKED_CONTEXT_PATHS_KEY} keeps `{locked}` locked"
        )));
    }
    Ok(Some(patterns))
}

fn setting<'a>(document: &'a toml::Value, key: &str) -> Option<&'a toml::Value> {
    document.get("workflow")?.get(key)
}

fn strings(value: &toml::Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_string))
        .collect()
}

/// The shared patterns, and whether any entry is exclusive.
fn read_entries(entries: &toml::Value) -> Result<(Vec<&str>, bool), String> {
    let entries = entries
        .as_array()
        .ok_or_else(|| "it is not a list of tables".to_string())?;
    let mut shared = Vec::new();
    let mut exclusive = false;
    for (index, entry) in entries.iter().enumerate() {
        let label = format!("entry {}", index + 1);
        let pattern = entry
            .get("pattern")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("{label} has no pattern"))?;
        match entry.get("mode").map(toml::Value::as_str) {
            Some(Some("shared")) => shared.push(pattern),
            None | Some(Some("exclusive")) => exclusive = true,
            Some(_) => return Err(format!("{label} has an unknown mode")),
        }
    }
    Ok((shared, exclusive))
}

/// Every path an anchored pattern of plain characters, escaped punctuation and
/// optional `(part)?` groups matches. `None` for any other regex.
fn exact_paths(pattern: &str) -> Option<Vec<String>> {
    let mut rest = pattern.strip_prefix('^')?.strip_suffix('$')?;
    let mut paths = vec![String::new()];
    let mut optional_parts = 0;
    while !rest.is_empty() {
        let (part, optional, after) = match rest.strip_prefix('(') {
            Some(group) => {
                let (part, after) = literal(group)?;
                (part, true, after.strip_prefix(")?")?)
            }
            None => {
                let (part, after) = literal(rest)?;
                (part, false, after)
            }
        };
        if optional {
            optional_parts += 1;
            if optional_parts > MAX_OPTIONAL_PARTS {
                return None;
            }
            let without = paths.clone();
            paths.iter_mut().for_each(|path| path.push_str(&part));
            paths.splice(0..0, without);
        } else {
            paths.iter_mut().for_each(|path| path.push_str(&part));
        }
        rest = after;
    }
    // A `*` or a leading `!` means something else in the list.
    paths
        .iter()
        .all(|path| !path.is_empty() && !path.contains('*') && !path.starts_with('!'))
        .then_some(paths)
}

/// The non-empty run of literal characters `text` starts with, and the rest.
fn literal(text: &str) -> Option<(String, &str)> {
    let mut part = String::new();
    let mut rest = text;
    while let Some(ch) = rest.chars().next() {
        let taken = if ch == '\\' {
            let escaped = rest[1..].chars().next()?;
            if !escaped.is_ascii_punctuation() {
                return None;
            }
            part.push(escaped);
            2
        } else if ch.is_ascii_alphanumeric() || "_-/".contains(ch) {
            part.push(ch);
            1
        } else {
            break;
        };
        rest = &rest[taken..];
    }
    // `a?` and `a*` would repeat the last character, not end the part.
    (!part.is_empty() && !rest.starts_with(['?', '*', '+', '{'])).then_some((part, rest))
}

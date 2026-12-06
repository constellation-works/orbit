//! MCP canonical-to-advertised tool-name mapping shared by `adapter` and `error`.
//! Imports `orbit-types` and `serde_json`.

use orbit_types::tool::{ToolSchema, mcp_advertised_tool_name};
#[cfg(test)]
use rmcp::ErrorData as McpError;
#[cfg(test)]
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ToolNameCollision {
    pub(super) advertised_name: String,
    pub(super) canonical_names: Vec<String>,
}

impl ToolNameCollision {
    #[cfg(test)]
    pub(super) fn into_mcp_error(self) -> McpError {
        let message = self.to_string();
        McpError::internal_error(
            message,
            Some(json!({
                "code": "tool_name_collision",
                "advertised_name": self.advertised_name,
                "canonical_names": self.canonical_names,
            })),
        )
    }
}

impl fmt::Display for ToolNameCollision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "MCP tool name collision: advertised name '{}' is produced by canonical tools {}; rename one tool before exposing over MCP",
            self.advertised_name,
            self.canonical_names.join(", ")
        )
    }
}

/// What the caller sent in one tool call, so a refusal that quotes it back
/// keeps the caller's own text.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct CallLiterals<'a> {
    /// Canonical name of the tool being called.
    pub(crate) tool: &'a str,
    /// Every string value in the call's arguments.
    pub(crate) strings: &'a [String],
}

/// Sanitize an Orbit tool name into the character set MCP clients accept.
///
/// Cursor enforces `[a-zA-Z0-9_]` and VS Code enforces `[a-z0-9_-]`. Replacing
/// `.` with `_` keeps Orbit's existing names within the intersection of both
/// rule sets without renaming any internal canonical identifier.
pub(super) fn sanitize_tool_name(name: &str) -> String {
    mcp_advertised_tool_name(name)
}

pub(super) fn build_name_map(
    schemas: &[ToolSchema],
) -> Result<HashMap<String, String>, ToolNameCollision> {
    let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for schema in schemas {
        grouped
            .entry(sanitize_tool_name(&schema.name))
            .or_default()
            .push(schema.name.clone());
    }

    let mut map = HashMap::with_capacity(schemas.len());
    for (advertised_name, mut canonical_names) in grouped {
        let has_duplicate = canonical_names.len() > 1;
        canonical_names.sort();
        canonical_names.dedup();
        if has_duplicate {
            return Err(ToolNameCollision {
                advertised_name,
                canonical_names,
            });
        }
        if let Some(canonical_name) = canonical_names.pop() {
            map.insert(advertised_name, canonical_name);
        }
    }
    Ok(map)
}

/// Rewrite canonical tool names in `text` to the names `tools/list` advertises,
/// except in runnable `orbit tool run` examples, which need the CLI names.
///
/// A description is written once, in canonical terms, and is shared with
/// `orbit tool list`, where the dotted form is the callable one. An MCP client
/// can only call `orbit_task_show`, so the prose it reads must say that. Only
/// the exact canonical names in `canonical_names` are rewritten, and only as
/// whole names: `_meta.orbit.workspace` and a longer dotted path are left alone.
pub(crate) fn advertise_tool_names(text: &str, canonical_names: &[&str]) -> String {
    rewrite_tool_names(text, canonical_names, |_| true)
}

/// Every string value nested anywhere in `value`.
pub(crate) fn string_values(value: &serde_json::Value) -> Vec<String> {
    use serde_json::Value;
    match value {
        Value::String(text) => vec![text.trim().to_owned()],
        Value::Array(items) => items.iter().flat_map(string_values).collect(),
        Value::Object(object) => object.values().flat_map(string_values).collect(),
        _ => Vec::new(),
    }
}

/// [`advertise_tool_names`] for a refusal to one call. A canonical name the
/// caller sent (a rejected `action`, an artifact `path`) is echoed verbatim:
/// rewriting it would report input the caller never made. The one name a
/// refusal also uses as its own subject is the called tool, so when the
/// caller sent that name and the message holds it more than once, its first
/// occurrence is the subject and is rewritten.
pub(crate) fn advertise_tool_names_for_call(
    text: &str,
    canonical_names: &[&str],
    call: CallLiterals<'_>,
) -> String {
    let sent = |name: &str| call.strings.iter().any(|value| value == name);
    let mut occurrences = std::collections::HashMap::<String, usize>::new();
    rewrite_tool_names(text, canonical_names, |name| {
        *occurrences.entry(name.to_owned()).or_default() += 1;
        true
    });
    let mut seen = std::collections::HashMap::<String, usize>::new();
    rewrite_tool_names(text, canonical_names, |name| {
        let index = seen.entry(name.to_owned()).or_default();
        *index += 1;
        if !sent(name) {
            return true;
        }
        name == call.tool && *index == 1 && occurrences.get(name).is_some_and(|n| *n > 1)
    })
}

/// Walk `text`, asking `rewrite` about each canonical name found whole; a
/// `false` answer copies that occurrence unchanged.
fn rewrite_tool_names(
    text: &str,
    canonical_names: &[&str],
    mut rewrite: impl FnMut(&str) -> bool,
) -> String {
    const CLI_TOOL_RUN_PREFIX: &str = "orbit tool run ";
    let is_path_char = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    'scan: while let Some(ch) = rest.chars().next() {
        // A name can only start at a word boundary; a path that does not
        // match is copied whole, so a name is never found inside `xorbit.a.b`
        // or `_meta.orbit.workspace`.
        for name in canonical_names {
            if rest.starts_with(name) && name_ends_here(&rest[name.len()..]) {
                // The CLI resolves canonical names, while MCP prose calls
                // the advertised name through `tools/call`.
                if !rewrite(name) || out.ends_with(CLI_TOOL_RUN_PREFIX) {
                    out.push_str(name);
                } else {
                    out.push_str(&sanitize_tool_name(name));
                }
                rest = &rest[name.len()..];
                continue 'scan;
            }
        }
        let width = if is_path_char(ch) {
            rest.find(|c: char| !is_path_char(c)).unwrap_or(rest.len())
        } else {
            ch.len_utf8()
        };
        out.push_str(&rest[..width]);
        rest = &rest[width..];
    }
    out
}

/// A tool name ends where the next character cannot continue a dotted path;
/// sentence punctuation after the name is not part of it.
fn name_ends_here(after: &str) -> bool {
    let mut chars = after.chars();
    let continues = |c: char| c.is_alphanumeric() || c == '_';
    match chars.next() {
        None => true,
        Some(c) if continues(c) => false,
        Some('.') => !chars.next().is_some_and(continues),
        Some(_) => true,
    }
}

/// [`advertise_tool_names`] over every `description` string in a JSON Schema,
/// wherever it nests.
pub(super) fn advertise_tool_names_in_schema(
    schema: &mut serde_json::Map<String, serde_json::Value>,
    canonical_names: &[&str],
) {
    use serde_json::Value;
    for (key, value) in schema.iter_mut() {
        match value {
            Value::String(text) if key == "description" => {
                *text = advertise_tool_names(text, canonical_names);
            }
            Value::Object(object) => advertise_tool_names_in_schema(object, canonical_names),
            Value::Array(items) => {
                for item in items {
                    if let Value::Object(object) = item {
                        advertise_tool_names_in_schema(object, canonical_names);
                    }
                }
            }
            _ => {}
        }
    }
}

//! `github.tag.list`: a repository's tags, or whether one named tag exists.

use orbit_common::OrbitError;
use orbit_exec::ExecRequest;
use serde_json::{Value, json};

use crate::{TIMEOUT_DEFAULT_MS, check_exec_result};

const DEFAULT_LIMIT: u64 = 30;

const MAX_LIMIT: u64 = 100;

super::gh_tool! {
    pub struct GithubTagListTool;
    name: "github.tag.list";
    description: concat!(
        "List a repository's tags with the commit each points at, ",
        "or check whether one named tag exists."
    );
    parameters: [
        super::tool_param(
            "name",
            "Exact tag name to look up (for example v0.4.0); omit to list tags",
            "string",
            false,
        ),
        super::tool_param(
            "limit",
            "Maximum tags to list when no name is given (default 30, capped at 100)",
            "integer",
            false,
        ),
        super::tool_param(
            "repo",
            "Repository in owner/name format (uses current directory if omitted)",
            "string",
            false,
        ),
    ];
    execution_kind: ReadOnly;
    request: |ctx, input| {
        orbit_common::protocol::tool_input::reject_unknown_tool_fields(
            input,
            &["name", "limit", "repo"],
        )?;
        build_exec_request(input).map(|request| super::in_tool_workspace(request, ctx))
    }
    response: |_ctx, input, result| {
        check_exec_result(result, "gh api tags")?;
        let answer = super::parse_gh_json(&result.stdout, "gh api tags")?;
        Ok(project_tags(tag_name(input)?.as_deref(), &answer))
    }
}

/// `gh api` on the tag listing, or on the refs matching one named tag.
pub fn build_exec_request(input: &Value) -> Result<ExecRequest, OrbitError> {
    let repo = super::repository_path(input)?;
    let endpoint = match tag_name(input)? {
        Some(name) => format!("repos/{repo}/git/matching-refs/tags/{name}"),
        None => format!(
            "repos/{repo}/tags?per_page={}",
            super::bounded_limit(input, "limit", DEFAULT_LIMIT, MAX_LIMIT)?
        ),
    };
    Ok(super::gh_exec_request(
        vec!["api".to_string(), endpoint],
        None,
        TIMEOUT_DEFAULT_MS,
    ))
}

/// The tag `name` the caller asked about, checked before it reaches a URL
/// path: ASCII letters, digits, `.`, `-`, `_`, `+` and inner `/`, with no
/// empty or dot-only segment that could walk to another endpoint.
fn tag_name(input: &Value) -> Result<Option<String>, OrbitError> {
    let Some(raw) = input.get("name").and_then(Value::as_str) else {
        return Ok(None);
    };
    let name = raw.trim();
    if name.is_empty() {
        return Ok(None);
    }
    let valid_segment = |segment: &str| {
        !segment.is_empty()
            && !segment.chars().all(|ch| ch == '.')
            && segment
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | '+'))
    };
    if name.starts_with('-') || !name.split('/').all(valid_segment) {
        return Err(OrbitError::InvalidInput(format!(
            "invalid `name`: \"{name}\"; expected a tag name using ASCII letters, digits, \
             '.', '-', '_', '+' or '/'"
        )));
    }
    Ok(Some(name.to_string()))
}

/// Project a tag listing (`[{name, commit: {sha}}]`) or a matching-refs answer
/// (`[{ref: "refs/tags/…", object: {sha, type}}]`) into `{count, tags}`; a
/// named lookup adds `found`, true only for an exact match.
pub fn project_tags(name: Option<&str>, answer: &Value) -> Value {
    let entries = answer.as_array().map(Vec::as_slice).unwrap_or_default();
    match name {
        Some(name) => {
            let exact = format!("refs/tags/{name}");
            let tags: Vec<Value> = entries
                .iter()
                .filter(|entry| entry["ref"].as_str() == Some(exact.as_str()))
                .map(|entry| {
                    json!({
                        "name": name,
                        "sha": entry["object"]["sha"],
                        "object_type": entry["object"]["type"],
                    })
                })
                .collect();
            json!({
                "name": name,
                "found": !tags.is_empty(),
                "count": tags.len(),
                "tags": tags,
            })
        }
        None => {
            let tags: Vec<Value> = entries
                .iter()
                .map(|entry| json!({"name": entry["name"], "sha": entry["commit"]["sha"]}))
                .collect();
            json!({"count": tags.len(), "tags": tags})
        }
    }
}

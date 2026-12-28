//! `github.ref.checks`: the required-check outcome on a branch's head.
//!
//! Two reads: the branch's head commit, its classic branch-protection
//! contexts and its check rollup (GraphQL), then the repository rulesets that
//! apply to the branch (REST). A check is required when either names it. The
//! rulesets read is reported apart, so a caller never mistakes a policy it
//! could not read for one that requires nothing.

use orbit_common::OrbitError;
use orbit_exec::ExecRequest;
use serde_json::{Value, json};

use crate::{TIMEOUT_DEFAULT_MS, check_exec_result};

/// The branch's head, classic required contexts and check rollup.
const REF_ROLLUP_QUERY: &str = "query($owner:String!,$repo:String!,$ref:String!){\
    repository(owner:$owner,name:$repo){\
    ref(qualifiedName:$ref){branchProtectionRule{requiredStatusChecks{context}} \
    target{... on Commit{oid statusCheckRollup{contexts(first:100){pageInfo{hasNextPage} \
    nodes{__typename ... on CheckRun{name status conclusion} \
    ... on StatusContext{context state}}}}}}}}}";

super::gh_tool! {
    pub struct GithubRefChecksTool;
    name: "github.ref.checks";
    description: concat!(
        "Read the required-check outcome on a branch's head commit: which checks ",
        "branch protection and rulesets require, each one's result, and an overall ",
        "passed, failed or pending verdict."
    );
    parameters: [
        super::tool_param(
            "branch",
            "Branch name whose head commit is checked (for example main), not a commit SHA",
            "string",
            true,
        ),
        super::tool_param(
            "repo",
            "Repository in owner/name format (uses current directory if omitted)",
            "string",
            false,
        ),
    ];
    execution_kind: ReadOnly;
    execute: |ctx, input| {
        reject_commit_ref(&input)?;
        orbit_common::protocol::tool_input::reject_unknown_tool_fields(
            &input,
            &["branch", "repo"],
        )?;
        let caller = super::quota_caller(ctx);
        let rollup_request = super::in_tool_workspace(rollup_request(&input)?, ctx);
        let rollup =
            crate::github_quota::run_gh_request(&ctx.env, caller, &rollup_request)?;
        check_exec_result(&rollup, "gh api graphql")?;
        let rollup = super::parse_gh_json(&rollup.stdout, "gh api graphql")?;
        let rules_request = super::in_tool_workspace(rules_request(&input)?, ctx);
        let rules = crate::github_quota::run_gh_request(&ctx.env, caller, &rules_request)
            .ok()
            .filter(|result| result.success)
            .and_then(|result| super::parse_gh_json(&result.stdout, "gh api rules/branches").ok());
        Ok(project_ref_checks(&branch(&input)?, &rollup, rules.as_ref()))
    }
}

/// The checked branch name: present, not flag-shaped, no whitespace.
fn branch(input: &Value) -> Result<String, OrbitError> {
    let branch = crate::require_str(input, "branch")?;
    let branch = branch.strip_prefix("refs/heads/").unwrap_or(&branch);
    if branch.starts_with('-')
        || branch
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(OrbitError::InvalidInput(format!(
            "invalid `branch`: \"{branch}\"; expected a branch name"
        )));
    }
    Ok(branch.to_string())
}

/// Refuses `ref` when it holds a commit SHA. The tool reads branch heads only,
/// so the generic unknown-field hint (`did you mean 'branch'?`) would send the
/// same SHA under another key. Name the route for one commit instead.
fn reject_commit_ref(input: &Value) -> Result<(), OrbitError> {
    let Some(reference) = input.get("ref").and_then(Value::as_str) else {
        return Ok(());
    };
    let looks_like_sha = (7..=64).contains(&reference.len())
        && reference.bytes().all(|byte| byte.is_ascii_hexdigit());
    if looks_like_sha {
        return Err(OrbitError::InvalidInput(
            "unknown field 'ref': this tool reads a branch head only, and a commit SHA is not a \
             branch. For one commit, call github.run.list with `commit` set to the full SHA, \
             then github.run.view"
                .into(),
        ));
    }
    Ok(())
}

/// The GraphQL read of the branch's head, classic contexts and rollup.
pub fn rollup_request(input: &Value) -> Result<ExecRequest, OrbitError> {
    let (owner, name) = super::owner_and_name(input)?;
    Ok(super::gh_exec_request(
        vec![
            "api".into(),
            "graphql".into(),
            "-F".into(),
            format!("owner={owner}"),
            "-F".into(),
            format!("repo={name}"),
            "-f".into(),
            format!("ref=refs/heads/{}", branch(input)?),
            "-f".into(),
            format!("query={REF_ROLLUP_QUERY}"),
        ],
        None,
        TIMEOUT_DEFAULT_MS,
    ))
}

/// The REST read of the rules that apply to the branch.
pub fn rules_request(input: &Value) -> Result<ExecRequest, OrbitError> {
    let repo = super::repository_path(input)?;
    let encoded: String = branch(input)?
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect();
    Ok(super::gh_exec_request(
        vec![
            "api".into(),
            format!("repos/{repo}/rules/branches/{encoded}?per_page=100"),
        ],
        None,
        TIMEOUT_DEFAULT_MS,
    ))
}

/// Classifies one check, a `StatusContext` or a check run, as `passed`,
/// `failed` or `pending`.
fn check_outcome(node: &Value) -> &'static str {
    let upper = |key: &str| node[key].as_str().unwrap_or_default().to_ascii_uppercase();
    if node["__typename"] == "StatusContext" {
        return match upper("state").as_str() {
            "SUCCESS" => "passed",
            "PENDING" | "EXPECTED" => "pending",
            _ => "failed",
        };
    }
    if upper("status") != "COMPLETED" {
        return "pending";
    }
    match upper("conclusion").as_str() {
        "SUCCESS" | "NEUTRAL" | "SKIPPED" => "passed",
        _ => "failed",
    }
}

/// Project both reads into the tool's answer. `rules` is `None` when the
/// rulesets read failed: required checks are then only the classic ones, and
/// `required_complete` says so.
pub fn project_ref_checks(branch: &str, rollup: &Value, rules: Option<&Value>) -> Value {
    let reference = rollup.pointer("/data/repository/ref");
    let Some(reference) = reference.filter(|value| !value.is_null()) else {
        return json!({"branch": branch, "found": false});
    };
    let mut required: Vec<String> = reference
        .pointer("/branchProtectionRule/requiredStatusChecks")
        .and_then(Value::as_array)
        .map(|checks| {
            checks
                .iter()
                .filter_map(|check| check["context"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let rules_readable = rules.and_then(Value::as_array).is_some();
    for rule in rules
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        if rule["type"] != "required_status_checks" {
            continue;
        }
        for check in rule
            .pointer("/parameters/required_status_checks")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            if let Some(context) = check["context"].as_str()
                && !required.iter().any(|name| name == context)
            {
                required.push(context.to_string());
            }
        }
    }
    let contexts = reference.pointer("/target/statusCheckRollup/contexts");
    let truncated = contexts
        .and_then(|contexts| contexts.pointer("/pageInfo/hasNextPage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let nodes = contexts
        .and_then(|contexts| contexts["nodes"].as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let checks: Vec<(String, &'static str)> = nodes
        .iter()
        .filter_map(|node| {
            node["name"]
                .as_str()
                .or_else(|| node["context"].as_str())
                .map(|name| (name.to_string(), check_outcome(node)))
        })
        .collect();
    // A required name can report more than once (a rerun, a second suite):
    // any pending report keeps it pending, else one pass is a pass.
    let required_checks: Vec<Value> = required
        .iter()
        .map(|name| {
            let reports: Vec<&str> = checks
                .iter()
                .filter(|(check, _)| check == name)
                .map(|(_, outcome)| *outcome)
                .collect();
            let outcome = if reports.contains(&"pending") {
                "pending"
            } else if reports.contains(&"passed") {
                "passed"
            } else if !reports.is_empty() {
                "failed"
            } else if truncated {
                "unknown"
            } else {
                "missing"
            };
            json!({"name": name, "outcome": outcome})
        })
        .collect();
    let outcome_of = |wanted: &str| {
        required_checks
            .iter()
            .any(|check| check["outcome"] == wanted)
    };
    let outcome = if required_checks.is_empty() {
        "no_required_checks"
    } else if outcome_of("failed") {
        "failed"
    } else if outcome_of("pending") || outcome_of("missing") || outcome_of("unknown") {
        "pending"
    } else {
        "passed"
    };
    let other_checks: Vec<Value> = checks
        .iter()
        .filter(|(name, _)| !required.contains(name))
        .map(|(name, outcome)| json!({"name": name, "outcome": outcome}))
        .collect();
    json!({
        "branch": branch,
        "found": true,
        "head_sha": reference.pointer("/target/oid"),
        "outcome": outcome,
        "required_checks": required_checks,
        "required_complete": rules_readable,
        "other_checks": other_checks,
        "checks_truncated": truncated,
    })
}

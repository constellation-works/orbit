//! `github.pr.delivery`: the evidence that says whether one pull request's
//! delivery has stalled.
//!
//! Two reads: the pull request's state, head, mergeability and both check
//! rollups, each check flagged required or not for this pull request, with the
//! base branch's ruleset rules (GraphQL), then the head branch's latest push
//! (REST), read only while the pull request is open. The answer is GitHub's,
//! unprojected, so every reader judges it with the one review-delivery rule.

use orbit_common::OrbitError;
use serde_json::{Value, json};

use crate::builtin::github;

github::gh_tool! {
    pub struct GithubPrDeliveryTool;
    name: "github.pr.delivery";
    description: concat!(
        "Read one pull request's delivery evidence: its state, head SHA and mergeability, ",
        "the check rollups on its head and on its base branch with each check's required ",
        "flag, the rules its base branch's rulesets apply, and the head branch's latest push."
    );
    parameters: [
        github::tool_param("number", "Pull-request number", "string", true),
        github::tool_param(
            "hostname",
            "Host for the read (only github.com)",
            "string",
            false,
        ),
        github::tool_param(
            "deadline_ms",
            "Read deadline as Unix milliseconds",
            "integer",
            false,
        ),
        github::tool_param(
            "repo",
            "Repository in owner/name format (uses current directory if omitted)",
            "string",
            false,
        ),
    ];
    execution_kind: ReadOnly;
    execute: |ctx, input| {
        orbit_common::protocol::tool_input::reject_unknown_tool_fields(
            &input,
            &["number", "repo", "deadline_ms", "hostname"],
        )?;
        let number = pull_request_number(&input)?;
        let (owner, name) = github::owner_and_name(&input)?;
        let caller = github::quota_caller(ctx);
        let deadline = input.get("deadline_ms").map(|value| {
            value.as_u64().ok_or_else(|| OrbitError::InvalidInput("Invalid read deadline".into()))
        }).transpose()?;
        let mut request = github::in_tool_workspace(
            github::task_prs::review_delivery(number, &owner, &name),
            ctx,
        );
        bind_hostname(&mut request, &input)?;
        bound_request(&mut request, deadline)?;
        let result = crate::github_quota::run_gh_request(&ctx.env, caller, &request)?;
        github::check_gh_result(ctx, &input, &result, "gh api graphql")?;
        let answer = github::parse_gh_json(&result.stdout, "gh api graphql")?;
        let pull = answer["data"]["repository"]["pullRequest"].clone();
        // An unreadable push leaves the stall's age unknown, never the read
        // failed: the reader decides without it.
        let head_push = head_push_request(&pull)
            .map(|request| github::in_tool_workspace(request, ctx))
            .and_then(|mut request| {
                bind_hostname(&mut request, &input).ok()?;
                bound_request(&mut request, deadline).ok()?;
                crate::github_quota::run_gh_request(&ctx.env, caller, &request).ok()
            })
            .filter(|result| result.success)
            .and_then(|result| github::parse_gh_json(&result.stdout, "gh api activity").ok())
            .map_or(Value::Null, |activity| activity[0].clone());
        Ok(json!({
            "number": number,
            "repository": answer["data"]["repository"]["nameWithOwner"],
            "pull_request": pull,
            "head_push": head_push,
        }))
    }
}

/// The pull-request number, numeric only.
fn pull_request_number(input: &Value) -> Result<u64, OrbitError> {
    let number = github::require_numeric_id(input, "number")?;
    number.parse::<u64>().map_err(|error| {
        OrbitError::InvalidInput(format!("invalid `number`: \"{number}\"; {error}"))
    })
}

/// The read of the head branch's latest push, for an open pull request that
/// names its head repository and branch.
fn head_push_request(pull: &Value) -> Option<orbit_exec::ExecRequest> {
    if pull["state"] != "OPEN" {
        return None;
    }
    let repository = pull["headRepository"]["nameWithOwner"].as_str()?;
    let branch = pull["headRefName"].as_str()?;
    github::task_prs::review_delivery_head_activity(repository, branch).ok()
}

fn bound_request(
    request: &mut orbit_exec::ExecRequest,
    deadline: Option<u64>,
) -> Result<(), OrbitError> {
    if let Some(deadline) = deadline {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| OrbitError::Execution(format!("Read clock: {error}")))?;
        let remaining = deadline.saturating_sub(u64::try_from(now.as_millis()).unwrap_or(u64::MAX));
        if remaining == 0 {
            return Err(OrbitError::Execution(
                "Review delivery read budget exhausted".into(),
            ));
        }
        request.timeout_ms = Some(request.timeout_ms.unwrap_or(remaining).min(remaining));
    }
    Ok(())
}

/// Bind both reads to the explicitly selected public GitHub host.
fn bind_hostname(request: &mut orbit_exec::ExecRequest, input: &Value) -> Result<(), OrbitError> {
    if let Some(host) = input.get("hostname") {
        if host.as_str() != Some("github.com") {
            return Err(OrbitError::InvalidInput(
                "Unsupported GitHub hostname".into(),
            ));
        }
        request
            .args
            .extend(["--hostname".into(), "github.com".into()]);
    }
    Ok(())
}

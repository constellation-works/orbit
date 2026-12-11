//! `github.pr.delivery`: the evidence that says whether one pull request's
//! delivery has stalled.
//!
//! Two reads: the pull request's state, head, mergeability and both check
//! rollups, each check flagged required or not for this pull request
//! (GraphQL), then the head branch's latest push (REST), read only while the
//! pull request is open. The answer is GitHub's, unprojected, so every reader
//! judges it with the one review-delivery rule.

use orbit_common::OrbitError;
use serde_json::{Value, json};

use crate::check_exec_result;

super::gh_tool! {
    pub struct GithubPrDeliveryTool;
    name: "github.pr.delivery";
    description: concat!(
        "Read one pull request's delivery evidence: its state, head SHA and mergeability, ",
        "the check rollups on its head and on its base branch with each check's required ",
        "flag, and the head branch's latest push."
    );
    parameters: [
        super::tool_param("number", "Pull-request number", "string", true),
        super::tool_param(
            "repo",
            "Repository in owner/name format (uses current directory if omitted)",
            "string",
            false,
        ),
    ];
    execute: |ctx, input| {
        orbit_common::protocol::tool_input::reject_unknown_tool_fields(
            &input,
            &["number", "repo"],
        )?;
        let number = pull_request_number(&input)?;
        let (owner, name) = super::owner_and_name(&input)?;
        let caller = super::quota_caller(ctx);
        let request = super::in_tool_workspace(
            super::task_prs::review_delivery(number, &owner, &name),
            ctx,
        );
        let result = crate::github_quota::run_gh_request(&ctx.env, caller, &request)?;
        check_exec_result(&result, "gh api graphql")?;
        let answer = super::parse_gh_json(&result.stdout, "gh api graphql")?;
        let pull = answer["data"]["repository"]["pullRequest"].clone();
        // An unreadable push leaves the stall's age unknown, never the read
        // failed: the reader decides without it.
        let head_push = head_push_request(&pull)
            .map(|request| super::in_tool_workspace(request, ctx))
            .and_then(|request| {
                crate::github_quota::run_gh_request(&ctx.env, caller, &request).ok()
            })
            .filter(|result| result.success)
            .and_then(|result| super::parse_gh_json(&result.stdout, "gh api activity").ok())
            .map_or(Value::Null, |activity| activity[0].clone());
        Ok(json!({
            "number": number,
            "pull_request": pull,
            "head_push": head_push,
        }))
    }
}

/// The pull-request number, numeric only.
fn pull_request_number(input: &Value) -> Result<u64, OrbitError> {
    let number = super::require_numeric_id(input, "number")?;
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
    super::task_prs::review_delivery_head_activity(repository, branch).ok()
}

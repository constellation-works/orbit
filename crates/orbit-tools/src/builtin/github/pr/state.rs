//! `github.pr.state`: one pull request's state, draft flag and head.

use orbit_common::OrbitError;
use orbit_exec::ExecRequest;
use serde_json::Value;

use crate::builtin::github;
use crate::{TIMEOUT_DEFAULT_MS, check_exec_result};

/// The `gh pr view --json` fields this tool projects.
const PR_VIEW_FIELDS: &str = concat!(
    "number,title,state,isDraft,headRefName,headRefOid,baseRefName,url,updatedAt,",
    "mergedAt,mergeStateStatus,reviewDecision"
);

github::gh_tool! {
    pub struct GithubPrStateTool;
    name: "github.pr.state";
    description: concat!(
        "Read one pull request: its state (open, closed or merged), draft flag, ",
        "head SHA, base branch, merge state and review decision."
    );
    parameters: [
        github::tool_param("number", "Pull-request number", "string", true),
        github::tool_param(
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
            &["number", "repo"],
        )?;
        build_exec_request(input).map(|request| github::in_tool_workspace(request, ctx))
    }
    response: |_ctx, _input, result| {
        check_exec_result(result, "gh pr view")?;
        let pull = github::parse_gh_json(&result.stdout, "gh pr view")?;
        Ok(project_pull_request_view(&pull))
    }
}

/// `gh pr view <number> --json …`, numeric `number` only.
pub fn build_exec_request(input: &Value) -> Result<ExecRequest, OrbitError> {
    let mut args = vec![
        "pr".to_string(),
        "view".to_string(),
        github::require_numeric_id(input, "number")?,
    ];
    github::push_repo_flag(&mut args, input)?;
    args.push("--json".to_string());
    args.push(PR_VIEW_FIELDS.to_string());
    Ok(github::gh_exec_request(args, None, TIMEOUT_DEFAULT_MS))
}

/// Reshape a `gh pr view` answer into the `github.pr.list` entry shape plus
/// what only a single-PR read reports.
pub fn project_pull_request_view(pull: &Value) -> Value {
    let mut view = super::project_pull_request(pull);
    if let Some(object) = view.as_object_mut() {
        object.insert("merged_at".into(), pull["mergedAt"].clone());
        object.insert("merge_state".into(), pull["mergeStateStatus"].clone());
        object.insert("review_decision".into(), pull["reviewDecision"].clone());
    }
    view
}

use orbit_common::OrbitError;
use orbit_exec::ExecRequest;
use orbit_types::tool::{ToolParam, ToolSchema};
use serde_json::Value;

use crate::ToolContext;
use crate::github_quota::GithubCaller;

/// The checkout a repository-scoped `gh` call made through a registered tool
/// runs in: the caller's selected workspace, else its cwd.
///
/// Without an explicit `repo`, `gh` resolves the repository from its working
/// directory, so leaving it unset would query whatever checkout the host
/// process happened to start in rather than the one the caller selected.
pub(in crate::builtin::github) fn tool_workspace_dir(ctx: &ToolContext) -> Option<String> {
    ctx.workspace_root
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned())
        .or_else(|| ctx.cwd.clone())
}

/// Bind `request` to the caller's selected workspace, when it has one.
pub(in crate::builtin::github) fn in_tool_workspace(
    mut request: ExecRequest,
    ctx: &ToolContext,
) -> ExecRequest {
    if let Some(dir) = tool_workspace_dir(ctx) {
        request.current_dir = Some(dir);
    }
    request
}

/// The quota class a `github.*` tool call spends as: an agent's, unless the
/// host dispatched it as a deterministic job step.
pub(crate) fn quota_caller(ctx: &ToolContext) -> crate::github_quota::GithubCaller {
    match ctx.caller {
        crate::ToolCaller::Agent => GithubCaller::Agent,
        crate::ToolCaller::DeterministicStep(_) => GithubCaller::Background,
    }
}

/// The `read_run_log_guarded` guard that admits each read of a `github.*` tool
/// call against the host's quota. An older-CLI retry without
/// `--allow-escape-sequences` reuses the admitted request and remaining
/// deadline without another guard call; a 401 replacement is admitted again.
/// It returns the request with only the timeout budget left after admission,
/// or the typed timeout when admission spent it all.
pub(crate) fn quota_admission(
    ctx: &ToolContext,
) -> impl Fn(&ExecRequest) -> Result<ExecRequest, OrbitError> {
    let caller = quota_caller(ctx);
    move |request| crate::github_quota::admit_gh_request_within_budget(&ctx.env, caller, request)
}

pub(in crate::builtin::github) fn gh_schema(
    name: &str,
    description: &str,
    parameters: Vec<ToolParam>,
) -> ToolSchema {
    ToolSchema {
        name: name.to_string(),
        description: description.to_string(),
        parameters,
        builtin: true,
        additional_properties: None,
    }
}

/// Parse a `gh --json` payload, naming the command in the failure.
pub fn parse_gh_json(stdout: &str, label: &str) -> Result<Value, OrbitError> {
    serde_json::from_str(stdout)
        .map_err(|error| OrbitError::Execution(format!("failed to parse {label} output: {error}")))
}

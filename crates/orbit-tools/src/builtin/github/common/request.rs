use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_exec::ExecRequest;
use orbit_types::tool::{ExecutionResult, ToolParam, ToolSchema};
use serde_json::Value;

use crate::ToolContext;
use crate::github_quota::GithubCaller;

/// Lowercased sentence `gh` prints when the directory's configured git
/// remotes point to no known GitHub host, so an omitted `repo` cannot be
/// resolved.
///
/// `gh run` prefixes it with `failed to determine base repo:`. Other commands
/// prefix a path or placeholder error (`unable to expand placeholder in path:`,
/// `error parsing "owner" value:`), or print it bare. Every shape contains
/// this sentence. Matching the `gh run` prefix would miss the other commands,
/// and would also treat network, credential and quota failures that share
/// that prefix as a missing GitHub remote.
const NON_GITHUB_REMOTE_MARKER: &str =
    "none of the git remotes configured for this repository point to a known github host";

/// Lowercased cause `gh` prints when the directory has no git remotes at all,
/// in the same per-command wrappers as [`NON_GITHUB_REMOTE_MARKER`]: the
/// `failed to determine base repo:` prefix on `gh run`, a placeholder wrapper
/// on `gh api`, or bare on `gh pr`.
const NO_GIT_REMOTES_MARKER: &str = "no git remotes found";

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

/// Whether the caller omitted `repo` (absent, null, non-string or blank, the
/// same spellings [`super::push_repo_flag`] and friends treat as absent), so
/// `gh` had to resolve the repository from its working directory.
fn repo_omitted(input: &Value) -> bool {
    !input
        .get("repo")
        .and_then(Value::as_str)
        .is_some_and(|repo| !repo.trim().is_empty())
}

/// The invalid-input error for `gh` refusing an omitted `repo` because the
/// directory has no usable GitHub remote — none configured, or none pointing
/// at a known GitHub host — or `None` when `diagnostic` is any other failure.
/// A missing login also mentions `gh auth login`, but without either cause it
/// stays on the execution-error path. The `gh run` wrapper
/// `failed to determine base repo:` is not itself this refusal: network,
/// credential and quota failures share that wrapper.
///
/// The message is built fresh rather than quoting `gh`: `gh`'s own text
/// advises `gh auth login`, which does not help when the directory simply
/// has no GitHub remote. Redaction still applies, to the directory name.
pub(in crate::builtin::github) fn base_repo_refusal_error(
    ctx: &ToolContext,
    input: &Value,
    diagnostic: &str,
) -> Option<OrbitError> {
    if !repo_omitted(input) {
        return None;
    }
    let lowered = diagnostic.to_ascii_lowercase();
    let cause = if lowered.contains(NON_GITHUB_REMOTE_MARKER) {
        "none of its git remotes point to a known GitHub host"
    } else if lowered.contains(NO_GIT_REMOTES_MARKER) {
        "it has no git remotes"
    } else {
        return None;
    };
    let remedy = "Pass `repo` as owner/name, or select a workspace whose remote is on \
                  GitHub, and retry.";
    let message = match tool_workspace_dir(ctx) {
        Some(dir) => format!(
            "gh could not determine the GitHub repository for directory \"{dir}\": \
             {cause}. {remedy}"
        ),
        None => format!(
            "gh could not determine the GitHub repository for the directory it ran in: \
             {cause}. {remedy}"
        ),
    };
    Some(OrbitError::InvalidInput(redact_all(&message)))
}

/// [`crate::check_exec_result`] for a tool with an optional `repo`: a
/// base-repository refusal becomes the invalid-input error above, and every
/// other failure keeps the shared execution-error path with `gh`'s text.
pub(in crate::builtin::github) fn check_gh_result(
    ctx: &ToolContext,
    input: &Value,
    result: &ExecutionResult,
    label: &str,
) -> Result<(), OrbitError> {
    if result.success {
        return Ok(());
    }
    if let Some(error) = base_repo_refusal_error(ctx, input, &result.stderr) {
        return Err(error);
    }
    crate::check_exec_result(result, label)
}

/// Parse a `gh --json` payload, naming the command in the failure.
pub fn parse_gh_json(stdout: &str, label: &str) -> Result<Value, OrbitError> {
    serde_json::from_str(stdout)
        .map_err(|error| OrbitError::Execution(format!("failed to parse {label} output: {error}")))
}

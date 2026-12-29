#![expect(
    clippy::arbitrary_source_item_ordering,
    reason = "the `gh_tool` re-export must follow the `macro_rules!` that defines it, because textual macro scope reaches only later items"
)]

use super::*;
use crate::github_quota::GithubCaller;

pub use crate::gh_request::gh_exec_request;
pub(super) use crate::tool::tool_param;

/// The checkout a repository-scoped `gh` call made through a registered tool
/// runs in: the caller's selected workspace, else its cwd.
///
/// Without an explicit `repo`, `gh` resolves the repository from its working
/// directory, so leaving it unset would query whatever checkout the host
/// process happened to start in rather than the one the caller selected.
pub(super) fn tool_workspace_dir(ctx: &ToolContext) -> Option<String> {
    ctx.workspace_root
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned())
        .or_else(|| ctx.cwd.clone())
}

/// Bind `request` to the caller's selected workspace, when it has one.
pub(super) fn in_tool_workspace(mut request: ExecRequest, ctx: &ToolContext) -> ExecRequest {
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

pub(super) fn gh_schema(name: &str, description: &str, parameters: Vec<ToolParam>) -> ToolSchema {
    ToolSchema {
        name: name.to_string(),
        description: description.to_string(),
        parameters,
        builtin: true,
        additional_properties: None,
    }
}

/// Declares one `gh` tool. `execution_kind` is required: every tool states
/// whether it only reads (`ReadOnly`) or may change something (`Mutating`), so
/// a new tool cannot inherit the fail-closed default by omission.
macro_rules! gh_tool {
    (
        $vis:vis struct $name:ident;
        name: $tool_name:expr;
        description: $description:expr;
        parameters: [$($param:expr),* $(,)?];
        execution_kind: $kind:ident;
        request: |$request_ctx:ident, $request_input:ident| $request:block
        response: |$response_ctx:ident, $response_input:ident, $result:ident| $response:block
    ) => {
        $vis struct $name;

        impl $name {
            /// The `gh` request this tool executes for `input` under `ctx`.
            pub(crate) fn exec_request(
                &self,
                ctx: &crate::ToolContext,
                input: &serde_json::Value,
            ) -> Result<orbit_exec::ExecRequest, orbit_common::OrbitError> {
                let $request_ctx = ctx;
                let $request_input = input;
                $request
            }
        }

        impl crate::Tool for $name {
            fn schema(&self) -> orbit_types::tool::ToolSchema {
                crate::builtin::github::gh_schema($tool_name, $description, vec![$($param),*])
            }

            fn execution_kind(&self) -> crate::ToolExecutionKind {
                crate::ToolExecutionKind::$kind
            }

            fn execute(
                &self,
                ctx: &crate::ToolContext,
                input: serde_json::Value,
            ) -> Result<serde_json::Value, orbit_common::OrbitError> {
                let req = self.exec_request(ctx, &input)?;
                let exec_result = crate::github_quota::run_gh_request(
                    &ctx.env, crate::builtin::github::quota_caller(ctx),
                    &req,
                )?;
                let $response_ctx = ctx;
                let $response_input = &input;
                let $result = &exec_result;
                $response
            }
        }
    };
    (
        $vis:vis struct $name:ident;
        name: $tool_name:expr;
        description: $description:expr;
        parameters: [$($param:expr),* $(,)?];
        execution_kind: $kind:ident;
        execute: |$execute_ctx:ident, $execute_input:ident| $execute:block
    ) => {
        $vis struct $name;

        impl crate::Tool for $name {
            fn schema(&self) -> orbit_types::tool::ToolSchema {
                crate::builtin::github::gh_schema($tool_name, $description, vec![$($param),*])
            }

            fn execution_kind(&self) -> crate::ToolExecutionKind {
                crate::ToolExecutionKind::$kind
            }

            fn execute(
                &self,
                ctx: &crate::ToolContext,
                input: serde_json::Value,
            ) -> Result<serde_json::Value, orbit_common::OrbitError> {
                let $execute_ctx = ctx;
                let $execute_input = input;
                $execute
            }
        }
    };
}

pub(super) use gh_tool;

/// The read-only GitHub discovery surface.
///
/// These tools are the only sanctioned way for a task body to enumerate CI,
/// pull-request and tag state: `gh` runs here, as a child of whichever process
/// executes the tool, and its output is redacted and bounded on the way back
/// out. A body that shells out to `gh` itself gets none of that.
///
/// Nothing that mutates GitHub is registered: the PR pipeline drives those
/// operations directly from `orbit-engine`.
pub fn register(registry: &mut ToolRegistry) {
    registry.register(auth::GithubAuthStatusTool);
    registry.register(pr_list::GithubPrListTool);
    registry.register(pr_state::GithubPrStateTool);
    registry.register(pr_delivery::GithubPrDeliveryTool);
    registry.register(ref_check::GithubRefChecksTool);
    registry.register(tag_list::GithubTagListTool);
    registry.register(run::list::GithubRunListTool);
    registry.register(run::logs::GithubRunLogsTool);
    registry.register(run::view::GithubRunViewTool);
}

/// Extract a required numeric GitHub identifier (a workflow-run or job ID).
///
/// Numeric-only is a hardening rule, not a formatting preference: the value is
/// appended to a `gh` argv, and a leading `-` would otherwise be parsed as a
/// flag.
///
/// Leading zeros are dropped, so the value matches the number `gh` reports back:
/// the log fallbacks compare identifiers as strings, and `0123` is run `123`.
pub(super) fn require_numeric_id(input: &Value, key: &str) -> Result<String, OrbitError> {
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
pub(super) fn push_repo_flag(args: &mut Vec<String>, input: &Value) -> Result<(), OrbitError> {
    push_optional_flag(args, input, "repo", "--repo")
}

/// Append `<flag> <value>` when `key` is present, rejecting a value that would
/// be read as another `gh` flag.
pub(super) fn push_optional_flag(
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
pub(super) fn push_optional_positional(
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
pub(super) fn require_string_if_present(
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
pub(super) fn optional_attempt(input: &Value) -> Result<Option<u64>, OrbitError> {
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
pub(super) fn push_attempt_flag(args: &mut Vec<String>, input: &Value) -> Result<(), OrbitError> {
    if let Some(attempt) = optional_attempt(input)? {
        args.push("--attempt".to_string());
        args.push(attempt.to_string());
    }
    Ok(())
}

/// A run URL without the trailing `/attempts/<n>` GitHub adds for one attempt.
pub(super) fn without_attempt_suffix(url: &str) -> &str {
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
pub(super) fn repository_path(input: &Value) -> Result<String, OrbitError> {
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
pub(super) fn owner_and_name(input: &Value) -> Result<(String, String), OrbitError> {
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
pub(super) fn is_repository_path(repo: &str) -> bool {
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
pub(super) fn bounded_limit(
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

/// Parse a `gh --json` payload, naming the command in the failure.
pub fn parse_gh_json(stdout: &str, label: &str) -> Result<Value, OrbitError> {
    serde_json::from_str(stdout)
        .map_err(|error| OrbitError::Execution(format!("failed to parse {label} output: {error}")))
}

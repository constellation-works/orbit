//! The status-check rollup for one pull request, read apart from `gh pr view`.
//!
//! `gh pr view --json statusCheckRollup` puts the rollup in the same GraphQL
//! document as `mergeable` and `mergeStateStatus`. `gh` expands it to
//! `commits(last: 1) { commit { statusCheckRollup { contexts(first: 100) {
//! nodes { … CheckRun { checkSuite { workflowRun { workflow { name } } } } } } } }`.
//! On a head with many check runs GitHub's executor fails that document and
//! returns "Something went wrong while executing your query" instead of a
//! complexity error. Completion was retrying that same document, so the
//! failure lasted for hours.
//!
//! This reader asks for the rollup alone, twenty contexts at a time. When
//! GitHub still returns that executor fault, or the pages stop short of the
//! head, the same checks are read from the commits' REST endpoints and mapped
//! back into the `gh pr view` rollup array. A null rollup stays null. A
//! transport failure is not replaced: the caller's transient retry and hold
//! stay in place.

use orbit_common::OrbitError;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::operations::DEFAULT_TIMEOUT_MS;
use crate::executor::automation::vcs::operations::completion_deadline::Deadline;
use crate::executor::automation::vcs::operations::process::execute_with_transient_retry;

const ROLLUP_LABEL: &str = "PR status rollup";

const ROLLUP_PAGE_LIMIT: usize = 5;

const REST_PAGE_LIMIT: usize = 10;

const TRUNCATED: &str = "private automation VCS PR status rollup was truncated";

const HEAD_MOVED: &str = "private automation VCS PR status rollup described another head";

const ROLLUP_PAGE: &str = concat!(
    "query prStatusRollup($owner:String!,$repo:String!,$pr:Int!){",
    "repository(owner:$owner,name:$repo){",
    "pullRequest(number:$pr){headRefOid ",
    "commits(last:1){nodes{commit{oid statusCheckRollup{",
    "contexts(first:20){pageInfo{hasNextPage endCursor} ",
    "nodes{__typename ",
    "... on CheckRun{databaseId name status conclusion isRequired(pullRequestNumber:$pr) ",
    "checkSuite{app{databaseId} workflowRun{workflow{name}}}} ",
    "... on StatusContext{context state}}}}}}}}}}",
);

const ROLLUP_PAGE_AFTER: &str = concat!(
    "query prStatusRollup(",
    "$owner:String!,$repo:String!,$pr:Int!,$cursor:String!){",
    "repository(owner:$owner,name:$repo){",
    "pullRequest(number:$pr){headRefOid ",
    "commits(last:1){nodes{commit{oid statusCheckRollup{",
    "contexts(first:20,after:$cursor){",
    "pageInfo{hasNextPage endCursor} nodes{__typename ",
    "... on CheckRun{databaseId name status conclusion isRequired(pullRequestNumber:$pr) ",
    "checkSuite{app{databaseId} workflowRun{workflow{name}}}} ",
    "... on StatusContext{context state}}}}}}}}}}",
);

enum GraphqlRollup {
    Ready(Value),
    /// The answer was not a GraphQL envelope. The view's missing rollup stands.
    Unreadable,
    /// `reason` is a static label for the log. The REST read replaces it.
    Replace {
        reason: &'static str,
        head_moved: bool,
    },
}

struct RollupPage {
    contexts: Vec<Value>,
    has_next_page: bool,
    cursor: Option<String>,
    /// The provider reported `statusCheckRollup: null`, not an empty page.
    null_rollup: bool,
}

enum RollupPageError {
    HeadMoved,
    Other(OrbitError),
}

impl From<OrbitError> for RollupPageError {
    fn from(error: OrbitError) -> Self {
        Self::Other(error)
    }
}

/// Fill `statusCheckRollup` when the view did not carry one.
///
/// A view that already has the field, including an explicit null, is left
/// alone. A head that is not a commit id cannot be read safely, so the field
/// stays absent. A stand-in that answers the rollup query with the view
/// document again is not a GraphQL envelope; the field stays absent rather
/// than failing the status read. When `allow_rest` is false and GraphQL
/// cannot answer without falling back to REST, the field stays absent and the
/// returned label says why (`"head_moved"` when the rollup commit disagreed
/// with `headRefOid`).
pub(super) fn attach_status_check_rollup(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    workspace: &Path,
    pr_number: &str,
    pull_request: &mut Value,
    allow_rest: bool,
) -> Result<Option<&'static str>, OrbitError> {
    if !pull_request.is_object() || pull_request.get("statusCheckRollup").is_some() {
        return Ok(None);
    }
    let Some(head) = commit_sha(pull_request.get("headRefOid")) else {
        return Ok(None);
    };
    let mut rollup = match graphql_rollup(process_env, input, workspace, pr_number, head)? {
        GraphqlRollup::Ready(rollup) => rollup,
        GraphqlRollup::Unreadable => return Ok(None),
        GraphqlRollup::Replace { reason, head_moved } => {
            if !allow_rest {
                tracing::debug!(
                    target: "orbit_engine::executor::automation::vcs::operations",
                    reason,
                    "deferred PR status rollup REST fallback"
                );
                return Ok(Some(if head_moved { "head_moved" } else { reason }));
            }
            tracing::warn!(
                target: "orbit_engine::executor::automation::vcs::operations",
                reason,
                "reading PR status checks through the REST API"
            );
            rest_rollup(process_env, input, workspace, head)?
        }
    };
    if allow_rest
        && pull_request["state"] == "OPEN"
        && let Some(nodes) = rollup.as_array()
        && let Some(reconciled) = orbit_tools::github_cli::reconcile_skipped_checks(
            head,
            nodes,
            |row| {
                row["isRequired"] == true
                    || input["owed_hosted_checks"].as_array().is_some_and(|owed| {
                        owed.iter().any(|owed| {
                            let name = row["name"].as_str().unwrap_or_default();
                            owed == name
                                || row["workflowName"].as_str().is_some_and(|workflow| {
                                    owed.as_str()
                                        .is_some_and(|owed| owed == format!("{workflow} / {name}"))
                                })
                        })
                    })
            },
            |request| {
                let result = run_gh(process_env, input, workspace, request.args).ok()?;
                parse_json(process_env, &result.stdout).ok()
            },
        )
    {
        rollup = Value::Array(reconciled);
    }
    // The extra identity fields belong to the provider read. Keep the existing
    // status rollup projection after any reconciliation.
    if let Some(nodes) = rollup.as_array_mut() {
        for context in nodes.iter_mut().filter_map(Value::as_object_mut) {
            context.remove("databaseId");
            context.remove("isRequired");
            context.remove("checkSuite");
        }
    }
    pull_request["statusCheckRollup"] = rollup;
    Ok(None)
}

fn graphql_rollup(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    workspace: &Path,
    pr_number: &str,
    head: &str,
) -> Result<GraphqlRollup, OrbitError> {
    let mut contexts = Vec::new();
    let mut cursor: Option<String> = None;
    for _page in 0..ROLLUP_PAGE_LIMIT {
        let args = graphql_args(pr_number, cursor.as_deref());
        let executed = run_gh(process_env, input, workspace, args);
        let body = match executed {
            Ok(result) => parse_json(process_env, &result.stdout)?,
            Err(error) if graphql_executor_fault(&error) => {
                return Ok(GraphqlRollup::Replace {
                    reason: "graphql executor fault",
                    head_moved: false,
                });
            }
            Err(error) => return Err(error),
        };
        if echoed_pull_request(&body) {
            return Ok(GraphqlRollup::Unreadable);
        }
        if graphql_body_fault(&body) {
            return Ok(GraphqlRollup::Replace {
                reason: "graphql executor fault",
                head_moved: false,
            });
        }
        let page = match parse_rollup_page(&body, head) {
            Ok(page) => page,
            Err(RollupPageError::HeadMoved) => {
                return Ok(GraphqlRollup::Replace {
                    reason: "rollup head moved",
                    head_moved: true,
                });
            }
            Err(RollupPageError::Other(error)) => return Err(error),
        };
        if page.null_rollup {
            if !contexts.is_empty() {
                return Err(unreadable("status check rollup"));
            }
            return Ok(GraphqlRollup::Ready(Value::Null));
        }
        contexts.extend(page.contexts);
        if !page.has_next_page {
            return Ok(GraphqlRollup::Ready(Value::Array(contexts)));
        }
        let Some(next) = page.cursor.filter(|value| usable_cursor(value)) else {
            return Ok(GraphqlRollup::Replace {
                reason: "truncated rollup",
                head_moved: false,
            });
        };
        cursor = Some(next);
    }
    Ok(GraphqlRollup::Replace {
        reason: "truncated rollup",
        head_moved: false,
    })
}

fn parse_rollup_page(body: &Value, head: &str) -> Result<RollupPage, RollupPageError> {
    let pull = body
        .pointer("/data/repository/pullRequest")
        .filter(|pull| pull.is_object())
        .ok_or_else(|| unreadable("pull request"))?;
    if commit_sha(pull.get("headRefOid")) != Some(head) {
        return Err(RollupPageError::HeadMoved);
    }
    let commit = pull
        .pointer("/commits/nodes/0/commit")
        .filter(|commit| commit.is_object())
        .ok_or_else(|| unreadable("head commit"))?;
    if commit_sha(commit.get("oid")) != Some(head) {
        return Err(RollupPageError::HeadMoved);
    }
    let Some(rollup) = commit.get("statusCheckRollup") else {
        return Err(unreadable("status check rollup").into());
    };
    if rollup.is_null() {
        return Ok(RollupPage {
            contexts: Vec::new(),
            has_next_page: false,
            cursor: None,
            null_rollup: true,
        });
    }
    let contexts = rollup
        .pointer("/contexts/nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| unreadable("check contexts"))?;
    let mut mapped = Vec::with_capacity(contexts.len());
    for node in contexts {
        mapped.push(map_graphql_node(node)?);
    }
    let has_next_page = rollup
        .pointer("/contexts/pageInfo/hasNextPage")
        .and_then(Value::as_bool)
        .ok_or_else(|| unreadable("rollup page information"))?;
    let cursor = rollup
        .pointer("/contexts/pageInfo/endCursor")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(RollupPage {
        contexts: mapped,
        has_next_page,
        cursor,
        null_rollup: false,
    })
}

fn map_graphql_node(node: &Value) -> Result<Value, OrbitError> {
    match node.get("__typename").and_then(Value::as_str) {
        Some("CheckRun") => {
            let app = node.pointer("/checkSuite/app").cloned();
            let mut entry = json!({
                "__typename": "CheckRun",
                "name": node.get("name").cloned().unwrap_or(Value::Null),
                "databaseId": node.get("databaseId").cloned().unwrap_or(Value::Null),
                "isRequired": node.get("isRequired").cloned().unwrap_or(Value::Null),
                "checkSuite": {"app": app},
                "status": node.get("status").cloned().unwrap_or(Value::Null),
                "conclusion": node.get("conclusion").cloned().unwrap_or(Value::Null),
            });
            if let Some(workflow) = node
                .pointer("/checkSuite/workflowRun/workflow/name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
            {
                entry["workflowName"] = json!(workflow);
            }
            Ok(entry)
        }
        Some("StatusContext") => Ok(json!({
            "__typename": "StatusContext",
            "context": node.get("context").cloned().unwrap_or(Value::Null),
            "state": node.get("state").cloned().unwrap_or(Value::Null),
        })),
        _ => Err(unreadable("check context")),
    }
}

fn rest_rollup(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    workspace: &Path,
    head: &str,
) -> Result<Value, OrbitError> {
    let workflows = workflow_names(process_env, input, workspace, head);
    let runs = paged_objects(
        process_env,
        input,
        workspace,
        |page| {
            format!(
                "repos/{{owner}}/{{repo}}/commits/{head}/check-runs?per_page=100&page={page}&filter=latest"
            )
        },
        "check_runs",
        &|body| confirm_check_runs(body, head),
    )?;
    let statuses = paged_objects(
        process_env,
        input,
        workspace,
        |page| format!("repos/{{owner}}/{{repo}}/commits/{head}/status?per_page=100&page={page}"),
        "statuses",
        &|body| confirm_status_page(body, head),
    )?;
    let mut rollup = Vec::with_capacity(runs.len() + statuses.len());
    for run in &runs {
        rollup.push(map_check_run(run, &workflows)?);
    }
    for status in &statuses {
        rollup.push(map_status_context(status)?);
    }
    Ok(Value::Array(rollup))
}

fn workflow_names(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    workspace: &Path,
    head: &str,
) -> HashMap<u64, String> {
    match paged_objects(
        process_env,
        input,
        workspace,
        |page| {
            format!(
                "repos/{{owner}}/{{repo}}/actions/runs?head_sha={head}&per_page=100&page={page}"
            )
        },
        "workflow_runs",
        &|_| Ok(()),
    ) {
        Ok(runs) => runs
            .iter()
            .filter_map(|run| {
                let name = run.get("name")?.as_str()?.trim();
                if name.is_empty() {
                    return None;
                }
                let reported = run.get("head_sha").and_then(Value::as_str);
                if reported.is_some_and(|reported| reported != head) {
                    return None;
                }
                Some((run.get("check_suite_id")?.as_u64()?, name.to_string()))
            })
            .collect(),
        Err(error) => {
            tracing::warn!(
                target: "orbit_engine::executor::automation::vcs::operations",
                %error,
                "PR status rollup omitted workflow names"
            );
            HashMap::new()
        }
    }
}

fn confirm_check_runs(body: &Value, head: &str) -> Result<(), OrbitError> {
    let runs = body
        .get("check_runs")
        .and_then(Value::as_array)
        .ok_or_else(|| unreadable("check runs"))?;
    for run in runs {
        if let Some(reported) = run.get("head_sha").and_then(Value::as_str)
            && reported != head
        {
            return Err(head_moved());
        }
    }
    Ok(())
}

fn confirm_status_page(body: &Value, head: &str) -> Result<(), OrbitError> {
    match body.get("sha").and_then(Value::as_str) {
        Some(reported) if reported == head => Ok(()),
        Some(_) => Err(head_moved()),
        None => Err(unreadable("status sha")),
    }
}

fn map_check_run(run: &Value, workflows: &HashMap<u64, String>) -> Result<Value, OrbitError> {
    let name = run
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| unreadable("check run name"))?;
    let app = run.pointer("/app/id").cloned();
    let mut entry = json!({
        "__typename": "CheckRun",
        "name": name,
        "databaseId": run.get("id").cloned().unwrap_or(Value::Null),
        "checkSuite": {"app": {"databaseId": app}},
        "status": uppercase_token(run.get("status"), "check run status")?,
        "conclusion": uppercase_token(run.get("conclusion"), "check run conclusion")?,
    });
    if let Some(workflow) = run
        .pointer("/check_suite/id")
        .and_then(Value::as_u64)
        .and_then(|id| workflows.get(&id))
    {
        entry["workflowName"] = json!(workflow);
    }
    Ok(entry)
}

fn map_status_context(status: &Value) -> Result<Value, OrbitError> {
    let context = status
        .get("context")
        .and_then(Value::as_str)
        .filter(|context| !context.is_empty())
        .ok_or_else(|| unreadable("status context"))?;
    Ok(json!({
        "__typename": "StatusContext",
        "context": context,
        "state": uppercase_token(status.get("state"), "status state")?,
    }))
}

fn uppercase_token(value: Option<&Value>, what: &str) -> Result<Value, OrbitError> {
    match value {
        None | Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(token)) => Ok(Value::String(token.to_ascii_uppercase())),
        Some(_) => Err(unreadable(what)),
    }
}

fn paged_objects(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    workspace: &Path,
    endpoint: impl Fn(usize) -> String,
    key: &str,
    confirm: &dyn Fn(&Value) -> Result<(), OrbitError>,
) -> Result<Vec<Value>, OrbitError> {
    let mut collected = Vec::new();
    for page in 1..=REST_PAGE_LIMIT {
        let body = get_json(process_env, input, workspace, &endpoint(page))?;
        confirm(&body)?;
        let list = body
            .get(key)
            .and_then(Value::as_array)
            .ok_or_else(|| unreadable(key))?;
        let total = body
            .get("total_count")
            .and_then(Value::as_u64)
            .ok_or_else(|| unreadable("total_count"))?;
        if list.is_empty() {
            if u64::try_from(collected.len()).ok() != Some(total) {
                return Err(truncated());
            }
            return Ok(collected);
        }
        collected.extend(list.iter().cloned());
        let len = u64::try_from(collected.len()).map_err(|_| truncated())?;
        if len >= total {
            if len != total {
                return Err(unreadable("total_count"));
            }
            return Ok(collected);
        }
        if page == REST_PAGE_LIMIT {
            break;
        }
    }
    Err(truncated())
}

fn get_json(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    workspace: &Path,
    endpoint: &str,
) -> Result<Value, OrbitError> {
    let result = run_gh(
        process_env,
        input,
        workspace,
        vec!["api".to_string(), endpoint.to_string()],
    )?;
    parse_json(process_env, &result.stdout)
}

fn graphql_args(pr_number: &str, cursor: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "api".to_string(),
        "graphql".to_string(),
        "-F".to_string(),
        "owner={owner}".to_string(),
        "-F".to_string(),
        "repo={repo}".to_string(),
        "-F".to_string(),
        format!("pr={pr_number}"),
        "-f".to_string(),
    ];
    match cursor {
        Some(cursor) => {
            args.push(format!("query={ROLLUP_PAGE_AFTER}"));
            args.push("-f".to_string());
            args.push(format!("cursor={cursor}"));
        }
        None => args.push(format!("query={ROLLUP_PAGE}")),
    }
    args
}

fn run_gh(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    workspace: &Path,
    args: Vec<String>,
) -> Result<orbit_exec::ExecutionResult, OrbitError> {
    if input.get("deadline_ms").is_some() {
        Deadline::from_input(input)?.execute(process_env, "gh", args, workspace, ROLLUP_LABEL)
    } else {
        execute_with_transient_retry(
            process_env,
            "gh",
            &args,
            Some(workspace),
            DEFAULT_TIMEOUT_MS,
            ROLLUP_LABEL,
        )
    }
}

fn parse_json(process_env: &dyn VcsEnvironment, stdout: &str) -> Result<Value, OrbitError> {
    process_env.decode_forge_response(stdout).map_err(|error| {
        OrbitError::Execution(format!(
            "private automation VCS PR status rollup returned invalid JSON: {error}"
        ))
    })
}

fn echoed_pull_request(body: &Value) -> bool {
    body.get("data").is_none() && body.get("errors").is_none() && body.get("number").is_some()
}

fn graphql_body_fault(body: &Value) -> bool {
    body.get("errors")
        .and_then(Value::as_array)
        .is_some_and(|errors| {
            errors
                .iter()
                .any(|error| graphql_executor_fault_text(&error.to_string()))
        })
}

fn graphql_executor_fault(error: &OrbitError) -> bool {
    graphql_executor_fault_text(&error.to_string())
}

fn graphql_executor_fault_text(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("something went wrong while executing your query")
        && (text.contains("graphql")
            || (text.contains("please include") && text.contains("when reporting this issue")))
}

fn usable_cursor(cursor: &str) -> bool {
    !cursor.is_empty() && cursor.bytes().all(|byte| byte.is_ascii_graphic())
}

fn commit_sha(value: Option<&Value>) -> Option<&str> {
    let sha = value.and_then(Value::as_str)?;
    let bytes = sha.as_bytes();
    if matches!(bytes.len(), 40 | 64) && bytes.iter().all(|byte| byte.is_ascii_hexdigit()) {
        Some(sha)
    } else {
        None
    }
}

fn unreadable(what: &str) -> OrbitError {
    OrbitError::Execution(format!(
        "private automation VCS PR status rollup omitted {what}"
    ))
}

fn truncated() -> OrbitError {
    OrbitError::Execution(TRUNCATED.to_string())
}

fn head_moved() -> OrbitError {
    OrbitError::Execution(HEAD_MOVED.to_string())
}

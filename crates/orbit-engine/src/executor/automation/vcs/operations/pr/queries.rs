use orbit_common::OrbitError;
use serde_json::{Value, json};
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::context::retry_wait::fixed_wait;
use crate::executor::automation::vcs::operations::completion_deadline::Deadline;
use crate::executor::automation::vcs::operations::input::{optional_string, required_string};
use crate::executor::automation::vcs::operations::prerequisite::encoded;
use crate::executor::automation::vcs::operations::process::{
    execute_with_transient_retry, execute_with_transient_retry_accepting,
};
use crate::executor::automation::vcs::operations::{
    DEFAULT_TIMEOUT_MS, GITHUB_TRANSIENT_ATTEMPTS, GITHUB_TRANSIENT_RETRY_DELAY,
};

/// Maximum number of open pull requests one `pr.list_open` call requests.
/// When the provider returns this many entries, additional open pull requests
/// may exist beyond the cap and earlier task delivery PRs can be omitted.
pub(in crate::executor::automation::vcs) const PR_LIST_OPEN_LIMIT: usize = 500;

/// Identity and merge-state fields `gh pr view` can answer without the rollup.
///
/// `statusCheckRollup` is not in this list. Asking for it makes `gh` send one
/// GraphQL document that also selects `mergeable` and `mergeStateStatus`, and
/// expands the rollup through `checkSuite.workflowRun`. On a head with many
/// check runs GitHub fails that document with "Something went wrong while
/// executing your query". [`super::status_rollup`] reads the checks afterwards.
const PR_STATUS_VIEW_FIELDS: &str = concat!(
    "number,state,isDraft,mergedAt,mergeable,mergeStateStatus,",
    "reviewDecision,headRefName,headRefOid,baseRefName,",
    "mergeCommit,url,autoMergeRequest,body",
);

const PR_BASE_REF_TIP_QUERY: &str = concat!(
    "query prBaseRefTip($owner:String!,$repo:String!,$pr:Int!){",
    "repository(owner:$owner,name:$repo){",
    "pullRequest(number:$pr){",
    "url number state headRefName headRefOid baseRefName baseRef{target{oid}}",
    "}}}",
);

const PR_WAIT_VIEW_FIELDS: &str =
    "number,state,headRefName,headRefOid,baseRefName,url,autoMergeRequest,mergedAt";

/// The pull requests on one head branch in `state`.
pub(in crate::executor::automation::vcs::operations) fn pr_list(
    process_env: &dyn VcsEnvironment,
    input: &Value,
) -> Result<Value, OrbitError> {
    let head = required_string(input, "head")?;
    let state = optional_string(input, "state").unwrap_or("open");
    list_pull_requests(
        process_env,
        input,
        &[
            "--state",
            state,
            "--head",
            head,
            "--json",
            "number,title,headRefName,baseRefName,author",
        ],
    )
}

/// Up to [`PR_LIST_OPEN_LIMIT`] open pull requests with their bodies, for
/// best-effort discovery of a run's tasks' earlier delivery pull requests.
///
/// Returns `limit` and `limit_reached` alongside `pull_requests`. When
/// `limit_reached` is true, the repository may have more open pull requests
/// than were returned, so callers cannot treat the listing as complete.
pub(in crate::executor::automation::vcs::operations) fn pr_list_open(
    process_env: &dyn VcsEnvironment,
    input: &Value,
) -> Result<Value, OrbitError> {
    let limit = PR_LIST_OPEN_LIMIT.to_string();
    let mut response = list_pull_requests(
        process_env,
        input,
        &[
            "--state",
            "open",
            "--limit",
            &limit,
            "--json",
            "number,title,headRefName,author,body",
        ],
    )?;
    let returned = response
        .get("pull_requests")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    response["limit"] = json!(PR_LIST_OPEN_LIMIT);
    response["limit_reached"] = json!(returned >= PR_LIST_OPEN_LIMIT);
    Ok(response)
}

fn list_pull_requests(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    filters: &[&str],
) -> Result<Value, OrbitError> {
    let workspace_path = required_string(input, "workspace_path")?;
    let args = ["pr", "list"]
        .iter()
        .chain(filters)
        .map(|arg| (*arg).to_string())
        .collect::<Vec<_>>();
    let result = execute_with_transient_retry(
        process_env,
        "gh",
        &args,
        Some(Path::new(workspace_path)),
        DEFAULT_TIMEOUT_MS,
        "PR list",
    )?;
    let pull_requests: Value =
        process_env
            .decode_forge_response(&result.stdout)
            .map_err(|error| {
                OrbitError::Execution(format!(
                    "private automation VCS PR list returned invalid JSON: {error}"
                ))
            })?;
    if !pull_requests.is_array() {
        return Err(OrbitError::Execution(
            "private automation VCS PR list did not return an array".to_string(),
        ));
    }
    Ok(json!({ "pull_requests": pull_requests }))
}

pub(in crate::executor::automation::vcs::operations) fn pr_view(
    process_env: &dyn VcsEnvironment,
    input: &Value,
) -> Result<Value, OrbitError> {
    let (selector, _) = pr_selector(input)?;
    let workspace_path = required_string(input, "workspace_path")?;
    let args = vec![
        "pr".to_string(),
        "view".to_string(),
        selector.to_string(),
        "--json".to_string(),
        "number,title,body,isDraft,headRefName,baseRefName,files,commits,url".to_string(),
    ];
    let result = execute_with_transient_retry(
        process_env,
        "gh",
        &args,
        Some(Path::new(workspace_path)),
        DEFAULT_TIMEOUT_MS,
        "PR view",
    )?;
    let pull_request: Value =
        process_env
            .decode_forge_response(&result.stdout)
            .map_err(|error| {
                OrbitError::Execution(format!(
                    "private automation VCS PR view returned invalid JSON: {error}"
                ))
            })?;
    Ok(json!({ "pull_request": pull_request }))
}

/// Read the repository merge methods and the target branch's linear-history
/// rules from classic protection and active rulesets. Completion resolves a method from this live
/// state before asking GitHub to merge; it never mutates repository settings.
pub(in crate::executor::automation::vcs::operations) fn pr_merge_capabilities(
    process_env: &dyn VcsEnvironment,
    input: &Value,
) -> Result<Value, OrbitError> {
    let (_, pr_number) = pr_selector(input)?;
    let workspace_path = required_string(input, "workspace_path")?;

    let repository = execute_with_transient_retry(
        process_env,
        "gh",
        &[
            "repo".to_string(),
            "view".to_string(),
            "--json".to_string(),
            "nameWithOwner".to_string(),
        ],
        Some(Path::new(workspace_path)),
        DEFAULT_TIMEOUT_MS,
        "repository identity",
    )?;
    let repository: Value = process_env
        .decode_forge_response(&repository.stdout)
        .map_err(|error| {
            OrbitError::Execution(format!(
                "private automation VCS repository identity returned invalid JSON: {error}"
            ))
        })?;
    let name_with_owner = repository
        .get("nameWithOwner")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            OrbitError::Execution(
                "private automation VCS repository identity omitted nameWithOwner".to_string(),
            )
        })?;
    let (owner, name) = name_with_owner.split_once('/').ok_or_else(|| {
        OrbitError::Execution(format!(
            "private automation VCS repository identity '{name_with_owner}' is not owner/name"
        ))
    })?;

    let query = "query($owner:String!,$name:String!,$number:Int!){repository(owner:$owner,name:$name){autoMergeAllowed mergeCommitAllowed rebaseMergeAllowed squashMergeAllowed pullRequest(number:$number){baseRefName baseRef{branchProtectionRule{requiresLinearHistory}}}}}";
    let response = execute_with_transient_retry(
        process_env,
        "gh",
        &[
            "api".to_string(),
            "graphql".to_string(),
            "-f".to_string(),
            format!("query={query}"),
            "-F".to_string(),
            format!("owner={owner}"),
            "-F".to_string(),
            format!("name={name}"),
            "-F".to_string(),
            format!("number={pr_number}"),
        ],
        Some(Path::new(workspace_path)),
        DEFAULT_TIMEOUT_MS,
        "merge capabilities",
    )?;
    let response: Value = process_env
        .decode_forge_response(&response.stdout)
        .map_err(|error| {
            OrbitError::Execution(format!(
                "private automation VCS merge capabilities returned invalid JSON: {error}"
            ))
        })?;
    normalize_merge_capabilities(
        &response,
        name_with_owner,
        process_env,
        Path::new(workspace_path),
    )
}

fn normalize_merge_capabilities(
    response: &Value,
    name_with_owner: &str,
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
) -> Result<Value, OrbitError> {
    let repository = response
        .pointer("/data/repository")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            OrbitError::Execution(
                "private automation VCS merge capabilities omitted data.repository".to_string(),
            )
        })?;
    let pull_request = repository
        .get("pullRequest")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            OrbitError::Execution(
                "private automation VCS merge capabilities could not resolve the pull request"
                    .to_string(),
            )
        })?;
    let required_bool = |key: &str| {
        repository.get(key).and_then(Value::as_bool).ok_or_else(|| {
            OrbitError::Execution(format!(
                "private automation VCS merge capabilities omitted boolean {key}"
            ))
        })
    };
    let base_branch = pull_request
        .get("baseRefName")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            OrbitError::Execution(
                "private automation VCS merge capabilities omitted the PR base branch".to_string(),
            )
        })?;
    let base_ref = pull_request.get("baseRef").ok_or_else(|| {
        OrbitError::Execution(
            "private automation VCS merge capabilities omitted PR baseRef policy data".to_string(),
        )
    })?;
    if base_ref.is_null() {
        return Err(OrbitError::Execution(
            "private automation VCS merge capabilities could not resolve the PR base ref"
                .to_string(),
        ));
    }
    let branch_protection_rule = base_ref.get("branchProtectionRule").ok_or_else(|| {
        OrbitError::Execution(
            "private automation VCS merge capabilities omitted branchProtectionRule policy data"
                .to_string(),
        )
    })?;
    let mut requires_linear_history = if branch_protection_rule.is_null() {
        false
    } else {
        branch_protection_rule
            .get("requiresLinearHistory")
            .and_then(Value::as_bool)
            .ok_or_else(|| {
                OrbitError::Execution(
                    "private automation VCS merge capabilities omitted boolean \
                     requiresLinearHistory"
                        .to_string(),
                )
            })?
    };

    if !requires_linear_history {
        let rules = branch_rules(process_env, workspace, base_branch, None)?;
        let rules = rules
            .as_array()
            .filter(|rows| rows.len() < 100)
            .ok_or_else(|| OrbitError::Execution("invalid or truncated PR branch rules".into()))?;
        for rule in rules {
            let kind = rule["type"]
                .as_str()
                .filter(|kind| !kind.is_empty())
                .ok_or_else(|| OrbitError::Execution("PR branch rule omitted type".into()))?;
            requires_linear_history |= kind == "required_linear_history";
        }
    }
    Ok(json!({
        "repository": {
            "name_with_owner": name_with_owner,
            "base_branch": base_branch,
            "allow_squash_merge": required_bool("squashMergeAllowed")?,
            "allow_rebase_merge": required_bool("rebaseMergeAllowed")?,
            "allow_merge_commit": required_bool("mergeCommitAllowed")?,
            "allow_auto_merge": required_bool("autoMergeAllowed")?,
            "requires_linear_history": requires_linear_history,
        }
    }))
}

/// Read the merge-relevant state of a PR.
///
/// Separate from [`pr_view`], whose field set is fixed to the review-body
/// concerns its callers need. Completion asks a different question — is this PR
/// actually merged, and if not, what is holding it — so it selects the merge
/// state fields instead of widening a shared projection.
pub(in crate::executor::automation::vcs::operations) fn pr_status(
    process_env: &dyn VcsEnvironment,
    input: &Value,
) -> Result<Value, OrbitError> {
    let (selector, pr_number) = pr_selector(input)?;
    let workspace_path = required_string(input, "workspace_path")?;
    let identity_only = input["identity_only"] == true;
    let no_rest_rollup = input["no_rest_rollup"] == true;
    let (fields, label) = if identity_only {
        (PR_WAIT_VIEW_FIELDS, "PR check-wait identity")
    } else {
        (PR_STATUS_VIEW_FIELDS, "PR status")
    };
    let args = vec![
        "pr".to_string(),
        "view".to_string(),
        selector.to_string(),
        "--json".to_string(),
        fields.to_string(),
    ];
    let result = if input.get("deadline_ms").is_some() {
        Deadline::from_input(input)?.execute(
            process_env,
            "gh",
            args,
            Path::new(workspace_path),
            label,
        )?
    } else {
        execute_with_transient_retry(
            process_env,
            "gh",
            &args,
            Some(Path::new(workspace_path)),
            DEFAULT_TIMEOUT_MS,
            label,
        )?
    };
    let pull_request: Value =
        process_env
            .decode_forge_response(&result.stdout)
            .map_err(|error| {
                OrbitError::Execution(format!(
                    "private automation VCS PR status returned invalid JSON: {error}"
                ))
            })?;
    let mut response = json!({ "pull_request": pull_request });
    if !identity_only
        && input["include_base_tip"] == true
        && response["pull_request"].is_object()
        && response["pull_request"].get("baseRef").is_none()
    {
        attach_live_base_ref_tip(
            process_env,
            input,
            Path::new(workspace_path),
            pr_number,
            &mut response["pull_request"],
        )?;
    }
    if !identity_only
        && let Some(reason) = super::status_rollup::attach_status_check_rollup(
            process_env,
            input,
            Path::new(workspace_path),
            pr_number,
            &mut response["pull_request"],
            !no_rest_rollup,
        )?
    {
        response["rollup_deferred"] = json!(reason);
    }
    Ok(response)
}

fn attach_live_base_ref_tip(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    workspace: &Path,
    pr_number: &str,
    pull_request: &mut Value,
) -> Result<(), OrbitError> {
    let (owner_arg, repo_arg) = match optional_string(input, "repository") {
        Some(slug) => {
            let (owner, name) = slug.split_once('/').ok_or_else(|| {
                OrbitError::InvalidInput(format!(
                    "invalid repository slug '{slug}'; expected owner/name"
                ))
            })?;
            if owner.is_empty()
                || name.is_empty()
                || name.contains('/')
                || owner.bytes().any(|b| b.is_ascii_whitespace())
                || name.bytes().any(|b| b.is_ascii_whitespace())
            {
                return Err(OrbitError::InvalidInput(format!(
                    "invalid repository slug '{slug}'; expected owner/name"
                )));
            }
            (format!("owner={owner}"), format!("repo={name}"))
        }
        None => ("owner={owner}".to_string(), "repo={repo}".to_string()),
    };
    let args = vec![
        "api".to_string(),
        "graphql".to_string(),
        "-F".to_string(),
        owner_arg,
        "-F".to_string(),
        repo_arg,
        "-F".to_string(),
        format!("pr={pr_number}"),
        "-f".to_string(),
        format!("query={PR_BASE_REF_TIP_QUERY}"),
    ];
    let deadline = input_deadline(input)?;
    let answer = execute_gh_json(process_env, workspace, &args, deadline, "PR base ref tip")?;
    if answer.get("errors").is_some() {
        return Err(OrbitError::Execution(
            "private automation VCS PR base ref tip returned GraphQL errors".to_string(),
        ));
    }
    let gql_pr = answer
        .pointer("/data/repository/pullRequest")
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            OrbitError::Execution(
                "private automation VCS PR base ref tip omitted pullRequest".to_string(),
            )
        })?;
    let str_eq = |key: &str| {
        let a = gql_pr.get(key).and_then(Value::as_str);
        let b = pull_request.get(key).and_then(Value::as_str);
        a.is_some() && a == b
    };
    let num_eq = gql_pr.get("number").and_then(Value::as_u64).is_some()
        && gql_pr.get("number").and_then(Value::as_u64)
            == pull_request.get("number").and_then(Value::as_u64);
    if !num_eq
        || !str_eq("url")
        || !str_eq("state")
        || !str_eq("headRefName")
        || !str_eq("headRefOid")
        || !str_eq("baseRefName")
    {
        return Err(OrbitError::Execution(
            "private automation VCS PR live base ref tip disagreed with PR status identity"
                .to_string(),
        ));
    }
    if let Some(base_ref) = gql_pr.get("baseRef") {
        pull_request["baseRef"] = base_ref.clone();
    }
    Ok(())
}

/// Which checks on a PR's head commit branch protection requires.
///
/// `gh pr view --json statusCheckRollup` does not say, so this asks the
/// GraphQL API for each rollup context's `isRequired` against the PR, with a
/// check run's own and its app's identity. It also lists every failed check
/// run and its suite identity on that commit, superseded runs included, so a
/// skipped or neutral rerun is told apart from a check that never failed.
/// When `include_policy` is true, it also reads the base branch's classic
/// `branchProtectionRule.requiredStatusChecks`, its REST classic protection
/// (`classic_protection`, `{"absent": true}` on GitHub's 404) and active
/// repository or organization branch rulesets so callers can verify the head
/// rollup covers every configured check. The answer carries the head commit it describes;
/// the reader in `pr/answer/` refuses one that is truncated or
/// names another head.
pub(in crate::executor::automation::vcs::operations) fn pr_required_checks(
    process_env: &dyn VcsEnvironment,
    input: &Value,
) -> Result<Value, OrbitError> {
    // Landing reads rules and classic protection without a second GraphQL
    // rollup. A policy-only GraphQL query would consume a scripted rollup
    // fault and can be answered by a document that has no head commit.
    if input["policy_rest_only"] == true {
        let workspace_path = required_string(input, "workspace_path")?;
        let base_branch = required_string(input, "base_branch")?;
        let deadline = input_deadline(input)?;
        return branch_check_policy(
            process_env,
            Path::new(workspace_path),
            base_branch,
            deadline,
        );
    }
    let (_, number) = pr_selector(input)?;
    let workspace_path = required_string(input, "workspace_path")?;
    let include_base = input["include_base"] == true;
    let include_policy = input["include_policy"] == true;
    // Every variant reports the base branch and its tip with the head, so a
    // merge can confirm both are unchanged since this evidence was read.
    let base = match (include_base, include_policy) {
        (false, false) => " baseRefName baseRef{target{oid}}",
        (true, false) => {
            " baseRefName baseRef{target{... on Commit{oid statusCheckRollup{contexts(first:100){\
             pageInfo{hasNextPage} nodes{__typename ... on CheckRun{name status conclusion \
             checkSuite{workflowRun{workflow{name}}}} ... on StatusContext{context state}}}}}}}"
        }
        (false, true) => {
            " baseRefName baseRef{branchProtectionRule{requiredStatusChecks{\
             context app{databaseId}}} target{oid}}"
        }
        (true, true) => {
            " baseRefName baseRef{branchProtectionRule{requiredStatusChecks{\
             context app{databaseId}}} target{... on Commit{oid statusCheckRollup{\
             contexts(first:100){pageInfo{hasNextPage} nodes{__typename ... on CheckRun{name \
             status conclusion checkSuite{workflowRun{workflow{name}}}} \
             ... on StatusContext{context state}}}}}}}"
        }
    };
    let query = "query($owner:String!,$repo:String!,$pr:Int!){repository(owner:$owner,name:$repo){\
        pullRequest(number:$pr){headRefOidBASE_FIELDS commits(last:1){nodes{commit{oid \
        statusCheckRollup{contexts(first:100){pageInfo{hasNextPage} nodes{__typename \
        ... on CheckRun{databaseId name status conclusion isRequired(pullRequestNumber:$pr) \
        checkSuite{app{databaseId} \
        workflowRun{databaseId workflow{databaseId name}}}} \
        ... on StatusContext{context state isRequired(pullRequestNumber:$pr)}}}} \
        checkSuites(first:100){pageInfo{hasNextPage} nodes{app{databaseId} \
        workflowRun{workflow{databaseId name}} checkRuns(first:100,filterBy:{\
        checkType:ALL,status:COMPLETED,conclusions:[FAILURE,CANCELLED,TIMED_OUT,ACTION_REQUIRED,\
        STARTUP_FAILURE,STALE]}){pageInfo{hasNextPage} nodes{name}}}}}}}}}}";
    let query = query.replace("BASE_FIELDS", base);
    let args = vec![
        "api".to_string(),
        "graphql".to_string(),
        "-F".to_string(),
        "owner={owner}".to_string(),
        "-F".to_string(),
        "repo={repo}".to_string(),
        "-F".to_string(),
        format!("pr={number}"),
        "-f".to_string(),
        format!("query={query}"),
    ];
    let deadline = input_deadline(input)?;
    let answer = execute_gh_json(
        process_env,
        Path::new(workspace_path),
        &args,
        deadline,
        "PR required checks",
    )?;
    if include_policy && answer.get("errors").is_some() {
        return Err(OrbitError::Execution(
            "private automation VCS PR required checks returned GraphQL errors".to_string(),
        ));
    }
    let pull_request = answer.pointer("/data/repository/pullRequest").cloned();
    if !include_policy {
        return Ok(json!({ "pull_request": pull_request }));
    }
    let mut result = json!({ "pull_request": pull_request });
    if let Some(pr) = result.get("pull_request").filter(|value| value.is_object())
        && let Some(base_branch) = pr
            .get("baseRefName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|branch| !branch.is_empty())
        && pr.get("baseRef").is_some_and(Value::is_object)
    {
        let policy = branch_check_policy(
            process_env,
            Path::new(workspace_path),
            base_branch,
            deadline,
        )?;
        result["effective_rules"] = policy["effective_rules"].clone();
        result["classic_protection"] = policy["classic_protection"].clone();
    }
    Ok(result)
}

fn input_deadline(input: &Value) -> Result<Option<Deadline>, OrbitError> {
    if input.get("deadline_ms").is_some() {
        Ok(Some(Deadline::from_input(input)?))
    } else {
        Ok(None)
    }
}

/// Rulesets plus classic protection for `base_branch`.
///
/// GitHub's 404 answer to the protection read is an empty classic source
/// (`absent`); the status is read from the answer, never searched for in
/// its text. Any other protection or rules failure is returned so landing
/// refuses.
fn branch_check_policy(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    base_branch: &str,
    deadline: Option<Deadline>,
) -> Result<Value, OrbitError> {
    let rules = branch_rules(process_env, workspace, base_branch, deadline)?;
    let protection = classic_protection(process_env, workspace, base_branch, deadline)?;
    Ok(json!({
        "effective_rules": rules,
        "classic_protection": protection,
    }))
}

/// The classic protection document for `base_branch`, or `{"absent": true}`
/// when GitHub answers the read with 404.
fn classic_protection(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    base_branch: &str,
    deadline: Option<Deadline>,
) -> Result<Value, OrbitError> {
    const LABEL: &str = "PR branch protection";
    let encoded_base = encoded(base_branch);
    let args = vec![
        "api".to_string(),
        format!("repos/{{owner}}/{{repo}}/branches/{encoded_base}/protection"),
    ];
    let absent = orbit_tools::github_cli::classic_protection_absent;
    let result = match deadline {
        Some(deadline) => {
            deadline.execute_accepting(process_env, "gh", args, workspace, LABEL, absent)?
        }
        None => execute_with_transient_retry_accepting(
            process_env,
            "gh",
            &args,
            Some(workspace),
            DEFAULT_TIMEOUT_MS,
            LABEL,
            absent,
        )?,
    };
    if !result.success {
        return Ok(json!({"absent": true}));
    }
    match process_env.decode_forge_response(&result.stdout) {
        Ok(body) if body.is_object() => Ok(body),
        Ok(_) => Err(OrbitError::Execution(
            "classic branch protection was not an object".to_string(),
        )),
        Err(error) => Err(OrbitError::Execution(format!(
            "private automation VCS {LABEL} returned invalid JSON: {error}"
        ))),
    }
}

fn branch_rules(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    base_branch: &str,
    deadline: Option<Deadline>,
) -> Result<Value, OrbitError> {
    let encoded_base = encoded(base_branch);
    let rules_args = vec![
        "api".to_string(),
        format!("repos/{{owner}}/{{repo}}/rules/branches/{encoded_base}?per_page=100"),
    ];
    execute_gh_json(
        process_env,
        workspace,
        &rules_args,
        deadline,
        "PR branch rules",
    )
}

fn execute_gh_json(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    args: &[String],
    deadline: Option<Deadline>,
    operation: &str,
) -> Result<Value, OrbitError> {
    // [ORB-21412] An empty or truncated `gh` answer, or a failed read whose
    // diagnostic is `unexpected end of JSON input`, is a transient provider
    // blip, not evidence about the PR. Retry only those responses a bounded
    // number of times; every other failure keeps its existing handling
    // (the transient retry above, or the caller's observation recovery on
    // the deadline branch, which this never extends).
    let mut attempt = 1;
    loop {
        let executed = match deadline {
            Some(deadline) => {
                deadline.execute(process_env, "gh", args.to_vec(), workspace_path, operation)
            }
            None => execute_with_transient_retry(
                process_env,
                "gh",
                args,
                Some(workspace_path),
                DEFAULT_TIMEOUT_MS,
                operation,
            ),
        };
        let failure = match executed {
            Ok(result) => match process_env.decode_forge_response(&result.stdout) {
                Ok(answer) => return Ok(answer),
                Err(error) => OrbitError::Execution(format!(
                    "private automation VCS {operation} returned invalid JSON: {error}"
                )),
            },
            Err(error)
                if error
                    .to_string()
                    .to_ascii_lowercase()
                    .contains("unexpected end of json input") =>
            {
                error
            }
            Err(error) => return Err(error),
        };
        if attempt >= GITHUB_TRANSIENT_ATTEMPTS {
            return Err(failure);
        }
        if let Some(deadline) = deadline
            && deadline.remaining().is_err()
        {
            return Err(failure);
        }
        tracing::warn!(target: "orbit_engine::executor::automation::vcs::operations",
            operation,
            attempt,
            "retrying PR required-checks read after an unavailable response"
        );
        fixed_wait(GITHUB_TRANSIENT_RETRY_DELAY);
        attempt += 1;
    }
}

fn pr_selector(input: &Value) -> Result<(&str, &str), OrbitError> {
    let selector = input["pr"].as_str().unwrap_or_default();
    let number = pr_number_from_selector(selector).ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "invalid private automation VCS PR selector '{selector}'; \
             expected a number or GitHub PR URL"
        ))
    })?;
    Ok((selector, number))
}

fn pr_number_from_selector(value: &str) -> Option<&str> {
    let number = if let Some(path) = value.strip_prefix("https://github.com/") {
        let mut parts = path.split('/');
        let owner = parts.next()?;
        let repo = parts.next()?;
        if owner.is_empty()
            || owner.starts_with('-')
            || owner.ends_with('-')
            || !owner
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            || matches!(repo, "" | "." | "..")
            || !repo
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
            || parts.next()? != "pull"
        {
            return None;
        }
        let number = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        number
    } else {
        value
    };
    (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())).then_some(number)
}

//! The `gh` requests that close a task's Orbit-authored pull requests once the
//! task reaches a terminal decision, and that read the merged ones a task
//! settles from, and that rerun the failed checks on a blocked task's PR head.
//! Core decides which PRs qualify; this module only owns what each invocation
//! looks like.

use orbit_common::OrbitError;
use orbit_exec::ExecRequest;

use crate::{TIMEOUT_DEFAULT_MS, TIMEOUT_SLOW_MS};

/// Fields read for each open PR: enough to match its head branch, its body and
/// its author against the task without a second lookup.
const OPEN_PR_FIELDS: &str = "number,headRefName,body,author";

/// Upper bound on open PRs read per lookup. `gh` paginates up to it.
const OPEN_PR_LIMIT: &str = "500";

/// What a merged PR adds: its identity, state, destination, published head,
/// merge time and merge commit.
const MERGE_FIELDS: &str = "url,state,baseRefName,mergeCommit,headRefOid,mergedAt";

/// How many of the most recently merged PRs one lookup reads. A delivery
/// merged further back is settled through its own number instead.
const MERGED_PR_LIMIT: &str = "100";

/// Every open pull request of the repository `gh` resolves from its working
/// directory.
pub fn open_pull_requests() -> ExecRequest {
    super::gh_exec_request(
        vec![
            "pr".into(),
            "list".into(),
            "--state".into(),
            "open".into(),
            "--limit".into(),
            OPEN_PR_LIMIT.into(),
            "--json".into(),
            OPEN_PR_FIELDS.into(),
        ],
        None,
        TIMEOUT_DEFAULT_MS,
    )
}

/// The most recently merged pull requests of the repository `gh` resolves
/// from its working directory, with the fields a merged one is matched by.
pub fn merged_pull_requests() -> ExecRequest {
    super::gh_exec_request(
        vec![
            "pr".into(),
            "list".into(),
            "--state".into(),
            "merged".into(),
            "--limit".into(),
            MERGED_PR_LIMIT.into(),
            "--json".into(),
            format!("{OPEN_PR_FIELDS},{MERGE_FIELDS}"),
        ],
        None,
        TIMEOUT_DEFAULT_MS,
    )
}

/// Pull request `number` with its state, the fields an open one is matched
/// by, and the fields a merged one adds.
pub fn view_pull_request(number: u64) -> ExecRequest {
    super::gh_exec_request(
        vec![
            "pr".into(),
            "view".into(),
            number.to_string(),
            "--json".into(),
            format!("{OPEN_PR_FIELDS},{MERGE_FIELDS}"),
        ],
        None,
        TIMEOUT_DEFAULT_MS,
    )
}

/// The newest PR for a branch, including closed and
/// merged PRs so squash landings and an unmerged PR both override ancestry.
pub fn bound_branch_pull_request(branch: &str) -> ExecRequest {
    super::gh_exec_request(
        vec![
            "pr".into(),
            "list".into(),
            "--state".into(),
            "all".into(),
            "--head".into(),
            branch.into(),
            "--limit".into(),
            "1".into(),
            "--json".into(),
            "number,state,baseRefName".into(),
        ],
        None,
        TIMEOUT_DEFAULT_MS,
    )
}

/// What holds open pull request `number` back from merging, as an
/// out-of-run auto-fix repair reads it: its author, body and head, whether it
/// conflicts with its base, and each status context on its head with whether
/// branch protection requires it. `gh pr view` does not report which checks are
/// required, so this asks the GraphQL API, as completion's watcher does.
pub fn pull_request_blockers(number: u64) -> ExecRequest {
    let query = "query($owner:String!,$repo:String!,$pr:Int!){repository(owner:$owner,name:$repo){\
        pullRequest(number:$pr){state body author{login} headRefName headRefOid baseRefName \
        baseRef{branchProtectionRule{requiredStatusChecks{context app{databaseId}}} \
        target{oid}} isDraft mergeable \
        commits(last:1){nodes{commit{oid statusCheckRollup{contexts(first:100){\
        pageInfo{hasNextPage} nodes{__typename \
        ... on CheckRun{name status conclusion isRequired(pullRequestNumber:$pr) \
        checkSuite{app{databaseId}}} \
        ... on StatusContext{context state isRequired(pullRequestNumber:$pr)}}}}}}}}}}";
    super::gh_exec_request(
        vec![
            "api".into(),
            "graphql".into(),
            "-F".into(),
            "owner={owner}".into(),
            "-F".into(),
            "repo={repo}".into(),
            "-F".into(),
            format!("pr={number}"),
            "-f".into(),
            format!("query={query}"),
        ],
        None,
        TIMEOUT_DEFAULT_MS,
    )
}

/// Complete head check rollup, check-suite history, merge metadata and classic
/// branch protection (with app identity) for merged pull request `number`.
pub fn merged_pull_request_checks(number: u64) -> ExecRequest {
    let query = "query($owner:String!,$repo:String!,$pr:Int!){repository(owner:$owner,name:$repo){\
        pullRequest(number:$pr){state url body author{login} headRefName headRefOid baseRefName \
        mergedAt mergeCommit{oid} \
        baseRef{branchProtectionRule{requiredStatusChecks{context app{databaseId}}}} \
        commits(last:1){nodes{commit{oid \
        statusCheckRollup{contexts(first:100){pageInfo{hasNextPage} nodes{__typename \
        ... on CheckRun{databaseId name status conclusion startedAt completedAt \
        isRequired(pullRequestNumber:$pr) \
        checkSuite{databaseId app{databaseId} workflowRun{databaseId workflow{databaseId name}}}} \
        ... on StatusContext{context state createdAt isRequired(pullRequestNumber:$pr)}}}} \
        checkSuites(first:100){pageInfo{hasNextPage} nodes{databaseId createdAt updatedAt \
        status conclusion app{databaseId} workflowRun{databaseId workflow{databaseId name}} \
        checkRuns(first:100){pageInfo{hasNextPage} nodes{databaseId name status conclusion \
        startedAt completedAt isRequired(pullRequestNumber:$pr)}}}}}}}}}}";
    super::gh_exec_request(
        vec![
            "api".into(),
            "graphql".into(),
            "-F".into(),
            "owner={owner}".into(),
            "-F".into(),
            "repo={repo}".into(),
            "-F".into(),
            format!("pr={number}"),
            "-f".into(),
            format!("query={query}"),
        ],
        None,
        TIMEOUT_DEFAULT_MS,
    )
}

/// Workflow runs on commit `head_sha` via the Actions REST API, paginated at
/// 100 entries per page. Used to authenticate trigger event, attempt number,
/// pull-request association and timestamps for merged-check history and to
/// select the latest run of each workflow when requesting a rerun.
pub fn commit_workflow_runs_api(head_sha: &str, page: usize) -> Result<ExecRequest, OrbitError> {
    if !orbit_types::plugin::is_full_commit_id(head_sha) {
        return Err(OrbitError::InvalidInput(
            "Invalid commit SHA for workflow runs lookup".into(),
        ));
    }
    let endpoint = if page <= 1 {
        format!("repos/{{owner}}/{{repo}}/actions/runs?head_sha={head_sha}&per_page=100")
    } else {
        format!(
            "repos/{{owner}}/{{repo}}/actions/runs?head_sha={head_sha}&per_page=100&page={page}"
        )
    };
    Ok(super::gh_exec_request(
        vec!["api".into(), endpoint],
        None,
        TIMEOUT_DEFAULT_MS,
    ))
}

/// The current review PR and both exact-head check rollups. The base rollup
/// lets an operator distinguish a cleared base hold from a PR that needs repair,
/// and the base's ruleset rules name required checks the head has not reported.
/// `owner` and `name` are `{owner}` and `{repo}` for the repository `gh`
/// resolves from its working directory.
pub fn review_delivery(number: u64, owner: &str, name: &str) -> ExecRequest {
    let query = "query($owner:String!,$repo:String!,$pr:Int!){repository(owner:$owner,name:$repo){\
        nameWithOwner pullRequest(number:$pr){state isDraft headRefOid headRefName headRepository{nameWithOwner} mergeable \
        baseRef{branchProtectionRule{requiredStatusChecks{context app{databaseId}}} \
        rules(first:100){pageInfo{hasNextPage} nodes{type parameters{\
        ... on RequiredStatusChecksParameters{requiredStatusChecks{context integrationId}}}}} target{... on Commit{\
        statusCheckRollup{contexts(first:100){pageInfo{hasNextPage} nodes{__typename \
        ... on CheckRun{name status conclusion isRequired(pullRequestNumber:$pr)} \
        ... on StatusContext{context state isRequired(pullRequestNumber:$pr)}}}}}}} \
        commits(last:1){nodes{commit{oid statusCheckRollup{contexts(first:100){\
        pageInfo{hasNextPage} nodes{__typename \
        ... on CheckRun{name status conclusion completedAt isRequired(pullRequestNumber:$pr) checkSuite{app{databaseId}}} \
        ... on StatusContext{context state createdAt isRequired(pullRequestNumber:$pr)}}}}}}}}}}";
    super::gh_exec_request(
        vec![
            "api".into(),
            "graphql".into(),
            "-F".into(),
            format!("owner={owner}"),
            "-F".into(),
            format!("repo={name}"),
            "-F".into(),
            format!("pr={number}"),
            "-f".into(),
            format!("query={query}"),
        ],
        None,
        TIMEOUT_DEFAULT_MS,
    )
}

/// The base ref's current check rollup and classic branch protection.
pub fn base_check_rollup(branch: &str) -> ExecRequest {
    base_ref_query(
        branch,
        "oid statusCheckRollup{contexts(first:100){pageInfo{hasNextPage} \
         nodes{__typename ... on CheckRun{name status conclusion} \
         ... on StatusContext{context state}}}}",
    )
}

/// The check rollups of the base ref's newest `commits` commits, each with
/// its first parent, and classic branch protection.
pub fn base_check_history(branch: &str, commits: usize) -> ExecRequest {
    base_ref_query(
        branch,
        &format!(
            "oid history(first:{commits}){{nodes{{oid parents(first:1){{nodes{{oid}}}} \
             statusCheckRollup{{contexts(first:100){{pageInfo{{hasNextPage}} \
             nodes{{__typename ... on CheckRun{{name status conclusion}} \
             ... on StatusContext{{context state}}}}}}}}}}}}"
        ),
    )
}

/// Read `selection` of the commit `branch` points at, beside the branch's
/// classic protection.
fn base_ref_query(branch: &str, selection: &str) -> ExecRequest {
    let query = format!(
        "query($owner:String!,$repo:String!,$ref:String!){{\
         repository(owner:$owner,name:$repo){{\
         ref(qualifiedName:$ref){{branchProtectionRule{{requiredStatusChecks{{context}}}} \
         target{{... on Commit{{{selection}}}}}}}}}}}"
    );
    super::gh_exec_request(
        vec![
            "api".into(),
            "graphql".into(),
            "-F".into(),
            "owner={owner}".into(),
            "-F".into(),
            "repo={repo}".into(),
            "-f".into(),
            format!("ref=refs/heads/{branch}"),
            "-f".into(),
            format!("query={query}"),
        ],
        None,
        TIMEOUT_DEFAULT_MS,
    )
}

/// The newest ref update, including branch creation and force pushes.
pub fn review_delivery_head_activity(
    repository: &str,
    branch: &str,
) -> Result<ExecRequest, OrbitError> {
    if !super::is_repository_path(repository) {
        return Err(OrbitError::InvalidInput(
            "Invalid pull request head repository".into(),
        ));
    }
    Ok(super::gh_exec_request(
        vec![
            "api".into(),
            format!("repos/{repository}/activity"),
            "--method".into(),
            "GET".into(),
            "-f".into(),
            format!("ref=refs/heads/{branch}"),
            "-f".into(),
            "direction=desc".into(),
            "-f".into(),
            "per_page=1".into(),
        ],
        None,
        TIMEOUT_DEFAULT_MS,
    ))
}

pub(super) fn encode_branch(base_branch: &str) -> String {
    base_branch
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// Effective repository and organization rules targeting `base_branch`.
pub fn branch_protection_rules(base_branch: &str) -> ExecRequest {
    let encoded = encode_branch(base_branch);
    super::gh_exec_request(
        vec![
            "api".into(),
            format!("repos/{{owner}}/{{repo}}/rules/branches/{encoded}?per_page=100"),
        ],
        None,
        TIMEOUT_DEFAULT_MS,
    )
}

/// Classic branch protection on `base_branch` (`GET .../branches/{branch}/protection`).
///
/// A 404 means this branch has no classic protection. Callers must not treat
/// any other failure as an empty requirement list.
pub fn branch_classic_protection(base_branch: &str) -> ExecRequest {
    let encoded = encode_branch(base_branch);
    super::gh_exec_request(
        vec![
            "api".into(),
            format!("repos/{{owner}}/{{repo}}/branches/{encoded}/protection"),
        ],
        None,
        TIMEOUT_DEFAULT_MS,
    )
}

/// The login `gh` is authenticated as.
pub fn authenticated_login() -> ExecRequest {
    super::gh_exec_request(
        vec!["api".into(), "user".into(), "--jq".into(), ".login".into()],
        None,
        TIMEOUT_DEFAULT_MS,
    )
}

/// Close one pull request with a comment. The head branch is kept: this
/// request never passes `--delete-branch`.
pub fn close_pull_request(number: u64, comment: &str) -> ExecRequest {
    super::gh_exec_request(
        vec![
            "pr".into(),
            "close".into(),
            number.to_string(),
            "--comment".into(),
            comment.into(),
        ],
        None,
        TIMEOUT_SLOW_MS,
    )
}

/// Add one label to a pull request, beside the labels it already has.
pub fn add_pull_request_label(number: u64, label: &str) -> ExecRequest {
    super::gh_exec_request(
        vec![
            "api".into(),
            format!("repos/{{owner}}/{{repo}}/issues/{number}/labels"),
            "--method".into(),
            "POST".into(),
            "--silent".into(),
            "--raw-field".into(),
            format!("labels[]={label}"),
        ],
        None,
        TIMEOUT_SLOW_MS,
    )
}

/// Take one label off a pull request. GitHub answers 404 when it is not there.
///
/// Refuses a name that would not stay one segment of the path: without a name
/// the same request takes every label off, and encoding a dot segment does not
/// stop a URL parser from resolving it.
pub fn remove_pull_request_label(number: u64, label: &str) -> Result<ExecRequest, OrbitError> {
    if matches!(label.trim(), "" | "." | "..") || label.chars().any(char::is_control) {
        return Err(OrbitError::InvalidInput(format!(
            "{label:?} is not a label that can be taken off a pull request"
        )));
    }
    let encoded: String = label
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect();
    Ok(super::gh_exec_request(
        vec![
            "api".into(),
            format!("repos/{{owner}}/{{repo}}/issues/{number}/labels/{encoded}"),
            "--method".into(),
            "DELETE".into(),
            "--silent".into(),
        ],
        None,
        TIMEOUT_SLOW_MS,
    ))
}

/// Rerun the failed jobs of one workflow run.
pub fn rerun_failed_jobs(run_id: u64) -> ExecRequest {
    super::gh_exec_request(
        vec![
            "run".into(),
            "rerun".into(),
            run_id.to_string(),
            "--failed".into(),
        ],
        None,
        TIMEOUT_SLOW_MS,
    )
}

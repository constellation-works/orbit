//! Base-branch refresh helpers for [`super::GhTaskPrForge`]:
//! read-only `git merge-tree` conflict detection (naming conflicting paths
//! without touching the working tree or index) and GitHub's single-merge-commit
//! `update-branch` request.

use orbit_common::OrbitError;
use orbit_common::env_vars;
use orbit_common::fs::git::{
    GIT_LOCAL_TIMEOUT, GIT_REMOTE_TIMEOUT, GitAncestry, GitCommandOutput, git_ancestry,
    with_git_fetch_lock,
};
use orbit_common::security::child_env::AGENT_SUBPROCESS_BASELINE_VARS;
use orbit_tools::github_auth::GH_ALLOWLIST;
use orbit_types::plugin::is_full_commit_id;
use serde_json::Value;
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::time::Duration;

use super::{
    FORGE_QUOTA_CALLER, PullRequestRefreshOutcome, forge_refusal_reason, view_pull_request,
};

/// Additional environment variables admitted only for network Git operations
/// (`ls-remote`, `fetch`).
const GIT_NETWORK_TRANSPORT_VARS: &[&str] = &[
    env_vars::SSH_AUTH_SOCK,
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_SSH_VARIANT",
    "GIT_ASKPASS",
];

const REFRESH_HEAD_POLL_BACKOFF_SECS: [u64; 5] = [1, 2, 3, 4, 5];

/// Result of inspecting whether `base_sha` can be merged cleanly into `head_sha`
/// as one merge commit without rewriting history or resolving conflicts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaseMergeInspection {
    /// `head_sha` already contains `base_sha`; no refresh is needed.
    AlreadyUpToDate,
    /// `head_sha` and `base_sha` merge cleanly with no conflicts.
    Clean {
        /// Resulting toplevel tree OID from `git merge-tree --write-tree`.
        merged_tree: String,
    },
    /// Merging `base_sha` into `head_sha` would conflict on these paths.
    Conflicting {
        /// Sorted, deduplicated repository-relative conflicting paths.
        conflicting_paths: Vec<String>,
    },
    /// `head_sha` and `base_sha` share no common ancestor; updating would
    /// require rewriting published commits.
    UnrelatedHistory,
}

/// Inspect a merge of `base_sha` into `head_sha` purely in the Git object
/// store, without modifying the working tree, index or any ref.
pub fn inspect_base_merge(
    env: &orbit_common::EnvSnapshot,
    repo_root: &Path,
    head_sha: &str,
    base_sha: &str,
) -> Result<BaseMergeInspection, OrbitError> {
    if !is_full_commit_id(head_sha) || !is_full_commit_id(base_sha) {
        return Err(OrbitError::InvalidInput(
            "inspecting a base merge requires full commit SHAs".to_string(),
        ));
    }
    let local_env = refresh_git_env(env, false);
    match git_ancestry(&local_env, repo_root, base_sha, head_sha)? {
        GitAncestry::Ancestor => {
            return Ok(BaseMergeInspection::AlreadyUpToDate);
        }
        GitAncestry::NotAncestor => {}
        GitAncestry::Unanswered { stderr, .. } => {
            return Err(OrbitError::Execution(format!(
                "git merge-base --is-ancestor failed: {}",
                stderr.trim()
            )));
        }
    }
    let common = run_git(
        env,
        repo_root,
        &["merge-base", "--end-of-options", head_sha, base_sha],
    )?;
    if !common.success {
        if common.code == Some(1) {
            return Ok(BaseMergeInspection::UnrelatedHistory);
        }
        return Err(OrbitError::Execution(format!(
            "git merge-base failed: {}",
            common.stderr.trim()
        )));
    }
    let merged = run_git(
        env,
        repo_root,
        &[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "-z",
            "--no-messages",
            "--end-of-options",
            head_sha,
            base_sha,
        ],
    )?;
    if merged.success {
        let tree = merged
            .stdout
            .split('\0')
            .next()
            .map(str::trim)
            .filter(|oid| !oid.is_empty())
            .ok_or_else(|| {
                OrbitError::Execution("git merge-tree returned no tree OID".to_string())
            })?;
        return Ok(BaseMergeInspection::Clean {
            merged_tree: tree.to_string(),
        });
    }
    if merged.code == Some(1) {
        let conflicting_paths = parse_merge_tree_conflicting_paths(&merged.stdout);
        return Ok(BaseMergeInspection::Conflicting { conflicting_paths });
    }
    Err(OrbitError::Execution(format!(
        "git merge-tree failed: {}",
        merged.stderr.trim()
    )))
}

/// Parse the NUL-delimited output of
/// `git merge-tree --write-tree --name-only -z --no-messages` on conflict:
/// `<tree-oid>\0<path1>\0<path2>\0...`.
fn parse_merge_tree_conflicting_paths(stdout: &str) -> Vec<String> {
    stdout
        .split('\0')
        .skip(1)
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub(super) fn update_pull_request_branch_with_gh(
    env: &orbit_common::EnvSnapshot,
    repo_root: &Path,
    number: u64,
    head_branch: &str,
    base_branch: &str,
    expected_head_sha: &str,
) -> Result<PullRequestRefreshOutcome, OrbitError> {
    if !is_full_commit_id(expected_head_sha) {
        return Err(OrbitError::InvalidInput(format!(
            "refreshing pull request #{number} requires its exact head commit"
        )));
    }
    let head_ref = format!("refs/heads/{head_branch}");
    let base_ref = format!("refs/heads/{base_branch}");
    for reference in [&head_ref, &base_ref] {
        orbit_types::workspace::validate_publication_branch(reference)
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
    }
    // Verify the exact remote head before acquiring the fetch lock.
    let ls_remote = run_git(
        env,
        repo_root,
        &["ls-remote", "--heads", "--", "origin", &head_ref],
    )?;
    if !ls_remote.success {
        return Err(OrbitError::Execution(format!(
            "git ls-remote for pull request #{number} branch `{head_branch}` failed: {}",
            ls_remote.stderr.trim()
        )));
    }
    let remote_head = exact_remote_head(&ls_remote.stdout, &head_ref);
    if remote_head != Some(expected_head_sha) {
        return Ok(PullRequestRefreshOutcome::Refused {
            reason: format!(
                "pull request #{number} remote head `{}` no longer matches expected head `{expected_head_sha}`",
                remote_head.unwrap_or("missing")
            ),
        });
    }
    let git_env = refresh_git_env(env, false);
    let base_sha = with_git_fetch_lock(&git_env, repo_root, || {
        let tracking_ref = format!("refs/remotes/origin/{base_branch}");
        let base_refspec = format!("+{base_ref}:{tracking_ref}");
        let fetch_base = run_git(
            env,
            repo_root,
            &[
                "fetch",
                "--no-tags",
                "--quiet",
                "--",
                "origin",
                &base_refspec,
            ],
        )?;
        if !fetch_base.success {
            return Err(OrbitError::Execution(format!(
                "git fetch of base branch `{base_branch}` failed: {}",
                fetch_base.stderr.trim()
            )));
        }
        let base_rev = run_git(
            env,
            repo_root,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{tracking_ref}^{{commit}}"),
            ],
        )?;
        if !base_rev.success {
            return Err(OrbitError::Execution(format!(
                "base branch `origin/{base_branch}` could not be resolved: {}",
                base_rev.stderr.trim()
            )));
        }
        Ok::<_, OrbitError>(base_rev.stdout.trim().to_owned())
    })?;
    let head_present = run_git(
        env,
        repo_root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{expected_head_sha}^{{commit}}"),
        ],
    )?;
    if !head_present.success {
        with_git_fetch_lock(&git_env, repo_root, || {
            let fetch_head = run_git(
                env,
                repo_root,
                &["fetch", "--no-tags", "--quiet", "--", "origin", &head_ref],
            )?;
            if !fetch_head.success {
                return Err(OrbitError::Execution(format!(
                    "git fetch of pull request #{number} head `{head_branch}` failed: {}",
                    fetch_head.stderr.trim()
                )));
            }
            Ok(())
        })?;
    }
    match inspect_base_merge(env, repo_root, expected_head_sha, &base_sha)? {
        BaseMergeInspection::AlreadyUpToDate => {
            return Ok(PullRequestRefreshOutcome::AlreadyUpToDate {
                head_sha: expected_head_sha.to_string(),
            });
        }
        BaseMergeInspection::UnrelatedHistory => {
            return Ok(PullRequestRefreshOutcome::Refused {
                reason: format!(
                    "pull request #{number} head {expected_head_sha} shares no common ancestor with base `{base_branch}`; cannot update without rewriting published commits"
                ),
            });
        }
        BaseMergeInspection::Conflicting { conflicting_paths } => {
            return Ok(PullRequestRefreshOutcome::Conflicting {
                conflicting_paths,
                reason: format!(
                    "merging `{base_branch}` ({base_sha}) into pull request #{number} head {expected_head_sha} would conflict"
                ),
            });
        }
        BaseMergeInspection::Clean { .. } => {}
    }

    let mut request =
        orbit_tools::github_cli::update_pull_request_branch_request(number, expected_head_sha);
    request.current_dir = Some(repo_root.to_string_lossy().into_owned());
    let result = orbit_tools::github_quota::run_gh_request(env, FORGE_QUOTA_CALLER, &request)?;
    if !result.success {
        let stderr = orbit_common::security::redaction::redact_all_and_home(result.stderr.trim());
        if !result.timed_out
            && let Some(reason) = forge_refusal_reason(&stderr)
        {
            return Ok(PullRequestRefreshOutcome::Refused { reason });
        }
        return Err(OrbitError::Execution(format!(
            "gh api update-branch of pull request #{number} failed: {stderr}"
        )));
    }

    // GitHub's update-branch endpoint returns HTTP 202 and creates the merge
    // commit asynchronously; observe the new head SHA before returning.
    for delay in std::iter::once(0).chain(REFRESH_HEAD_POLL_BACKOFF_SECS) {
        if delay != 0 {
            std::thread::sleep(Duration::from_secs(delay));
        }
        let entry = view_pull_request(env, repo_root, number)?;
        if let Some(outcome) = refreshed_head(&entry, number, expected_head_sha)? {
            return Ok(outcome);
        }
    }
    Err(OrbitError::Execution(format!(
        "gh api update-branch for pull request #{number} was accepted, but the new head commit was not observed yet"
    )))
}

fn exact_remote_head<'a>(stdout: &'a str, reference: &str) -> Option<&'a str> {
    let mut lines = stdout.lines();
    let (sha, name) = lines.next()?.split_once('\t')?;
    (name == reference && is_full_commit_id(sha) && lines.next().is_none()).then_some(sha)
}

fn refreshed_head(
    entry: &Value,
    number: u64,
    expected_head: &str,
) -> Result<Option<PullRequestRefreshOutcome>, OrbitError> {
    match entry.get("state").and_then(Value::as_str) {
        Some("OPEN") => {}
        Some(state @ ("CLOSED" | "MERGED")) => {
            return Ok(Some(PullRequestRefreshOutcome::ClosedAfterRequest {
                reason: format!(
                    "pull request #{number} became {state} while waiting for its refreshed head"
                ),
            }));
        }
        _ => {
            return Err(OrbitError::Execution(format!(
                "gh pr view for pull request #{number} did not report a recognized state"
            )));
        }
    }
    let head = entry
        .get("headRefOid")
        .and_then(Value::as_str)
        .filter(|head| is_full_commit_id(head))
        .ok_or_else(|| {
            OrbitError::Execution(format!(
                "gh pr view for pull request #{number} did not report a valid head commit"
            ))
        })?;
    Ok(
        (head != expected_head).then(|| PullRequestRefreshOutcome::Updated {
            head_sha: head.to_owned(),
        }),
    )
}

fn refresh_git_env(env: &orbit_common::EnvSnapshot, network: bool) -> orbit_common::EnvSnapshot {
    let mut vars: Vec<(OsString, OsString)> = Vec::new();
    let mut push_var = |name: &str| {
        if let Some(value) = env.var(name) {
            vars.push((OsString::from(name), value.to_os_string()));
        }
    };
    for &name in AGENT_SUBPROCESS_BASELINE_VARS {
        push_var(name);
    }
    if network {
        for &name in GH_ALLOWLIST {
            push_var(name);
        }
        for &name in GIT_NETWORK_TRANSPORT_VARS {
            push_var(name);
        }
    }
    if let Some(value) = env.var("GIT_CONFIG_NOSYSTEM")
        && value == OsStr::new("1")
    {
        vars.push((OsString::from("GIT_CONFIG_NOSYSTEM"), value.to_os_string()));
    }
    orbit_common::EnvSnapshot::from_vars(vars).inherit_github(env)
}

fn run_git(
    env: &orbit_common::EnvSnapshot,
    repo_root: &Path,
    args: &[&str],
) -> Result<GitCommandOutput, OrbitError> {
    let network = matches!(args.first().copied(), Some("ls-remote" | "fetch"));
    let child_env = refresh_git_env(env, network);
    orbit_common::fs::git::run_git_within(
        &child_env,
        repo_root,
        args,
        if network {
            GIT_REMOTE_TIMEOUT
        } else {
            GIT_LOCAL_TIMEOUT
        },
    )
}

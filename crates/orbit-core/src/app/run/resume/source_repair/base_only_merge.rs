//! Authenticate an operator base-only merge on a stopped native PR branch.
//!
//! When an operator updates a stopped pull request from its base branch on the
//! forge (for example GitHub's "Update branch"), the remote PR head moves from
//! the source run's authenticated candidate `P` to a two-parent merge commit `M`.
//! Explicit operator source repair may adopt that PR only after proving from
//! Git objects and host records that:
//!
//! - `M` has exactly two parents: `M^1 == P` and `M^2 == B_m`;
//! - `B_m` is an advancing commit on the first-parent lineage of
//!   `origin/<base_branch>` strictly descending from `P`'s authenticated base
//!   and not already contained in `P`;
//! - `M^{tree}` equals the exact clean three-way merge tree of `P` and `B_m`
//!   (`git merge-tree --write-tree --no-messages`), with no conflict and no
//!   altered merge tree;
//! - the task specification has not changed and the candidate was not
//!   discarded since the source run started.

use orbit_common::SourceRepairAuthorityRefusal;
use orbit_common::fs::git::{GIT_LOCAL_TIMEOUT, run_git_within, with_git_fetch_lock};
use orbit_types::task::{
    ACCEPTANCE_CRITERIA_DOCUMENT, CANDIDATE_DISCARDED_EVENT, DESCRIPTION_DOCUMENT,
    TASK_FIELDS_UPDATED_EVENT, task_fields_updated_documents,
};
use orbit_types::workflow::SourceRepairBaseOnlyMerge;
use std::path::Path;

use super::admission::refuse_authority;
use super::*;

const MAX_FIRST_PARENT_HOPS: usize = 100_000;

/// Inputs describing a candidate remote base-only merge on a native PR branch.
pub(super) struct BaseOnlyMergeCandidate<'a> {
    pub(super) branch: &'a str,
    pub(super) published_head: &'a str,
    pub(super) base_sha: &'a str,
    pub(super) base_branch: &'a str,
    pub(super) remote_head: &'a str,
}

fn drift(reason: impl std::fmt::Display) -> OrbitError {
    refuse(format!(
        "published branch lease drifted or disappeared ({reason})"
    ))
}

/// Authenticate that `candidate.remote_head` is provably only a clean merge of
/// `candidate.published_head` and an advancing commit on `origin/<base_branch>`
/// while the task specification remains unchanged since `source` started.
pub(super) fn authenticate_base_only_merge(
    repo: &Path,
    source: &JobRun,
    task: &Task,
    state: &PipelineState,
    history: &[TaskHistoryEntry],
    candidate: &BaseOnlyMergeCandidate<'_>,
) -> Result<SourceRepairBaseOnlyMerge, OrbitError> {
    verify_task_specification_unchanged(source, task, state, history)?;
    let BaseOnlyMergeCandidate {
        branch,
        published_head,
        base_sha,
        base_branch,
        remote_head,
    } = *candidate;
    if !observation::is_exact_sha(remote_head) || remote_head == published_head {
        return Err(drift("remote PR head is not an exact advancing merge"));
    }
    let base_ref = format!("refs/heads/{base_branch}");
    let remote_base_tip = observation::read_git_observation(
        repo,
        &["ls-remote", "--exit-code", "origin", &base_ref],
        false,
    )
    .map_err(|_| drift("base branch is unavailable on origin"))?
    .split_whitespace()
    .next()
    .filter(|sha| observation::is_exact_sha(sha))
    .ok_or_else(|| drift("base branch head on origin is not an exact commit"))?
    .to_string();

    ensure_remote_commit_present(repo, remote_head, &format!("refs/heads/{branch}"))?;
    ensure_remote_commit_present(repo, &remote_base_tip, &base_ref)?;

    let (first_parent, merged_base, actual_tree) = read_two_parent_merge(repo, remote_head)?;
    if first_parent != published_head {
        return Err(drift(
            "merge first parent is not the authenticated published candidate",
        ));
    }
    if !observation::is_exact_sha(&merged_base)
        || merged_base == published_head
        || merged_base == remote_head
        || merged_base == base_sha
    {
        return Err(drift("merge second parent is not an advancing base commit"));
    }
    if observation::is_git_ancestor(repo, &merged_base, published_head)? {
        return Err(drift(
            "merge second parent is already contained in the published candidate",
        ));
    }
    if !observation::is_git_ancestor(repo, base_sha, &merged_base)? {
        return Err(drift(
            "merge second parent does not descend from the authenticated base",
        ));
    }
    if !observation::is_git_ancestor(repo, &merged_base, &remote_base_tip)?
        || !on_first_parent_chain(repo, base_sha, &merged_base, &remote_base_tip)?
    {
        return Err(drift(
            "merge second parent is not on the base branch first-parent lineage",
        ));
    }

    let merge_tree = run_git_within(
        &orbit_common::Env::capture(),
        repo,
        &[
            "merge-tree",
            "--write-tree",
            "--no-messages",
            published_head,
            &merged_base,
        ],
        GIT_LOCAL_TIMEOUT,
    )?;
    if !merge_tree.success {
        return Err(drift(
            "merge of published candidate and base is not a clean conflict-free merge",
        ));
    }
    let expected_tree = merge_tree.stdout.trim();
    if !observation::is_exact_sha(expected_tree) || expected_tree != actual_tree {
        return Err(drift(
            "merge tree differs from the clean merge of the published candidate and base",
        ));
    }

    Ok(SourceRepairBaseOnlyMerge {
        published_head_sha: published_head.to_string(),
        merged_base_sha: merged_base,
        tree_sha: actual_tree,
    })
}

/// Re-verify the local commit structure of a bound base-only merge during
/// execution-time admission validation.
pub(super) fn verify_bound_base_only_merge(
    repo: &Path,
    binding: &SourceRepairBinding,
) -> Result<(), OrbitError> {
    let Some(merge) = &binding.base_only_merge else {
        return Ok(());
    };
    if binding.candidate_head_sha.as_deref() != Some(merge.published_head_sha.as_str())
        || merge.published_head_sha == binding.head_sha
        || !observation::is_exact_sha(&binding.head_sha)
        || !observation::is_exact_sha(&merge.published_head_sha)
        || !observation::is_exact_sha(&merge.merged_base_sha)
        || !observation::is_exact_sha(&merge.tree_sha)
    {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::BindingChanged,
        ));
    }
    let Ok((first_parent, second_parent, actual_tree)) =
        read_two_parent_merge(repo, &binding.head_sha)
    else {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::BindingChanged,
        ));
    };
    if first_parent != merge.published_head_sha
        || second_parent != merge.merged_base_sha
        || actual_tree != merge.tree_sha
    {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::BindingChanged,
        ));
    }
    Ok(())
}

fn verify_task_specification_unchanged(
    source: &JobRun,
    task: &Task,
    state: &PipelineState,
    history: &[TaskHistoryEntry],
) -> Result<(), OrbitError> {
    if let Some(recorded) = state
        .failure_activity_checkpoint
        .as_ref()
        .and_then(|receipt| receipt.output.get("task_spec_digest"))
        .and_then(Value::as_str)
        && !task.spec_digest_matches(recorded)
    {
        return Err(drift("task specification changed after publication"));
    }
    if history
        .iter()
        .any(|entry| entry.event == CANDIDATE_DISCARDED_EVENT && entry.at >= source.created_at)
    {
        return Err(drift("an operator discarded this publication's candidate"));
    }
    if history.iter().any(|entry| {
        entry.at >= source.created_at
            && entry.event == TASK_FIELDS_UPDATED_EVENT
            && entry.note.as_deref().is_some_and(|note| {
                task_fields_updated_documents(note)
                    .into_iter()
                    .any(|doc| doc == DESCRIPTION_DOCUMENT || doc == ACCEPTANCE_CRITERIA_DOCUMENT)
            })
    }) {
        return Err(drift("task specification changed after publication"));
    }
    Ok(())
}

/// Ensure commit `sha` exists in the local object store without creating or
/// updating any local branch, remote-tracking ref, or `FETCH_HEAD`.
fn ensure_remote_commit_present(
    repo: &Path,
    sha: &str,
    remote_ref: &str,
) -> Result<(), OrbitError> {
    let locally_present = git2::Repository::open(repo)
        .and_then(|git_repo| {
            let oid = git2::Oid::from_str(sha)?;
            git_repo.find_commit(oid).map(|_| ())
        })
        .is_ok();
    if !locally_present {
        with_git_fetch_lock(&orbit_common::Env::capture(), repo, || {
            observation::read_git_observation(
                repo,
                &[
                    "fetch",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--refmap=",
                    "origin",
                    remote_ref,
                ],
                false,
            )
        })
        .map_err(|_| drift(format!("unable to read remote object for {remote_ref}")))?;
    }
    if !observation::resolves_to_commit(repo, sha)? {
        return Err(drift(format!("remote commit {sha} is unavailable")));
    }
    Ok(())
}

fn read_two_parent_merge(repo: &Path, sha: &str) -> Result<(String, String, String), OrbitError> {
    let git_repo = git2::Repository::open(repo)
        .map_err(|error| drift(format!("repository unreadable: {error}")))?;
    let oid = git2::Oid::from_str(sha)
        .map_err(|error| drift(format!("remote head is invalid: {error}")))?;
    let commit = git_repo
        .find_commit(oid)
        .map_err(|error| drift(format!("remote head commit unavailable: {error}")))?;
    if commit.parent_count() != 2 {
        return Err(drift("current PR head is not a two-parent merge commit"));
    }
    let first_parent = commit
        .parent_id(0)
        .map_err(|error| drift(format!("merge first parent unreadable: {error}")))?
        .to_string();
    let second_parent = commit
        .parent_id(1)
        .map_err(|error| drift(format!("merge second parent unreadable: {error}")))?
        .to_string();
    let tree_sha = commit.tree_id().to_string();
    if !observation::is_exact_sha(&tree_sha) {
        return Err(drift("merge tree identity is not exact"));
    }
    Ok((first_parent, second_parent, tree_sha))
}

fn on_first_parent_chain(
    repo: &Path,
    base_sha: &str,
    target: &str,
    tip: &str,
) -> Result<bool, OrbitError> {
    let git_repo = git2::Repository::open(repo)
        .map_err(|error| drift(format!("repository unreadable: {error}")))?;
    let base_oid = git2::Oid::from_str(base_sha)
        .map_err(|error| drift(format!("invalid base commit: {error}")))?;
    let target_oid = git2::Oid::from_str(target)
        .map_err(|error| drift(format!("invalid merged base commit: {error}")))?;
    let mut current = git2::Oid::from_str(tip)
        .map_err(|error| drift(format!("invalid remote base tip: {error}")))?;
    for _ in 0..MAX_FIRST_PARENT_HOPS {
        if current == target_oid {
            return Ok(true);
        }
        if current == base_oid {
            return Ok(false);
        }
        let commit = git_repo
            .find_commit(current)
            .map_err(|error| drift(format!("base commit unreadable: {error}")))?;
        if commit.parent_count() == 0 {
            return Ok(false);
        }
        current = commit
            .parent_id(0)
            .map_err(|error| drift(format!("base parent unreadable: {error}")))?;
    }
    Ok(false)
}

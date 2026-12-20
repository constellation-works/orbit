use orbit_common::OrbitError;
use std::path::Path;

use super::author::GitAuthor;
use super::scope::exact_delivery_paths;
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::forge_text;
use crate::executor::automation::vcs::git::{
    LocalReader, ReadView, git_output, git_output_bytes_with_env_and_stdin,
    git_output_raw_with_env, git_success, parse_status_porcelain_z,
};

pub(super) fn git_commit_with_identity(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    message: &str,
    resolved_model: Option<&str>,
) -> Result<(), OrbitError> {
    // ADR-0299: the persisted model identifies the author while the
    // process-scoped Orbit identity remains the sole workflow committer. The
    // generic fallback remains commit-capable when a run has no resolved model.
    let author = resolved_model
        .map(GitAuthor::resolved_model)
        .unwrap_or_else(GitAuthor::orbit);
    let committer = GitAuthor::orbit();
    let mut args = vec!["commit".to_string()];
    args.push("--author".to_string());
    args.push(author.spec());
    args.extend([
        "-m".to_string(),
        forge_text::neutralize_commit_message(message),
    ]);
    git_success_dynamic_with_identity(process_env, workspace_path, &args, &author, &committer)
}

/// Commit only the explicitly supplied paths while preserving other staged
/// candidates for their owning task.
pub(super) fn git_commit_paths_with_identity(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    message: &str,
    resolved_model: Option<&str>,
    paths: &[String],
) -> Result<(), OrbitError> {
    let author = resolved_model
        .map(GitAuthor::resolved_model)
        .unwrap_or_else(GitAuthor::orbit);
    let committer = GitAuthor::orbit();
    let mut args = vec![
        "commit".to_string(),
        "--only".to_string(),
        "--author".to_string(),
        author.spec(),
        "-m".to_string(),
        forge_text::neutralize_commit_message(message),
        "--".to_string(),
    ];
    args.extend(paths.iter().map(|path| literal_pathspec(path)));
    git_success_dynamic_with_identity(process_env, workspace_path, &args, &author, &committer)
}

/// Commit with an explicit author; the workflow committer stays Orbit.
pub(super) fn git_commit_as(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    message: &str,
    author: &GitAuthor,
) -> Result<(), OrbitError> {
    let committer = GitAuthor::orbit();
    let args = vec![
        "commit".to_string(),
        "--author".to_string(),
        author.spec(),
        "-m".to_string(),
        forge_text::neutralize_commit_message(message),
    ];
    git_success_dynamic_with_identity(process_env, workspace_path, &args, author, &committer)
}

pub(super) fn stage_paths(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    files: &[String],
) -> Result<(), OrbitError> {
    if files.is_empty() {
        return Ok(());
    }

    // Already-staged deletions (including rename sources) have no index or
    // worktree entry, and `git add` refuses their pathspecs. Keep them in the
    // caller's commit paths, but only stage paths Git can still add or remove.
    let mut list_args = vec![
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
        "--",
    ];
    let literal_files = files
        .iter()
        .map(|path| literal_pathspec(path))
        .collect::<Vec<_>>();
    list_args.extend(literal_files.iter().map(String::as_str));
    // Exact names: a lossy one would make `ls-files` omit the native path
    // while the rest of the delivery still stages and commits.
    let stageable = exact_delivery_paths(process_env, workspace_path, &list_args)?;
    if stageable.is_empty() {
        return Ok(());
    }

    // `git add -A` refuses an explicit pathspec when a candidate deletes a
    // tracked file and a new ignore rule now matches it. Remove those missing
    // paths from the index directly, then let `git add` handle only paths that
    // still exist. `--exclude-standard` above continues to keep ignored new
    // files out of the candidate.
    let mut deleted_args = vec!["ls-files", "--deleted", "-z", "--"];
    deleted_args.extend(literal_files.iter().map(String::as_str));
    let deleted = exact_delivery_paths(process_env, workspace_path, &deleted_args)?;
    if !deleted.is_empty() {
        let deleted_bytes = deleted
            .iter()
            .map(|path| path.as_bytes().to_vec())
            .collect::<Vec<_>>();
        git_rm_cached_nul(process_env, workspace_path, &deleted_bytes, &[])?;
    }

    let stageable = stageable
        .into_iter()
        .filter(|path| !deleted.contains(path))
        .collect::<Vec<_>>();
    if stageable.is_empty() {
        return Ok(());
    }

    let mut args = vec!["add".to_string(), "-A".to_string(), "--".to_string()];
    args.extend(stageable.iter().map(|path| literal_pathspec(path)));
    git_success_dynamic(process_env, workspace_path, &args)
}

/// Remove deleted paths from the index without asking `git add` to resolve
/// ignored pathspecs. The recovery patch capture uses the same operation on
/// its isolated index, preserving the rule for byte paths as well as UTF-8.
pub(super) fn git_rm_cached_nul(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    paths: &[Vec<u8>],
    env: &[(&str, &str)],
) -> Result<(), OrbitError> {
    if paths.is_empty() {
        return Ok(());
    }

    let mut rm_input = Vec::new();
    for path in paths {
        rm_input.extend_from_slice(b":(literal)");
        rm_input.extend_from_slice(path);
        rm_input.push(0);
    }
    git_output_bytes_with_env_and_stdin(
        process_env,
        workspace_path,
        &[
            "rm",
            "--cached",
            "--quiet",
            "--ignore-unmatch",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ],
        &rm_input,
        env,
    )?;
    Ok(())
}

/// Candidate paths are concrete names. Without this, Git treats `*`, `?`, and
/// `[...]` in a pathspec as globs: a file named `*` stages every non-ignored
/// change, and `app/[id]/page.tsx` also matches `app/i/page.tsx`.
///
/// Per-path `:(literal)` magic, rather than a leading `--literal-pathspecs`,
/// keeps `commit` as the first argument so the shared Git wrapper still
/// injects `--no-verify`.
pub(super) fn literal_pathspec(path: &str) -> String {
    format!(":(literal){path}")
}

pub(super) fn staged_changed_files(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<Vec<String>, OrbitError> {
    exact_delivery_paths(
        process_env,
        workspace_path,
        &["diff", "--cached", "--name-only", "-z", "--relative"],
    )
}

fn git_success_dynamic(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[String],
) -> Result<(), OrbitError> {
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    git_success(process_env, current_dir, &args)
}

fn git_success_dynamic_with_identity(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[String],
    author: &GitAuthor,
    committer: &GitAuthor,
) -> Result<(), OrbitError> {
    let env_overrides = [
        ("GIT_AUTHOR_NAME", author.name()),
        ("GIT_AUTHOR_EMAIL", author.email()),
        ("GIT_COMMITTER_NAME", committer.name()),
        ("GIT_COMMITTER_EMAIL", committer.email()),
    ];
    let args_ref = args.iter().map(String::as_str).collect::<Vec<_>>();
    git_output_raw_with_env(process_env, current_dir, &args_ref, &env_overrides).map(|_| ())
}

pub(super) fn ensure_named_branch(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<(), OrbitError> {
    let actual_branch = git_output(
        process_env,
        workspace_path,
        &["rev-parse", "--abbrev-ref", "HEAD"],
    )?;
    let actual_branch = actual_branch.trim();
    if actual_branch == "HEAD" {
        return Err(OrbitError::Execution(format!(
            "workspace '{}' has detached HEAD; expected a named branch",
            workspace_path.display(),
        )));
    }
    Ok(())
}

/// Reads `git status --porcelain=v1 -z` through the shared parser, so a
/// conflict is found from either column of a rename or copy record too.
pub(super) fn ensure_no_unmerged_changes(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<(), OrbitError> {
    check_conflicts(
        &ReadView::new(&LocalReader::new(process_env)),
        workspace_path,
    )
}

pub(super) fn check_conflicts(
    view: &ReadView<'_>,
    workspace_path: &Path,
) -> Result<(), OrbitError> {
    let status = view.status(workspace_path)?;
    if parse_status_porcelain_z(&status)
        .iter()
        .any(|record| record.is_unmerged())
    {
        return Err(OrbitError::Execution(format!(
            "task worktree '{}' has unresolved merge conflicts",
            workspace_path.display()
        )));
    }
    Ok(())
}

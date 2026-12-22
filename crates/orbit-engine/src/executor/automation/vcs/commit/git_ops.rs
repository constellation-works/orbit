use orbit_common::OrbitError;
use orbit_exec::git::literal_pathspec;
use orbit_types::workflow::CommitEmails;
use std::path::Path;

use super::author::GitAuthor;
use super::scope::exact_delivery_paths;
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::forge_text;
use crate::executor::automation::vcs::git::{
    self, LocalReader, ReadView, git_output, parse_status_porcelain_z,
};

/// The worktree index for one commit scope. Inspections keep the delivery
/// environment, while each mutation goes through the selected writer.
pub(in crate::executor::automation::vcs) struct Index<'a> {
    writer: Option<&'a dyn git::IndexWriter>,
    process_env: &'a dyn VcsEnvironment,
    workspace: &'a Path,
    commit_emails: &'a CommitEmails,
}

impl<'a> Index<'a> {
    pub(in crate::executor::automation::vcs) fn new(
        writer: Option<&'a dyn git::IndexWriter>,
        process_env: &'a dyn VcsEnvironment,
        workspace: &'a Path,
        commit_emails: &'a CommitEmails,
    ) -> Self {
        Self {
            writer,
            process_env,
            workspace,
            commit_emails,
        }
    }

    /// Explicit paths preserve other staged candidates for their owning tasks.
    pub(in crate::executor::automation::vcs) fn commit(
        &self,
        message: &str,
        resolved_model: Option<&str>,
        paths: Option<&[String]>,
    ) -> Result<(), OrbitError> {
        // ADR-0299: the persisted model identifies the author while the
        // process-scoped Orbit identity remains the sole workflow committer.
        let author = resolved_model
            .map(|model| GitAuthor::resolved_model(model, self.commit_emails))
            .unwrap_or_else(|| GitAuthor::orbit(self.commit_emails));
        self.commit_as(message, &author, paths)
    }

    pub(in crate::executor::automation::vcs) fn commit_as(
        &self,
        message: &str,
        author: &GitAuthor,
        paths: Option<&[String]>,
    ) -> Result<(), OrbitError> {
        self.commit_emails
            .validate()
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        let committer = GitAuthor::orbit(self.commit_emails);
        self.write(git::IndexChange::Commit {
            author_name: author.name(),
            author_email: author.email(),
            committer_name: committer.name(),
            committer_email: committer.email(),
            message: &forge_text::neutralize_commit_message(message),
            paths,
        })
    }

    pub(in crate::executor::automation::vcs) fn stage_paths(
        &self,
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
        let stageable = exact_delivery_paths(self.process_env, self.workspace, &list_args)?;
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
        let deleted = exact_delivery_paths(self.process_env, self.workspace, &deleted_args)?;
        if !deleted.is_empty() {
            let deleted_bytes = deleted
                .iter()
                .map(|path| path.as_bytes().to_vec())
                .collect::<Vec<_>>();
            self.write(git::IndexChange::Remove(&deleted_bytes))?;
        }

        let stageable = stageable
            .into_iter()
            .filter(|path| !deleted.contains(path))
            .collect::<Vec<_>>();
        if stageable.is_empty() {
            return Ok(());
        }

        self.write(git::IndexChange::Add(&stageable))
    }

    fn write(&self, change: git::IndexChange<'_>) -> Result<(), OrbitError> {
        git::write_index(self.writer, self.process_env, self.workspace, change)
    }
}

/// Patch capture removes paths from its isolated scratch index. Keep the
/// supplied index environment and preserve non-UTF-8 names byte for byte.
pub(super) fn git_rm_cached_nul(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    paths: &[Vec<u8>],
    env: &[(&str, &str)],
) -> Result<(), OrbitError> {
    if paths.is_empty() {
        return Ok(());
    }

    orbit_exec::git::remove_cached(
        process_env.command_inputs(),
        workspace_path,
        paths,
        git::command_timeout(&["rm"])?,
        env,
    )
}

pub(in crate::executor::automation::vcs) fn staged_changed_files(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<Vec<String>, OrbitError> {
    exact_delivery_paths(
        process_env,
        workspace_path,
        &["diff", "--cached", "--name-only", "-z", "--relative"],
    )
}

pub(in crate::executor::automation::vcs) fn ensure_named_branch(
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

pub(in crate::executor::automation::vcs) fn check_conflicts(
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

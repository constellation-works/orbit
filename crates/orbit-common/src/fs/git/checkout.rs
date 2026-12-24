//! A checkout whose Git directory is resolved once and named on every command.

use std::io::Read;
use std::path::{Path, PathBuf};

use super::command::{GitCommandOutput, run_git};
use super::reference::{CurrentBranchStatus, branch_status};
use crate::OrbitError;

/// A checkout of a known repository with its Git directory resolved once,
/// so the commands run in it name both directories and read nothing the
/// checkout's `.git` entry says afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutGit {
    git_dir: PathBuf,
    work_tree: PathBuf,
}

impl CheckoutGit {
    /// Resolve the checkout holding `start` as a checkout of the repository
    /// at `repo_root`, or say why it is not one.
    ///
    /// The repository's own `.git` must be a directory, its common
    /// directory. The checkout is the nearest directory from `start` up to
    /// `repo_root` with a `.git` entry: `repo_root` itself, whose Git
    /// directory is the common one, or a linked worktree whose `.git` is a
    /// plain file naming an entry directly under the common directory's
    /// `worktrees/`, whose `gitdir` names that file back and whose
    /// `commondir` names the common directory.
    pub fn verify(repo_root: &Path, start: &Path) -> Result<Self, String> {
        let physical = |path: &Path| {
            path.canonicalize()
                .map_err(|error| format!("'{}' is not readable: {error}", path.display()))
        };
        let repo = physical(repo_root)?;
        let common = repo.join(".git");
        if !common.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            return Err(format!("'{}' is not a directory", common.display()));
        }
        let start = physical(start)?;
        let Some(work_tree) = start
            .ancestors()
            .take_while(|ancestor| ancestor.starts_with(&repo))
            .find(|ancestor| ancestor.join(".git").symlink_metadata().is_ok())
        else {
            return Err(format!(
                "'{}' is in no checkout of '{}'",
                start.display(),
                repo.display()
            ));
        };
        if work_tree == repo {
            return Ok(Self {
                git_dir: common,
                work_tree: repo,
            });
        }
        let gitfile = work_tree.join(".git");
        if !gitfile.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            return Err(format!(
                "'{}' is not a linked worktree's `.git` file",
                gitfile.display()
            ));
        }
        let named = pointer(&gitfile, "gitdir:")?;
        let git_dir = physical(&work_tree.join(named))?;
        let worktrees = physical(&common.join("worktrees"))?;
        if git_dir.parent() != Some(worktrees.as_path()) || !worktrees.starts_with(&common) {
            return Err(format!(
                "'{}' names '{}', which is not under '{}'",
                gitfile.display(),
                git_dir.display(),
                common.join("worktrees").display()
            ));
        }
        let back = physical(&git_dir.join(pointer(&git_dir.join("gitdir"), "")?))?;
        if back != gitfile {
            return Err(format!(
                "'{}' names '{}', not '{}'",
                git_dir.join("gitdir").display(),
                back.display(),
                gitfile.display()
            ));
        }
        let shared = physical(&git_dir.join(pointer(&git_dir.join("commondir"), "")?))?;
        if shared != common {
            return Err(format!(
                "'{}' names '{}', not '{}'",
                git_dir.join("commondir").display(),
                shared.display(),
                common.display()
            ));
        }
        Ok(Self {
            git_dir,
            work_tree: work_tree.to_path_buf(),
        })
    }

    /// The checkout's Git directory.
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    /// The checkout's top directory.
    pub fn work_tree(&self) -> &Path {
        &self.work_tree
    }

    /// Run `git` with `args` on this checkout's two directories, with no
    /// fsmonitor, no hooks and no optional locks, so Git neither runs a
    /// configured program for them nor writes the index.
    pub fn run_read_only(
        &self,
        env: &crate::EnvSnapshot,
        args: &[&str],
    ) -> Result<GitCommandOutput, OrbitError> {
        let text = |path: &Path| {
            path.to_str().map(ToOwned::to_owned).ok_or_else(|| {
                OrbitError::InvalidInput(format!("'{}' is not UTF-8", path.display()))
            })
        };
        let git_dir = format!("--git-dir={}", text(&self.git_dir)?);
        let work_tree = format!("--work-tree={}", text(&self.work_tree)?);
        let mut argv = vec![
            git_dir.as_str(),
            work_tree.as_str(),
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ];
        argv.extend_from_slice(args);
        run_git(env, &self.work_tree, &argv)
    }

    /// [`current_branch`](super::current_branch) of this checkout, read through
    /// [`Self::run_read_only`].
    pub fn current_branch(
        &self,
        env: &crate::EnvSnapshot,
    ) -> Result<CurrentBranchStatus, OrbitError> {
        branch_status(|args| self.run_read_only(env, args))
    }
}

/// The path a one-line Git pointer file holds after `prefix`.
fn pointer(file: &Path, prefix: &str) -> Result<PathBuf, String> {
    let mut text = String::new();
    std::fs::File::open(file)
        .and_then(|opened| opened.take(4096).read_to_string(&mut text))
        .map_err(|error| format!("'{}' is not readable: {error}", file.display()))?;
    text.trim()
        .strip_prefix(prefix)
        .map(|rest| PathBuf::from(rest.trim()))
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or_else(|| format!("'{}' names no path", file.display()))
}

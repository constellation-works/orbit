//! Edits `git rebase --autostash` put aside. Their only reference is a file in
//! the rebase state directory, which removing the worktree deletes.

use orbit_common::OrbitError;
use orbit_common::fs::io::apply_no_follow_flags;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{git_output, git_output_with_env};

/// The action of a worktree kept because such edits are not proven saved.
pub(super) const UNSAVED_ACTION: &str = "skipped:autostash_unsaved";

const STATE_FILES: [&str; 2] = ["rebase-merge/autostash", "rebase-apply/autostash"];

/// A state file holds one object id and a newline.
const STATE_FILE_LIMIT: u64 = 128;

/// A partial clone answers for a missing object by fetching it, which writes to
/// the repository and proves nothing is held here.
const NO_LAZY_FETCH: [(&str, &str); 1] = [("GIT_NO_LAZY_FETCH", "1")];

/// The text of a state file, `None` when there is none. A worker could write
/// this directory, so a link, a pipe or a long file is refused unread.
fn read_state_file(path: &Path) -> std::io::Result<Option<String>> {
    let mut options = OpenOptions::new();
    options.read(true);
    apply_no_follow_flags(&mut options);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut text = String::new();
    file.take(STATE_FILE_LIMIT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > STATE_FILE_LIMIT {
        return Err(std::io::Error::other("longer than a commit id"));
    }
    Ok(Some(text))
}

/// The commits holding the put-aside edits, each proven readable in full.
/// `branch_tip` is a commit the recovery already keeps. `Err` says why one
/// cannot be proven saved.
pub(super) fn commits(
    env: &dyn VcsEnvironment,
    path: &Path,
    branch_tip: &str,
) -> Result<Vec<String>, String> {
    let read = |args: &[&str]| {
        git_output_with_env(env, path, args, &NO_LAZY_FETCH).map_err(|error| error.to_string())
    };
    let admin = read(&["rev-parse", "--absolute-git-dir"])?;
    let mut found = Vec::new();
    for name in STATE_FILES {
        let recorded = match read_state_file(&Path::new(&admin).join(name)) {
            Ok(Some(value)) => value,
            Ok(None) => continue,
            Err(error) => return Err(format!("cannot read {name}: {error}")),
        };
        // Only a full object id: a name such as HEAD resolves to another commit.
        let oid = recorded.trim();
        if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(format!("{name} does not hold a commit id"));
        }
        let unreadable = |error| format!("cannot read the commit {name} names: {error}");
        let commit =
            read(&["rev-parse", "--verify", &format!("{oid}^{{commit}}")]).map_err(unreadable)?;
        if commit != oid {
            return Err(format!("{name} does not name a commit"));
        }
        // Git reads every object the commit adds to the branch and fails on
        // one it cannot. It prints nothing, so a long history costs no memory.
        read(&[
            "rev-list",
            "--objects",
            "--verify-objects",
            "--quiet",
            oid,
            "--not",
            "HEAD",
            branch_tip,
            "--",
        ])
        .map_err(unreadable)?;
        found.push(commit);
    }
    Ok(found)
}

/// Why a worktree that is no longer stopped in a rebase must still be kept:
/// a state file holds such edits, and no recovery carries them from there.
pub(super) fn left_behind(
    env: &dyn VcsEnvironment,
    path: &Path,
) -> Result<Option<String>, OrbitError> {
    let admin = git_output(env, path, &["rev-parse", "--absolute-git-dir"])?;
    let name = STATE_FILES.into_iter().find(|name| {
        // Anything but a plain absence counts as present.
        !matches!(
            fs::symlink_metadata(Path::new(&admin).join(name)),
            Err(error) if error.kind() == ErrorKind::NotFound
        )
    });
    Ok(name.map(|name| {
        format!(
            "{name} holds edits a rebase put aside, and this worktree is no longer stopped in \
             that rebase; run `git rebase --quit` in it to move them to the stash list"
        )
    }))
}

//! Edits `git rebase --autostash` put aside. Their only reference is a file in
//! the rebase state directory, which removing the worktree deletes.

use orbit_common::OrbitError;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{git_output, git_output_bytes};

/// The action of a worktree kept because such edits are not proven saved.
pub(super) const UNSAVED_ACTION: &str = "skipped:autostash_unsaved";

const STATE_FILES: [&str; 2] = ["rebase-merge/autostash", "rebase-apply/autostash"];

/// The commits holding the put-aside edits, each proven readable in full.
/// `Err` says why one cannot be proven saved.
pub(super) fn commits(env: &dyn VcsEnvironment, path: &Path) -> Result<Vec<String>, String> {
    let read = |args: &[&str]| git_output(env, path, args).map_err(|error| error.to_string());
    let admin = read(&["rev-parse", "--absolute-git-dir"])?;
    let mut found = Vec::new();
    for name in STATE_FILES {
        let recorded = match fs::read_to_string(Path::new(&admin).join(name)) {
            Ok(value) => value,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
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
        // Read as bytes: the listing of a long branch exceeds the text capture.
        let list = [
            "rev-list",
            "--objects",
            "--missing=print",
            oid,
            "--not",
            "HEAD",
        ];
        let objects =
            git_output_bytes(env, path, &list).map_err(|error| unreadable(error.to_string()))?;
        if commit != oid
            || objects
                .split(|byte| *byte == b'\n')
                .any(|l| l.starts_with(b"?"))
        {
            return Err(format!("{name} names a commit that is not complete"));
        }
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

//! The one reader of `git status --porcelain=v1 -z`.

use orbit_common::OrbitError;
use std::path::Path;

use super::git_output_bytes;
use crate::context::VcsEnvironment;

/// One `XY <path>` record of `git status --porcelain=v1 -z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StatusRecord<'a> {
    /// The index column.
    pub(crate) index: u8,
    /// The worktree column.
    pub(crate) worktree: u8,
    /// The path, empty only for a malformed record.
    pub(crate) path: &'a [u8],
    /// The source of a rename or copy.
    pub(crate) source: Option<&'a [u8]>,
}

impl StatusRecord<'_> {
    /// Whether the record is an unresolved merge conflict.
    pub(crate) fn is_unmerged(&self) -> bool {
        status_is_unmerged(self.index, self.worktree)
    }
}

/// Whether the `XY` pair is a conflict: `U` in either column, `AA` or `DD`.
pub(crate) fn status_is_unmerged(index: u8, worktree: u8) -> bool {
    index == b'U'
        || worktree == b'U'
        || (index == b'A' && worktree == b'A')
        || (index == b'D' && worktree == b'D')
}

/// Raw `git status --porcelain=v1 -z --untracked-files=all` output, for
/// [`parse_status_porcelain_z`].
pub(crate) fn git_status_porcelain_z(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
) -> Result<Vec<u8>, OrbitError> {
    git_output_bytes(
        process_env,
        workspace,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )
}

/// Parse `git status --porcelain=v1 -z` output.
///
/// A rename or copy record is followed by a second NUL-terminated field
/// holding its source, which belongs to the record before it. Either column
/// can report one: an intent-to-add rename destination is ` R`, with only the
/// worktree column set.
pub(crate) fn parse_status_porcelain_z(raw: &[u8]) -> Vec<StatusRecord<'_>> {
    let mut records = Vec::new();
    let mut fields = raw.split(|byte| *byte == 0);
    while let Some(entry) = fields.next() {
        let (Some(&index), Some(&worktree)) = (entry.first(), entry.get(1)) else {
            continue;
        };
        let renamed = matches!(index, b'R' | b'C') || matches!(worktree, b'R' | b'C');
        let source = if renamed {
            fields.next().filter(|source| !source.is_empty())
        } else {
            None
        };
        records.push(StatusRecord {
            index,
            worktree,
            path: entry.get(3..).unwrap_or_default(),
            source,
        });
    }
    records
}

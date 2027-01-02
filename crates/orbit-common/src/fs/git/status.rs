//! The one reader of `git status --porcelain=v1 -z`.

/// One `XY <path>` record of `git status --porcelain=v1 -z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusRecord<'a> {
    /// The index column, 0 in a record too short to hold both columns.
    pub index: u8,
    /// The worktree column, 0 in a record too short to hold both columns.
    pub worktree: u8,
    /// The path, empty only for a malformed record.
    pub path: &'a [u8],
    /// The source of a rename or copy, `None` when the output ends before it.
    pub source: Option<&'a [u8]>,
}

impl StatusRecord<'_> {
    /// Whether the record is an unresolved merge conflict.
    pub fn is_unmerged(&self) -> bool {
        status_is_unmerged(self.index, self.worktree)
    }
}

/// Whether the `XY` pair is a conflict: `U` in either column, `AA` or `DD`.
pub fn status_is_unmerged(index: u8, worktree: u8) -> bool {
    index == b'U'
        || worktree == b'U'
        || (index == b'A' && worktree == b'A')
        || (index == b'D' && worktree == b'D')
}

/// Parse `git status --porcelain=v1 -z` output.
///
/// A rename or copy record is followed by a second NUL-terminated field
/// holding its source, which belongs to the record before it. Either column
/// can report one: an intent-to-add rename destination is ` R`, with only the
/// worktree column set.
///
/// A record too short to hold a path is yielded with an empty `path`, so a
/// caller can refuse output it cannot read.
pub fn parse_status_porcelain_z(raw: &[u8]) -> Vec<StatusRecord<'_>> {
    let mut records = Vec::new();
    let mut fields = raw.split(|byte| *byte == 0);
    while let Some(entry) = fields.next() {
        let (index, worktree) = match entry {
            [] => continue,
            [_] => (0, 0),
            [index, worktree, ..] => (*index, *worktree),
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

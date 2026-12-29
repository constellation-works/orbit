//! Undo of a publication-only task edit.
//!
//! A `no-drain` tag write, or a system release of recovery selectors the
//! published candidate does not use, changes when the task may start. It does
//! not change what was published. Publication authentication and review
//! certificate reconciliation share this undo. Each caller walks history
//! newest first and stops when the restored task matches the digest it
//! expects. An inconsistent record fails closed. Every other history entry
//! stays for the caller.

use std::collections::BTreeSet;

use super::{
    NO_DRAIN_TAG, TagsChanged, Task, TaskHistoryEntry, outstanding_recovery_selectors,
    released_recovery_selectors,
};

/// What one history entry did to a publication-only field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicationOnlyRestore {
    /// The entry is not a `no-drain` tag edit or a system recovery release.
    Unrelated,
    /// The entry claims one of those edits but does not match the task it
    /// would restore, so the earlier meaning cannot be recovered.
    Inconsistent,
    /// The task now holds the tags or selectors from before the entry.
    Restored,
}

/// Undo `entry` on `task` when it is only a `no-drain` tag edit or a system
/// release of recovery selectors still outstanding in `history_before`.
///
/// `history_before` is the history strictly older than `entry`. A release is
/// restored only when every released selector was added by step-failure
/// recovery and is absent from the task. A tag edit is restored only when
/// its recorded after-tags are the task's current tags and the symmetric
/// difference is exactly [`NO_DRAIN_TAG`]. A tag entry whose decision cannot
/// be read is [`PublicationOnlyRestore::Unrelated`].
#[must_use]
pub fn restore_publication_only_change(
    task: &mut Task,
    entry: &TaskHistoryEntry,
    history_before: &[TaskHistoryEntry],
) -> PublicationOnlyRestore {
    if entry.by == "system"
        && let Some(released) = released_recovery_selectors(entry)
    {
        // Only what a recovery had added and nobody took over since can go
        // back; any other removal changed the task's scope.
        let outstanding = outstanding_recovery_selectors(history_before);
        if outstanding.is_none_or(|added| {
            released.iter().any(|selector| {
                !added.contains_key(selector) || task.context_files.contains(selector)
            })
        }) {
            return PublicationOnlyRestore::Inconsistent;
        }
        task.context_files.extend(released);
        return PublicationOnlyRestore::Restored;
    }
    let Ok(Some(change)) = TagsChanged::from_entry(entry) else {
        return PublicationOnlyRestore::Unrelated;
    };
    if !no_drain_only(&change) {
        return PublicationOnlyRestore::Unrelated;
    }
    if tag_set(&task.tags) != tag_set(&change.tags) {
        return PublicationOnlyRestore::Inconsistent;
    }
    task.tags = change.previous;
    PublicationOnlyRestore::Restored
}

/// Whether the tag write's only effect is to set or remove the `no-drain` hold.
fn no_drain_only(change: &TagsChanged) -> bool {
    tag_set(&change.previous)
        .symmetric_difference(&tag_set(&change.tags))
        .eq([&NO_DRAIN_TAG])
}

fn tag_set(tags: &[String]) -> BTreeSet<&str> {
    tags.iter().map(String::as_str).collect()
}

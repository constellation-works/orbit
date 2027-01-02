//! Whether a review certificate still names the task meaning it signed.
//!
//! The signed meaning includes tags and selectors. A `no-drain` hold or a
//! system release of unused recovery selectors, recorded at or after the
//! certificate was issued, is undone in memory with the same rules publication
//! authentication uses. The walk stops at the first restored state whose
//! combined digest matches. Head, verdict, task identity and every other
//! change stay outside this comparison.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{PublicationOnlyRestore, Task, restore_publication_only_change};
use orbit_types::workflow::ReviewCertificate;

use crate::app::task;
use crate::runtime::Stored;

/// Whether `certificate` still covers the tasks it names.
///
/// An immediate digest match stands. Otherwise only history entries at or
/// after `certificate.issued_at` are undone, newest first across every named
/// task. Entries older than the certificate stay in the meaning the reviewer
/// signed, including selector widening recorded before it was issued. An
/// inconsistent publication-only record fails closed.
pub(super) fn certificate_meaning_current(
    rt: &Stored,
    task: &Task,
    certificate: &ReviewCertificate,
) -> Result<bool, OrbitError> {
    let mut tasks = Vec::with_capacity(certificate.task_ids.len());
    for id in &certificate.task_ids {
        tasks.push(if id == &task.id {
            task.clone()
        } else {
            task::get_task(rt, id)?
        });
    }
    meaning_kept_since(rt, tasks, certificate.issued_at, |tasks| {
        meanings_match(tasks, certificate)
    })
}

/// Whether `matches` holds for `tasks`, or for a state of them restored by
/// undoing publication-only changes recorded at or after `since`.
pub(super) fn meaning_kept_since(
    rt: &Stored,
    mut tasks: Vec<Task>,
    since: DateTime<Utc>,
    matches: impl Fn(&[Task]) -> Result<bool, OrbitError>,
) -> Result<bool, OrbitError> {
    if matches(&tasks)? {
        return Ok(true);
    }
    let histories = tasks
        .iter()
        .map(|task| task::get_task_history(rt, &task.id))
        .collect::<Result<Vec<_>, _>>()?;
    let mut window = Vec::new();
    for (task_index, history) in histories.iter().enumerate() {
        for (history_index, entry) in history.iter().enumerate() {
            if entry.at >= since {
                window.push((entry.at, history_index, task_index));
            }
        }
    }
    window.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then(right.1.cmp(&left.1))
            .then(right.2.cmp(&left.2))
    });
    for (_, history_index, task_index) in window {
        let entry = histories[task_index][history_index].clone();
        match restore_publication_only_change(
            &mut tasks[task_index],
            &entry,
            &histories[task_index][..history_index],
        ) {
            PublicationOnlyRestore::Unrelated => {}
            PublicationOnlyRestore::Inconsistent => return Ok(false),
            PublicationOnlyRestore::Restored => {
                if matches(&tasks)? {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn meanings_match(tasks: &[Task], certificate: &ReviewCertificate) -> Result<bool, OrbitError> {
    let meanings = tasks
        .iter()
        .map(|covered| {
            let digest = orbit_automation::review::task_meaning_digest(covered)
                .map_err(orbit_automation::automation_error_to_orbit)?;
            Ok((covered.id.clone(), digest))
        })
        .collect::<Result<Vec<_>, OrbitError>>()?;
    Ok(
        orbit_automation::review::combined_task_meaning_digest(&meanings)
            .map_err(orbit_automation::automation_error_to_orbit)?
            == certificate.task_meaning_digest,
    )
}

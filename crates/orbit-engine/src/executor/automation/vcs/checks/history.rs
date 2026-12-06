//! Dispatch check history to the handoff owner or to watched tasks.

use orbit_common::OrbitError;
use orbit_types::task::TaskHistoryEntry;

use crate::context::{ReviewGate, RunLifecycle, TaskAutomationUpdate};

pub(super) enum HistoryWrite {
    Append,
    UniqueNote,
}

pub(super) fn record_check_history<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    tasks: &[String],
    handoff: Option<&str>,
    event: &str,
    note: &str,
    write: HistoryWrite,
) -> Result<(), OrbitError> {
    if let Some(handoff) = handoff {
        return host.record_handoff_landing_history(handoff, event, note);
    }
    for task in tasks {
        if matches!(write, HistoryWrite::UniqueNote)
            && host
                .get_task_history(task)?
                .iter()
                .any(|entry| entry.event == event && entry.note.as_deref() == Some(note))
        {
            continue;
        }
        host.apply_task_automation_update(
            task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(chrono::Utc::now(), "system", event)
                        .with_note(Some(note.to_string())),
                ],
                ..TaskAutomationUpdate::default()
            },
        )?;
    }
    Ok(())
}

//! The seat state file: its admission lock, read and write.

use orbit_common::OrbitError;
use orbit_common::fs::io::{create_private_dir_all, with_exclusive_file_lock};
use orbit_common::security::redaction::redact_home_dir;
use orbit_store::TaskCommitBoundary;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::model::{SeatControlRecord, SeatStateDocument};
#[cfg(feature = "test-support")]
use super::test_hook::{ADMISSION_PROBE, SEAT_CONTROL_GAP_HOOK, notify_admission_arrival};
use super::{SEAT_STATE_FILE, SEAT_STATE_SCHEMA};
use crate::app::resident::state_file::{SchemaCheck, read_versioned_json, write_pretty_json};
use crate::runtime::Base;

thread_local! {
    /// Seat state files this thread holds the admission lock on.
    static HELD_SEAT_STATE: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Records a held seat state lock for this thread until dropped.
struct HeldSeatLock;

impl HeldSeatLock {
    fn enter(path: PathBuf) -> Self {
        HELD_SEAT_STATE.with(|held| held.borrow_mut().push(path));
        Self
    }
}

impl Drop for HeldSeatLock {
    fn drop(&mut self) {
        HELD_SEAT_STATE.with(|held| {
            held.borrow_mut().pop();
        });
    }
}

/// The seat records of one workspace: the state file, its admission lock and
/// the pending seat-control decision beside it.
pub(crate) struct SeatStateStore<'a>(pub(crate) &'a Base);

impl SeatStateStore<'_> {
    pub(super) fn state_path(&self) -> PathBuf {
        self.0.shared_root().join("state").join(SEAT_STATE_FILE)
    }

    /// Run `op` as the one admission boundary for live mandates of this
    /// workspace's seats. Every path that can publish or reactivate a live
    /// mandate takes it before any task bundle lock, so the check that no
    /// other mandate is live and the publication that follows cannot
    /// interleave, and the cross-bundle scan never waits on a bundle lock
    /// held by a writer that waits on this one. Re-entrant per thread.
    pub(crate) fn hold_seat_admission<T>(
        &self,
        op: impl FnOnce() -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        #[cfg(feature = "test-support")]
        if !self.admission_held() {
            notify_admission_arrival(&self.state_path());
        }
        self.lock_seat_state(op)
    }

    pub(super) fn lock_seat_state<T>(
        &self,
        op: impl FnOnce() -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        let path = self.state_path();
        if let Some(parent) = path.parent() {
            create_private_dir_all(parent).map_err(|error| {
                OrbitError::Io(format!(
                    "create seat state dir '{}': {error}",
                    redact_home_dir(&parent.display().to_string())
                ))
            })?;
        }
        #[cfg(feature = "test-support")]
        if !self.admission_held() {
            let probe = ADMISSION_PROBE.lock().ok().and_then(|slot| {
                slot.as_ref()
                    .filter(|(key, _)| *key == path)
                    .map(|(_, probe)| probe.clone())
            });
            if let Some(probe) = probe {
                let acquired = orbit_common::fs::io::try_with_exclusive_file_lock(
                    &path,
                    "resident seats probe",
                    || Ok::<_, OrbitError>(()),
                )?;
                probe(acquired.is_none());
            }
        }
        // A seat operation can span several task commits. Release both the
        // file lock and the thread's admission marker before indexing them.
        TaskCommitBoundary::defer_boundary_actions(|| {
            let _held = HeldSeatLock::enter(path.clone());
            with_exclusive_file_lock(&path, "resident seats", op)
        })
    }

    /// Runs the test's callback between a live seat control's two effects, the
    /// mandate history and the seat record, while the seat lock is held.
    #[cfg(feature = "test-support")]
    pub(super) fn run_seat_control_gap_hook(&self) {
        let path = self.state_path();
        let hook = SEAT_CONTROL_GAP_HOOK.lock().ok().and_then(|slot| {
            slot.as_ref()
                .filter(|(key, _)| *key == path)
                .map(|(_, hook)| hook.clone())
        });
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Whether this thread holds the admission boundary for this workspace.
    pub(crate) fn admission_held(&self) -> bool {
        let path = self.state_path();
        HELD_SEAT_STATE.with(|held| held.borrow().contains(&path))
    }

    pub(super) fn read_record(&self, seat: &str) -> Result<SeatControlRecord, OrbitError> {
        let doc = self.load_state_doc()?;
        Ok(doc.seats.get(seat).cloned().unwrap_or_default())
    }

    /// Whether `seat` is paused, or `None` when it has no record yet.
    pub(super) fn recorded_pause(&self, seat: &str) -> Result<Option<bool>, OrbitError> {
        let doc = self.load_state_doc()?;
        Ok(doc.seats.get(seat).map(|record| record.paused))
    }

    pub(super) fn load_state_doc(&self) -> Result<SeatStateDocument, OrbitError> {
        read_state_doc(&self.state_path())
    }

    pub(super) fn save_state_doc(&self, doc: &SeatStateDocument) -> Result<(), OrbitError> {
        let mut to_save = doc.clone();
        to_save.schema = SEAT_STATE_SCHEMA.to_string();
        write_pretty_json(&self.state_path(), "resident seats", &to_save)
    }

    /// Clear any recorded fill failure for `seat` (best effort, e.g. on human stop).
    pub(crate) fn clear_fill_error(&self, seat: &str) {
        let result = self.lock_seat_state(|| {
            let mut doc = self.load_state_doc()?;
            if let Some(record) = doc.seats.get_mut(seat)
                && record.last_fill_error.is_some()
            {
                record.last_fill_error = None;
                self.save_state_doc(&doc)?;
            }
            Ok(())
        });
        if let Err(error) = result {
            tracing::warn!(seat, %error, "failed to clear resident seat fill error");
        }
    }
}

fn read_state_doc(path: &Path) -> Result<SeatStateDocument, OrbitError> {
    let doc = read_versioned_json(
        path,
        "resident seat state",
        SchemaCheck {
            expected: SEAT_STATE_SCHEMA,
            allow_empty: true,
        },
        |doc: &SeatStateDocument| doc.schema.as_str(),
    )?;
    Ok(doc.unwrap_or_else(|| SeatStateDocument {
        schema: SEAT_STATE_SCHEMA.to_string(),
        seats: BTreeMap::new(),
    }))
}

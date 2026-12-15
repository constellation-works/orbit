//! The seat state file: its admission lock, read and write.

use orbit_common::OrbitError;
use orbit_common::fs::io::{
    atomic_write_text, create_private_dir_all, open_read_only_no_follow, with_exclusive_file_lock,
};
use orbit_common::security::redaction::redact_home_dir;
use orbit_types::task::TaskArtifact;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::keeper;
use super::model::{ResidentSeats, SeatControlRecord, SeatStateDocument};
#[cfg(feature = "test-support")]
use super::test_hook::{ADMISSION_PROBE, SEAT_CONTROL_GAP_HOOK, notify_admission_arrival};
use super::{SEAT_STATE_FILE, SEAT_STATE_SCHEMA};
use crate::app::task;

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

impl ResidentSeats<'_> {
    pub(super) fn state_path(&self) -> PathBuf {
        self.0
            .base()
            .shared_root()
            .join("state")
            .join(SEAT_STATE_FILE)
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
        let _held = HeldSeatLock::enter(path.clone());
        with_exclusive_file_lock(&path, "resident seats", op)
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

    pub(super) fn load_state_doc(&self) -> Result<SeatStateDocument, OrbitError> {
        read_state_doc(&self.state_path())
    }

    pub(super) fn save_state_doc(&self, doc: &SeatStateDocument) -> Result<(), OrbitError> {
        let mut to_save = doc.clone();
        to_save.schema = SEAT_STATE_SCHEMA.to_string();
        let path = self.state_path();
        let content = serde_json::to_string_pretty(&to_save)
            .map_err(|error| OrbitError::Execution(format!("serialize resident seats: {error}")))?;
        atomic_write_text(&path, &format!("{content}\n")).map_err(|error| {
            OrbitError::Io(format!(
                "write '{}': {error}",
                redact_home_dir(&path.display().to_string())
            ))
        })
    }

    /// Whether the shift keeper opened this mandate. The mandate row carries
    /// the keeper until a deadline narrowing rewrites it under that writer,
    /// so the opening row the keeper wrote alongside it is read too.
    pub(super) fn keeper_opened(&self, task_id: &str, mandate: &TaskArtifact) -> bool {
        let by_keeper = |artifact: &TaskArtifact| {
            artifact.created_by.as_deref() == Some(keeper::RESIDENT_SHIFT_KEEPER)
        };
        by_keeper(mandate)
            || matches!(
                task::get_task_artifact(
                    self.0.stored(),
                    task_id,
                    keeper::RESIDENT_KEEPER_OPENING_ARTIFACT,
                ),
                Ok(Some(opening)) if by_keeper(&opening)
            )
    }
}

fn read_state_doc(path: &Path) -> Result<SeatStateDocument, OrbitError> {
    let mut raw = String::new();
    match open_read_only_no_follow(path).and_then(|mut file| file.read_to_string(&mut raw)) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SeatStateDocument {
                schema: SEAT_STATE_SCHEMA.to_string(),
                seats: BTreeMap::new(),
            });
        }
        Err(error) => {
            return Err(OrbitError::Io(format!(
                "read '{}': {error}",
                redact_home_dir(&path.display().to_string())
            )));
        }
    }
    let doc: SeatStateDocument = serde_json::from_str(&raw).map_err(|error| {
        OrbitError::Execution(format!(
            "invalid resident seat state '{}': {error}",
            redact_home_dir(&path.display().to_string())
        ))
    })?;
    if !doc.schema.is_empty() && doc.schema != SEAT_STATE_SCHEMA {
        return Err(OrbitError::Execution(format!(
            "unsupported resident seat state schema '{}' in '{}'",
            doc.schema,
            redact_home_dir(&path.display().to_string())
        )));
    }
    Ok(doc)
}

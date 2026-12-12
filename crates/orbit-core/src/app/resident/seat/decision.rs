//! Durable decision for a seat pause or resume that also moves a live mandate.
//!
//! The decision file is committed before either live effect. Replaying it
//! appends the mandate history at most once, then publishes
//! `resident-seats.json` with `control_decision_id`. A failed seat publication
//! leaves the decision; the next read or the same control completes it.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::fs::io::{atomic_write_text, open_read_only_no_follow};
use orbit_common::security::redaction::redact_home_dir;
use orbit_types::workflow::{RESIDENT_MANDATE_ARTIFACT, ResidentMandate};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::ResidentSeats;
use crate::app::resident::control::{
    RecordedMandateControl, ResidentControlAction, ResidentControlState,
};
use crate::app::task;

/// Schema identifier of `state/resident-seat-control.json`.
const DECISION_SCHEMA: &str = "resident.seat-control/v1";

/// One in-flight seat control for this workspace. The seat lock admits only
/// one, so a single record is the commit point.
const DECISION_FILE: &str = "resident-seat-control.json";

/// Who writes one seat control, as the seat layer resolved it.
#[derive(Debug, Clone, Copy)]
pub(super) struct SeatControlWriter<'a> {
    /// The write label the decision and its history entry carry.
    pub(super) by: &'a str,
    /// Whether a person typed the control rather than an automation actor.
    pub(super) human_actor: bool,
    /// The session that acted, when the caller named one.
    pub(super) by_session: Option<&'a str>,
}

/// The committed pause or resume that both stores replay.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SeatControlDecision {
    schema: String,
    pub(super) id: String,
    pub(super) seat: String,
    pub(super) action: ResidentControlAction,
    pub(super) task_id: String,
    pub(super) reason: String,
    pub(super) by: String,
    #[serde(default)]
    pub(super) human_actor: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) by_session: Option<String>,
    pub(super) at: DateTime<Utc>,
}

impl SeatControlDecision {
    pub(super) fn new(
        seat: &str,
        action: ResidentControlAction,
        task_id: &str,
        reason: &str,
        writer: SeatControlWriter<'_>,
        at: DateTime<Utc>,
    ) -> Result<Self, OrbitError> {
        let nonce = getrandom::u64()
            .map_err(|error| OrbitError::Execution(format!("seat control decision id: {error}")))?;
        Ok(Self {
            schema: DECISION_SCHEMA.to_string(),
            id: format!("scd-{nonce:016x}"),
            seat: seat.to_string(),
            action,
            task_id: task_id.to_string(),
            reason: reason.to_string(),
            by: writer.by.to_string(),
            human_actor: writer.human_actor,
            by_session: writer.by_session.map(str::to_string),
            at,
        })
    }

    /// Wire object `pause_seat` and `resume_seat` return once the decision
    /// has been applied, including when a later call only finishes it.
    pub(super) fn response_value(&self) -> serde_json::Value {
        let state = if self.action == ResidentControlAction::Pause {
            "paused"
        } else {
            "active"
        };
        json!({
            "seat": self.seat,
            "task_id": self.task_id,
            "action": self.action,
            "state": state,
            "effective_at": self.at,
            "by": self.by,
        })
    }
}

impl ResidentSeats<'_> {
    /// Finish a committed decision before seat or mandate state is exposed.
    ///
    /// Callers that already hold the seat lock re-enter it. The decision file
    /// is removed only after `resident-seats.json` records its id.
    pub(crate) fn finish_pending_seat_control(
        &self,
    ) -> Result<Option<SeatControlDecision>, OrbitError> {
        if !self.recovery_applies() {
            return Ok(None);
        }
        // A writer commits the decision while holding the lock and finishes it
        // before releasing it. If it appears after this check, that writer
        // finishes it, or a later read recovers it if the writer fails.
        // Check only existence here: parsing and replay stay under the lock.
        match fs::symlink_metadata(self.decision_path()) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(OrbitError::Io(format!(
                    "inspect '{}': {error}",
                    redact_home_dir(&self.decision_path().display().to_string())
                )));
            }
        }
        self.lock_seat_state(|| self.finish_pending_while_locked())
    }

    /// Finish the decision. The caller holds the seat lock.
    pub(super) fn finish_pending_while_locked(
        &self,
    ) -> Result<Option<SeatControlDecision>, OrbitError> {
        let Some(decision) = self.load_decision()? else {
            return Ok(None);
        };
        let doc = self.load_state_doc()?;
        let applied = doc
            .seats
            .get(&decision.seat)
            .and_then(|record| record.control_decision_id.as_deref())
            == Some(decision.id.as_str());
        if applied {
            self.remove_decision()?;
            return Ok(Some(decision));
        }
        self.apply_decision(&decision)?;
        Ok(Some(decision))
    }

    /// Commit `decision` before either live effect. The caller holds the seat lock.
    pub(super) fn commit_decision(&self, decision: &SeatControlDecision) -> Result<(), OrbitError> {
        let path = self.decision_path();
        let content = serde_json::to_string_pretty(decision).map_err(|error| {
            OrbitError::Execution(format!("serialize seat control decision: {error}"))
        })?;
        write_decision(&path, &content)
    }

    /// Replay the mandate once and publish the seat record. The caller holds
    /// the seat lock. A seat-publication failure leaves the decision file.
    pub(super) fn apply_decision(&self, decision: &SeatControlDecision) -> Result<(), OrbitError> {
        let overtaken = self.replay_recorded_mandate(&RecordedMandateControl {
            task_id: decision.task_id.clone(),
            action: decision.action,
            reason: decision.reason.clone(),
            writer: decision.by.clone(),
            human_actor: decision.human_actor,
            by_session: decision.by_session.clone(),
            decision_id: decision.id.clone(),
            at: decision.at,
        })?;
        #[cfg(feature = "test-support")]
        self.run_seat_control_gap_hook();
        let mut doc = self.load_state_doc()?;
        let record = doc.seats.entry(decision.seat.clone()).or_default();
        // A newer direct pause or resume decides the seat's flag; the older
        // decision only settles. The seat then agrees with the mandate and a
        // cycle is blocked exactly while the newer control pauses it.
        if let Some(state @ (ResidentControlState::Active | ResidentControlState::Paused)) =
            overtaken
        {
            record.paused = state == ResidentControlState::Paused;
        } else {
            match decision.action {
                ResidentControlAction::Pause => {
                    record.paused = true;
                    record.paused_at = Some(decision.at);
                    record.paused_by = Some(decision.by.clone());
                    record.paused_by_session = decision.by_session.clone();
                    record.paused_reason = Some(decision.reason.clone());
                    record.last_fill_error = None;
                }
                ResidentControlAction::Resume => {
                    record.paused = false;
                    record.resumed_at = Some(decision.at);
                    record.resumed_by = Some(decision.by.clone());
                    record.resumed_by_session = decision.by_session.clone();
                    record.resumed_reason = Some(decision.reason.clone());
                }
                other => {
                    return Err(OrbitError::Execution(format!(
                        "seat control decision {} cannot apply `{}`",
                        decision.id,
                        other.as_str()
                    )));
                }
            }
        }
        record.control_decision_id = Some(decision.id.clone());
        self.save_state_doc(&doc)?;
        self.remove_decision()?;
        Ok(())
    }

    /// Finish a committed decision for `task_id` when it names this
    /// workspace's configured seat. Other mandates are left alone.
    pub(crate) fn recover_seat_control_for_task(&self, task_id: &str) -> Result<(), OrbitError> {
        if self.configured_seat_of_task(task_id)?.is_none() {
            return Ok(());
        }
        self.finish_pending_seat_control()?;
        Ok(())
    }

    /// Whether `task_id`'s seat record is paused, after the caller has
    /// recovered. A mandate with no seat in this workspace is not paused here.
    pub(crate) fn task_seat_is_paused(&self, task_id: &str) -> Result<bool, OrbitError> {
        let Some(seat) = self.configured_seat_of_task(task_id)? else {
            return Ok(false);
        };
        Ok(self.read_record(&seat)?.paused)
    }

    fn decision_path(&self) -> PathBuf {
        self.0
            .base()
            .shared_root()
            .join("state")
            .join(DECISION_FILE)
    }

    /// Whether this runtime may finish a committed decision. A replica or a
    /// write-free handle only reads the files that are already published.
    fn recovery_applies(&self) -> bool {
        if self.0.base().role().is_replica() || self.0.stored().is_write_free() {
            return false;
        }
        !self.0.host().current_resident_seats().seats.is_empty() || self.decision_path().is_file()
    }

    fn configured_seat_of_task(&self, task_id: &str) -> Result<Option<String>, OrbitError> {
        let Some(artifact) =
            task::get_task_artifact(self.0.stored(), task_id, RESIDENT_MANDATE_ARTIFACT)?
        else {
            return Ok(None);
        };
        let Ok(mandate) = ResidentMandate::parse(&artifact.content) else {
            return Ok(None);
        };
        let Some(seat) = mandate
            .seat
            .as_deref()
            .map(str::trim)
            .filter(|seat| !seat.is_empty())
        else {
            return Ok(None);
        };
        let settings = self.0.host().current_resident_seats();
        let Some(configured) = self.seat_for_workspace(&settings)? else {
            return Ok(None);
        };
        if configured.seat != seat {
            return Ok(None);
        }
        Ok(Some(configured.seat))
    }

    fn load_decision(&self) -> Result<Option<SeatControlDecision>, OrbitError> {
        read_decision(&self.decision_path())
    }

    fn remove_decision(&self) -> Result<(), OrbitError> {
        let path = self.decision_path();
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(OrbitError::Io(format!(
                "remove '{}': {error}",
                redact_home_dir(&path.display().to_string())
            ))),
        }
    }
}

fn write_decision(path: &Path, content: &str) -> Result<(), OrbitError> {
    atomic_write_text(path, &format!("{content}\n")).map_err(|error| {
        OrbitError::Io(format!(
            "write '{}': {error}",
            redact_home_dir(&path.display().to_string())
        ))
    })
}

fn read_decision(path: &Path) -> Result<Option<SeatControlDecision>, OrbitError> {
    let mut raw = String::new();
    match open_read_only_no_follow(path).and_then(|mut file| file.read_to_string(&mut raw)) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(OrbitError::Io(format!(
                "read '{}': {error}",
                redact_home_dir(&path.display().to_string())
            )));
        }
    }
    let decision: SeatControlDecision = serde_json::from_str(&raw).map_err(|error| {
        OrbitError::Execution(format!(
            "invalid resident seat control '{}': {error}",
            redact_home_dir(&path.display().to_string())
        ))
    })?;
    if decision.schema != DECISION_SCHEMA {
        return Err(OrbitError::Execution(format!(
            "unsupported resident seat control schema '{}' in '{}'",
            decision.schema,
            redact_home_dir(&path.display().to_string())
        )));
    }
    Ok(Some(decision))
}

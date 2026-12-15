//! Seat pause, resume and fill-error control, and workspace alias matching.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_registry::workspace_registry::{
    find_workspace_by_id, load_registry_from_read_only, registry_path_for,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::decision::{self, SeatControlWriter};
use super::model::{ConfiguredSeat, ResidentSeats};
use super::status::active_human_stop;
#[cfg(feature = "test-support")]
use super::test_hook::{notify_admission_arrival, take_injected_mandate_control_failure};
use crate::app::resident::control::{ResidentChannelCaller, ResidentControlAction};
use crate::app::resident::mandate::ResidentMandateState;

impl ResidentSeats<'_> {
    /// Pause a seat (stops the keeper opening its next shift, and pauses any
    /// active live mandate on the seat). The session that acted is recorded
    /// on the mandate's control entry, or on the seat record when no mandate
    /// is live.
    pub(crate) fn pause_seat(
        &self,
        caller: &ResidentChannelCaller,
        seat: &ConfiguredSeat,
        reason: &str,
        by_session: Option<&str>,
    ) -> Result<Value, OrbitError> {
        self.0.stored().ensure_coordination_task_write_permitted()?;
        let writer = self
            .0
            .base()
            .actor()
            .resolve_write_label(caller.agent.as_deref(), caller.model.as_deref())?;
        let now = Utc::now();
        // The seat lock covers the decision, the mandate history and the seat
        // record. A live mandate moves only from a decision committed before
        // either effect; a failed seat publication leaves that decision for
        // the next read or the same pause to finish once.
        #[cfg(feature = "test-support")]
        if !self.admission_held() {
            notify_admission_arrival(&self.state_path());
        }
        self.lock_seat_state(|| {
            // A newer direct control can overtake the recovered decision.
            // Only reuse its response if recovery left the requested state;
            // otherwise admit this request as a fresh control below.
            if let Some(done) = self.finish_pending_while_locked()?
                && done.action == ResidentControlAction::Pause
                && done.seat == seat.seat
                && self.load_state_doc()?.seats.get(&seat.seat).is_some_and(|record| record.paused)
            {
                return Ok(done.response_value());
            }
            let mut doc = self.load_state_doc()?;
            let scan = self.scan_seat_mandates(&seat.seat, None)?;
            let live_active = scan
                .live
                .as_ref()
                .filter(|entry| entry.state == ResidentMandateState::Active)
                .map(|entry| entry.task_id.clone());
            let already_paused = doc
                .seats
                .get(&seat.seat)
                .is_some_and(|record| record.paused);
            if already_paused && live_active.is_none() {
                return Err(OrbitError::PolicyDenied(format!(
                    "resident_control_refused: `pause` does not apply to an already paused seat ({})",
                    seat.seat
                )));
            }
            if let Some(task_id) = live_active {
                return self.commit_live_seat_control(
                    seat,
                    &task_id,
                    ResidentControlAction::Pause,
                    reason,
                    self.seat_control_writer(&writer, by_session),
                    now,
                );
            }
            let record = doc.seats.entry(seat.seat.clone()).or_default();
            record.paused = true;
            record.paused_at = Some(now);
            record.paused_by = Some(writer.clone());
            record.paused_by_session = by_session.map(str::to_string);
            record.paused_reason = Some(reason.to_string());
            record.last_fill_error = None;
            self.save_state_doc(&doc)?;
            Ok(json!({
                "seat": seat.seat,
                "task_id": scan.live.map(|entry| entry.task_id),
                "action": ResidentControlAction::Pause,
                "state": "paused",
                "effective_at": now,
                "by": writer,
            }))
        })
    }

    /// Resume a paused or stopped seat (lifts the pause or human-stop block,
    /// and resumes any paused live mandate on the seat). The session that
    /// acted is recorded as `pause_seat` records it.
    pub(crate) fn resume_seat(
        &self,
        caller: &ResidentChannelCaller,
        seat: &ConfiguredSeat,
        reason: &str,
        by_session: Option<&str>,
    ) -> Result<Value, OrbitError> {
        self.0.stored().ensure_coordination_task_write_permitted()?;
        let writer = self
            .0
            .base()
            .actor()
            .resolve_write_label(caller.agent.as_deref(), caller.model.as_deref())?;
        let now = Utc::now();
        // Same decision as `pause_seat` when a paused live mandate moves.
        // Resuming a stopped seat with no live mandate is one seat-record write.
        #[cfg(feature = "test-support")]
        if !self.admission_held() {
            notify_admission_arrival(&self.state_path());
        }
        self.lock_seat_state(|| {
            // As with pause, an overtaken decision is not a successful retry
            // unless the recovered seat actually has the requested state.
            if let Some(done) = self.finish_pending_while_locked()?
                && done.action == ResidentControlAction::Resume
                && done.seat == seat.seat
                && self.load_state_doc()?.seats.get(&seat.seat).is_some_and(|record| !record.paused)
            {
                return Ok(done.response_value());
            }
            let mut doc = self.load_state_doc()?;
            let scan = self.scan_seat_mandates(&seat.seat, None)?;
            let live_paused = scan
                .live
                .as_ref()
                .filter(|entry| entry.state == ResidentMandateState::Paused)
                .map(|entry| entry.task_id.clone());
            let current = doc.seats.get(&seat.seat).cloned().unwrap_or_default();
            let stopped_mandate = active_human_stop(&scan.latest, &current)
                .map(|(entry, _, _)| entry.task_id.clone());
            if !current.paused && stopped_mandate.is_none() && live_paused.is_none() {
                return Err(OrbitError::PolicyDenied(format!(
                    "resident_control_refused: `resume` applies only to a paused or stopped seat ({})",
                    seat.seat
                )));
            }
            if let Some(task_id) = live_paused {
                return self.commit_live_seat_control(
                    seat,
                    &task_id,
                    ResidentControlAction::Resume,
                    reason,
                    self.seat_control_writer(&writer, by_session),
                    now,
                );
            }
            let record = doc.seats.entry(seat.seat.clone()).or_default();
            record.paused = false;
            record.resumed_at = Some(now);
            record.resumed_by = Some(writer.clone());
            record.resumed_by_session = by_session.map(str::to_string);
            record.resumed_reason = Some(reason.to_string());
            if let Some(mandate_id) = stopped_mandate {
                record.resumed_after_mandate_id = Some(mandate_id);
            }
            self.save_state_doc(&doc)?;
            Ok(json!({
                "seat": seat.seat,
                "task_id": scan.live.map(|entry| entry.task_id),
                "action": ResidentControlAction::Resume,
                "state": "active",
                "effective_at": now,
                "by": writer,
            }))
        })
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

    /// Commit a decision, then replay the live mandate and publish the seat
    /// record. The caller holds the seat lock. A failure before the decision
    /// is committed leaves both stores unchanged.
    pub(super) fn commit_live_seat_control(
        &self,
        seat: &ConfiguredSeat,
        task_id: &str,
        action: ResidentControlAction,
        reason: &str,
        writer: SeatControlWriter<'_>,
        at: DateTime<Utc>,
    ) -> Result<Value, OrbitError> {
        let decision =
            decision::SeatControlDecision::new(&seat.seat, action, task_id, reason, writer, at)?;
        self.commit_decision(&decision)?;
        #[cfg(feature = "test-support")]
        if let Some(error) = take_injected_mandate_control_failure() {
            return Err(error);
        }
        self.apply_decision(&decision)?;
        Ok(decision.response_value())
    }

    /// The writer of a seat control: its label, whether a person typed it,
    /// and the session that acted.
    pub(super) fn seat_control_writer<'a>(
        &self,
        writer: &'a str,
        by_session: Option<&'a str>,
    ) -> SeatControlWriter<'a> {
        SeatControlWriter {
            by: writer,
            human_actor: self.0.base().actor().kind == crate::runtime::context::ActorKind::Human
                && !orbit_types::identity::is_automation_actor(writer),
            by_session,
        }
    }

    pub(super) fn matches_current_workspace(&self, seat: &str) -> Result<bool, OrbitError> {
        Ok(self.current_workspace_aliases()?.contains(seat))
    }

    pub(super) fn current_workspace_aliases(&self) -> Result<BTreeSet<String>, OrbitError> {
        let mut aliases = BTreeSet::new();
        let label = self.0.base().workspace_label();
        if !label.is_empty() {
            aliases.insert(label);
        }
        if let Ok(id) = self.0.base().workspace_id() {
            aliases.insert(id.clone());
            let registry_path = registry_path_for(&self.0.base().global_root());
            if registry_path.exists()
                && let Ok(loaded) = load_registry_from_read_only(&registry_path)
                && let Some(workspace) = find_workspace_by_id(&loaded.registry, &id)
            {
                aliases.insert(workspace.name.clone());
            }
        }
        Ok(aliases)
    }
}

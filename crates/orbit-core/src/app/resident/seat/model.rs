//! Seat value types: configured seats, persisted seat state and status projections.

use chrono::{DateTime, NaiveTime, TimeZone, Utc};
use orbit_types::workflow::{ResidentMandate, ResidentRight};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::state::SeatStateStore;
use super::status::local_instant_for_date;
use crate::app::resident::control::ResidentControlEntry;
use crate::app::resident::mandate::ResidentMandateState;
use crate::runtime::Run;

/// One configured seat in workspace-name order with its staggered start time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConfiguredSeat {
    pub(crate) seat: String,
    pub(crate) crew: String,
    pub(crate) start_hm: (u8, u8),
}

impl ConfiguredSeat {
    /// Formatted `HH:MM` start time for this seat after stagger.
    pub(crate) fn start_label(&self) -> String {
        format!("{:02}:{:02}", self.start_hm.0, self.start_hm.1)
    }

    /// `(today_start, tomorrow_start)` in UTC for `now_utc` in timezone `tz`.
    pub(crate) fn shift_window<Tz: TimeZone>(
        &self,
        tz: &Tz,
        now_utc: DateTime<Utc>,
    ) -> (DateTime<Utc>, DateTime<Utc>) {
        let now_local = now_utc.with_timezone(tz);
        let today = now_local.date_naive();
        let tomorrow = today.succ_opt().unwrap_or(today);
        let time =
            NaiveTime::from_hms_opt(u32::from(self.start_hm.0), u32::from(self.start_hm.1), 0)
                .unwrap_or_default();
        let today_start = local_instant_for_date(tz, today, time);
        let tomorrow_start = local_instant_for_date(tz, tomorrow, time);
        (today_start, tomorrow_start)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct SeatStateDocument {
    pub(super) schema: String,
    #[serde(default)]
    pub(super) seats: BTreeMap<String, SeatControlRecord>,
}

/// Persisted per-seat control and fill-error state.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SeatControlRecord {
    #[serde(default)]
    pub(crate) paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) paused_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) paused_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) paused_by_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) paused_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) resumed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) resumed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) resumed_by_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) resumed_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) resumed_after_mandate_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_fill_error: Option<SeatFillError>,
    /// Keeper opening whose grant and opening audit finished. A live keeper
    /// mandate with another id still needs recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) opened_task_id: Option<String>,
    /// Default-rights step that finished for a keeper opening whose audit has
    /// not been recorded. An observe-only step leaves no history event, so
    /// this is the only proof it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) completed_grant: Option<SeatCompletedGrant>,
    /// Seat-control decision already published into this record. A decision
    /// file with the same id is complete and is only removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) control_decision_id: Option<String>,
}

impl SeatControlRecord {
    /// Record a pause by `by` at `at`, clearing any fill failure.
    pub(super) fn apply_pause(
        &mut self,
        at: DateTime<Utc>,
        by: &str,
        by_session: Option<&str>,
        reason: &str,
    ) {
        self.paused = true;
        self.paused_at = Some(at);
        self.paused_by = Some(by.to_string());
        self.paused_by_session = by_session.map(str::to_string);
        self.paused_reason = Some(reason.to_string());
        self.last_fill_error = None;
    }

    /// Record a resume by `by` at `at`.
    pub(super) fn apply_resume(
        &mut self,
        at: DateTime<Utc>,
        by: &str,
        by_session: Option<&str>,
        reason: &str,
    ) {
        self.paused = false;
        self.resumed_at = Some(at);
        self.resumed_by = Some(by.to_string());
        self.resumed_by_session = by_session.map(str::to_string);
        self.resumed_reason = Some(reason.to_string());
    }
}

/// Outcome of a finished default-rights step, kept until the opening audit
/// lands so a retry reports the original rights and authority revision.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SeatCompletedGrant {
    pub(crate) task_id: String,
    pub(crate) rights: Vec<ResidentRight>,
    pub(crate) authority_revision: u64,
}

/// Recorded keeper failure when trying to open a shift for a seat.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SeatFillError {
    pub(crate) since: DateTime<Utc>,
    pub(crate) last_attempt_at: DateTime<Utc>,
    pub(crate) reason: String,
    pub(crate) crew: String,
}

/// Summary of one mandate carrying a matching `seat`.
#[derive(Debug, Clone)]
pub(in crate::app::resident) struct SeatMandateEntry {
    pub(in crate::app::resident) task_id: String,
    pub(in crate::app::resident) created_at: DateTime<Utc>,
    pub(in crate::app::resident) state: ResidentMandateState,
    pub(in crate::app::resident) mandate: ResidentMandate,
    pub(in crate::app::resident) human_stop: Option<(ResidentControlEntry, DateTime<Utc>)>,
    pub(in crate::app::resident) handoff_pending: bool,
    /// The shift keeper opened this mandate, even after a later edit rewrote it.
    pub(in crate::app::resident) keeper_opened: bool,
}

/// Scanned mandates for one seat in the workspace task store.
#[derive(Debug, Clone, Default)]
pub(in crate::app::resident) struct SeatMandateScan {
    pub(in crate::app::resident) live: Option<SeatMandateEntry>,
    pub(in crate::app::resident) latest: Option<SeatMandateEntry>,
}

/// Coarse status of a configured seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SeatStatusKind {
    Filled,
    BetweenShifts,
    Paused,
    Stopped,
    FillFailed,
}

/// Unified seat status for `list`, `show`, attention, and keeper inspection.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct SeatStatus {
    pub(crate) seat: String,
    pub(crate) crew: String,
    pub(crate) shift_start: String,
    pub(crate) keeper_enabled: bool,
    pub(crate) status: SeatStatusKind,
    pub(crate) paused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
    pub(crate) task_id: Option<String>,
    pub(crate) mandate_state: Option<ResidentMandateState>,
    pub(crate) last_mandate_id: Option<String>,
    pub(crate) next_start: Option<DateTime<Utc>>,
    pub(crate) stalled: bool,
    pub(crate) stalled_reason: Option<String>,
}

impl SeatStatus {
    /// A status carrying the seat's identity and no mandate, pause or stall.
    pub(super) fn new(
        seat: &ConfiguredSeat,
        keeper_enabled: bool,
        status: SeatStatusKind,
        last_mandate_id: Option<String>,
    ) -> Self {
        Self {
            seat: seat.seat.clone(),
            crew: seat.crew.clone(),
            shift_start: seat.start_label(),
            keeper_enabled,
            status,
            paused: false,
            reason: None,
            task_id: None,
            mandate_state: None,
            last_mandate_id,
            next_start: None,
            stalled: false,
            stalled_reason: None,
        }
    }
}

/// Attention payload for a seat the keeper could not fill.
#[derive(Debug, Clone)]
pub(crate) struct SeatUnfilledStall {
    pub(crate) seat: String,
    pub(crate) crew: String,
    pub(crate) reason: String,
    pub(crate) since: DateTime<Utc>,
    pub(crate) last_attempt_at: DateTime<Utc>,
}

/// Seat operations bound to one workspace runtime.
pub(crate) struct ResidentSeats<'a>(pub(crate) &'a Run);

impl ResidentSeats<'_> {
    /// This workspace's seat records.
    pub(super) fn state(&self) -> SeatStateStore<'_> {
        SeatStateStore(self.0.base())
    }
}

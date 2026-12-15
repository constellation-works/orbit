//! Seat ownership checks, mandate scans and the seat status projection.

use chrono::{DateTime, Local, LocalResult, NaiveDate, NaiveTime, TimeDelta, TimeZone, Utc};
use orbit_common::OrbitError;
use orbit_config::{ResidentSeatSettings, parse_resident_shift_start};
use orbit_registry::workspace_registry::{
    find_checkout_by_id, find_workspace, load_registry_from_read_only, registry_path_for,
};
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{RESIDENT_MANDATE_ARTIFACT, RESIDENT_TAG, ResidentMandate};
use orbit_types::workspace::WorkspaceCheckoutRole;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::RESIDENT_SEATS_KEY;
use super::model::{
    ConfiguredSeat, ResidentSeats, SeatControlRecord, SeatMandateEntry, SeatMandateScan,
    SeatStatus, SeatStatusKind, SeatUnfilledStall,
};
use crate::app::resident::control::{
    ResidentControlAction, ResidentControlEntry, ResidentStopCause,
};
use crate::app::resident::mandate::ResidentMandateState;
use crate::app::resident::read::check_resident_mandate;
use crate::app::task;
use crate::runtime::Run;
use crate::runtime::workspace::catalog::WorkspaceScope;

impl ResidentSeats<'_> {
    /// Verify every workspace key in `seats` is owned by this host.
    pub(crate) fn validate_owned_seats(
        &self,
        seats: &BTreeMap<String, String>,
    ) -> Result<(), OrbitError> {
        for seat in seats.keys() {
            if !self.workspace_is_owned(seat)? {
                return Err(OrbitError::InvalidInput(format!(
                    "{RESIDENT_SEATS_KEY}: workspace `{seat}` is not owned by this host"
                )));
            }
        }
        Ok(())
    }

    /// Whether `seat` names a workspace owned by this host (not a replica,
    /// not checkoutless, not unknown).
    pub(crate) fn workspace_is_owned(&self, seat: &str) -> Result<bool, OrbitError> {
        let seat = seat.trim();
        if seat.is_empty() {
            return Ok(false);
        }
        let registry_path = registry_path_for(&self.0.base().global_root());
        if registry_path.exists() {
            let loaded = load_registry_from_read_only(&registry_path)?;
            if let Some(workspace) = find_workspace(&loaded.registry, seat)? {
                let owned = find_checkout_by_id(&loaded.registry, &workspace.id)
                    .is_some_and(|checkout| checkout.role != Some(WorkspaceCheckoutRole::Replica));
                return Ok(owned);
            }
        }
        if self.matches_current_workspace(seat)? {
            return Ok(!self.0.base().role().is_replica());
        }
        if let Some(catalog) = self.0.stored().workspace_catalog()
            && let Ok(targets) =
                catalog.resolve_scope(&WorkspaceScope::Selectors(vec![seat.to_string()]))
            && targets.len() == 1
            && let Ok(opened) = catalog.open_observational(&targets[0])
        {
            return Ok(!opened.base().role().is_replica());
        }
        Ok(false)
    }

    /// The configured seat belonging to this runtime's workspace, if any.
    pub(crate) fn seat_for_workspace(
        &self,
        settings: &ResidentSeatSettings,
    ) -> Result<Option<ConfiguredSeat>, OrbitError> {
        if settings.seats.is_empty() {
            return Ok(None);
        }
        let (base_hour, base_minute) = parse_resident_shift_start(&settings.shift_start)?;
        let aliases = self.current_workspace_aliases()?;
        for (index, (seat, crew)) in settings.seats.iter().enumerate() {
            if aliases.contains(seat.as_str()) {
                let hour = ((usize::from(base_hour) + index) % 24) as u8;
                return Ok(Some(ConfiguredSeat {
                    seat: seat.clone(),
                    crew: crew.clone(),
                    index,
                    start_hm: (hour, base_minute),
                }));
            }
        }
        Ok(None)
    }

    /// Resolve a configured seat name to `(target_runtime, configured_seat, settings)`.
    /// Resolves this workspace directly or another owned workspace via `workspace_catalog`.
    pub(crate) fn resolve_seat_target(
        &self,
        target: &str,
    ) -> Result<Option<(Run, ConfiguredSeat, ResidentSeatSettings)>, OrbitError> {
        let target = target.trim();
        if target.is_empty() {
            return Ok(None);
        }
        let settings = self.0.host().current_resident_seats();
        if !settings.seats.contains_key(target) {
            return Ok(None);
        }
        if let Some(seat) = self.seat_for_workspace(&settings)?
            && seat.seat == target
        {
            return Ok(Some((self.0.clone(), seat, settings)));
        }
        let Some(catalog) = self.0.stored().workspace_catalog() else {
            return Ok(None);
        };
        let targets =
            catalog.resolve_scope(&WorkspaceScope::Selectors(vec![target.to_string()]))?;
        let Some(resolved) = targets.into_iter().next() else {
            return Ok(None);
        };
        let opened = Run::open(catalog.open(&resolved)?)?;
        if opened.base().role().is_replica() {
            return Err(OrbitError::PolicyDenied(format!(
                "seat `{target}` is a replica checkout; run seat commands on its owner host"
            )));
        }
        let opened_settings = opened.host().current_resident_seats();
        let Some(seat) = ResidentSeats(&opened).seat_for_workspace(&opened_settings)? else {
            return Ok(None);
        };
        Ok(Some((opened, seat, opened_settings)))
    }

    /// Refuse creating or attaching a second live mandate for `seat`.
    pub(crate) fn ensure_seat_available(
        &self,
        seat: &str,
        exclude_task_id: Option<&str>,
    ) -> Result<(), OrbitError> {
        let seat = seat.trim();
        if !self.admission_held() {
            // The scan reads other tasks' bundles; under a bundle lock that
            // would invert the admission order, so refuse rather than wait.
            return Err(OrbitError::Execution(format!(
                "seat `{seat}` admission was not held for this write; retry it"
            )));
        }
        let scan = self.scan_seat_mandates(seat, exclude_task_id)?;
        if let Some(live) = scan.live {
            return Err(OrbitError::PolicyDenied(format!(
                "seat `{seat}` already has a live mandate ({}); only one live mandate per seat is allowed",
                live.task_id
            )));
        }
        if let Some(previous) = scan.latest.filter(|entry| entry.handoff_pending) {
            return Err(OrbitError::PolicyDenied(format!(
                "seat `{seat}` is waiting for shift {} to hand off",
                previous.task_id
            )));
        }
        Ok(())
    }

    /// Refuse a seated mandate outside the seat's own workspace. The seat's
    /// name is its workspace, and only that workspace's admission boundary
    /// and task store can judge its one live mandate.
    pub(crate) fn ensure_seat_is_this_workspace(&self, seat: &str) -> Result<(), String> {
        let seat = seat.trim();
        if self.matches_current_workspace(seat).unwrap_or(false) {
            return Ok(());
        }
        Err(format!(
            "mandate `seat` `{seat}` belongs to workspace `{seat}`; open it there, not in `{}`",
            self.0.base().workspace_label()
        ))
    }

    /// Check mandate artifact bytes before attaching to `task_id` on a `resident`-tagged task.
    pub(crate) fn ensure_seat_mandate_bytes_allowed(
        &self,
        task_id: &str,
        content: &[u8],
    ) -> Result<(), OrbitError> {
        let Ok(mandate) = ResidentMandate::parse(content) else {
            return Ok(());
        };
        let Some(seat) = mandate.seat.as_deref() else {
            return Ok(());
        };
        self.ensure_seat_is_this_workspace(seat)
            .map_err(OrbitError::PolicyDenied)?;
        self.ensure_seat_available(seat, Some(task_id))
    }

    /// Check a task's already-stored mandate artifact when adding the `resident` tag.
    pub(crate) fn ensure_stored_seat_mandate_allowed(
        &self,
        task_id: &str,
    ) -> Result<(), OrbitError> {
        let Ok(Some(artifact)) =
            task::get_task_artifact(self.0.stored(), task_id, RESIDENT_MANDATE_ARTIFACT)
        else {
            return Ok(());
        };
        self.ensure_seat_mandate_bytes_allowed(task_id, &artifact.content)
    }

    /// Status of this workspace's configured seat (if any) at `now` in local time.
    pub(crate) fn workspace_seat_status(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Option<SeatStatus>, OrbitError> {
        let settings = self.0.host().current_resident_seats();
        let Some(seat) = self.seat_for_workspace(&settings)? else {
            return Ok(None);
        };
        self.seat_status_at(&seat, settings.keeper_enabled, &Local, now)
            .map(Some)
    }

    /// Status of `seat` at `now` in timezone `tz`.
    ///
    /// A committed seat-control decision is finished under the seat lock
    /// before the paused flag and the mandate state are read, so a failed
    /// seat publication is not reported as a split pair.
    pub(crate) fn seat_status_at<Tz: TimeZone>(
        &self,
        seat: &ConfiguredSeat,
        keeper_enabled: bool,
        tz: &Tz,
        now: DateTime<Utc>,
    ) -> Result<SeatStatus, OrbitError> {
        self.finish_pending_seat_control()?;
        self.seat_status_after_recovery(seat, keeper_enabled, tz, now)
    }

    pub(super) fn seat_status_after_recovery<Tz: TimeZone>(
        &self,
        seat: &ConfiguredSeat,
        keeper_enabled: bool,
        tz: &Tz,
        now: DateTime<Utc>,
    ) -> Result<SeatStatus, OrbitError> {
        let scan = self.scan_seat_mandates(&seat.seat, None)?;
        let record = self.read_record(&seat.seat)?;
        let (today_start, tomorrow_start) = seat.shift_window(tz, now);

        if let Some(live) = scan.live.as_ref() {
            if !record.paused && self.opening_unfinished_for_read(live, &record)? {
                let failure_reason = match &record.last_fill_error {
                    Some(error) => keeper_fill_failure_reason(&seat.seat, &error.reason),
                    None => attached_opening_pending_reason(&seat.seat),
                };
                let reason = if keeper_enabled {
                    format!("{failure_reason}; retry pending next keeper tick")
                } else {
                    failure_reason
                };
                return Ok(SeatStatus {
                    seat: seat.seat.clone(),
                    crew: seat.crew.clone(),
                    shift_start: seat.start_label(),
                    keeper_enabled,
                    status: SeatStatusKind::FillFailed,
                    paused: false,
                    reason: Some(reason.clone()),
                    task_id: Some(live.task_id.clone()),
                    mandate_state: Some(live.state),
                    last_mandate_id: scan.latest.as_ref().map(|entry| entry.task_id.clone()),
                    next_start: None,
                    stalled: true,
                    stalled_reason: Some(reason),
                });
            }
            return Ok(SeatStatus {
                seat: seat.seat.clone(),
                crew: seat.crew.clone(),
                shift_start: seat.start_label(),
                keeper_enabled,
                status: SeatStatusKind::Filled,
                paused: record.paused,
                reason: record.paused.then(|| {
                    format_seat_pause_reason(
                        record.paused_by.as_deref(),
                        record.paused_reason.as_deref(),
                    )
                }),
                task_id: Some(live.task_id.clone()),
                mandate_state: Some(live.state),
                last_mandate_id: scan.latest.as_ref().map(|entry| entry.task_id.clone()),
                next_start: live.mandate.deadline,
                stalled: false,
                stalled_reason: None,
            });
        }

        let last_mandate_id = scan.latest.as_ref().map(|entry| entry.task_id.clone());
        // An ended shift whose assignment has not settled keeps the keeper from
        // opening the seat, so a due seat is waiting on it, not on a tick.
        let handoff_pending = scan
            .latest
            .as_ref()
            .filter(|entry| entry.handoff_pending)
            .map(|entry| entry.task_id.clone());
        if record.paused {
            return Ok(SeatStatus {
                seat: seat.seat.clone(),
                crew: seat.crew.clone(),
                shift_start: seat.start_label(),
                keeper_enabled,
                status: SeatStatusKind::Paused,
                paused: true,
                reason: Some(format_seat_pause_reason(
                    record.paused_by.as_deref(),
                    record.paused_reason.as_deref(),
                )),
                task_id: None,
                mandate_state: None,
                last_mandate_id,
                next_start: None,
                stalled: false,
                stalled_reason: None,
            });
        }

        if let Some((latest, entry, _stopped_at)) = active_human_stop(&scan.latest, &record) {
            return Ok(SeatStatus {
                seat: seat.seat.clone(),
                crew: seat.crew.clone(),
                shift_start: seat.start_label(),
                keeper_enabled,
                status: SeatStatusKind::Stopped,
                paused: false,
                reason: Some(format!(
                    "stopped by {} on {}: {}",
                    entry.by, latest.task_id, entry.reason
                )),
                task_id: None,
                mandate_state: None,
                last_mandate_id,
                next_start: None,
                stalled: false,
                stalled_reason: None,
            });
        }

        if keeper_enabled && let Some(fill_error) = &record.last_fill_error {
            let failure_reason = keeper_fill_failure_reason(&seat.seat, &fill_error.reason);
            let next_start = next_between_shifts_start(
                &scan.latest,
                &record,
                today_start,
                tomorrow_start,
                now,
                keeper_enabled,
            );
            let reason = if next_start.is_none() {
                match &handoff_pending {
                    Some(previous) => {
                        format!("{failure_reason}; {}", waiting_for_handoff(previous))
                    }
                    None => format!("{failure_reason}; retry pending next keeper tick"),
                }
            } else {
                failure_reason
            };
            return Ok(SeatStatus {
                seat: seat.seat.clone(),
                crew: seat.crew.clone(),
                shift_start: seat.start_label(),
                keeper_enabled,
                status: SeatStatusKind::FillFailed,
                paused: false,
                reason: Some(reason.clone()),
                task_id: None,
                mandate_state: None,
                last_mandate_id,
                next_start,
                stalled: true,
                stalled_reason: Some(reason),
            });
        }

        let next_start = next_between_shifts_start(
            &scan.latest,
            &record,
            today_start,
            tomorrow_start,
            now,
            keeper_enabled,
        );
        let reason = if !keeper_enabled {
            "between shifts (resident.keeper.enabled is off)".to_string()
        } else if let Some(next) = next_start {
            format!(
                "between shifts (next shift starts at {})",
                next.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            )
        } else if let Some(previous) = &handoff_pending {
            format!("between shifts ({})", waiting_for_handoff(previous))
        } else {
            "between shifts (waiting for next keeper tick)".to_string()
        };
        Ok(SeatStatus {
            seat: seat.seat.clone(),
            crew: seat.crew.clone(),
            shift_start: seat.start_label(),
            keeper_enabled,
            status: SeatStatusKind::BetweenShifts,
            paused: false,
            reason: Some(reason),
            task_id: None,
            mandate_state: None,
            last_mandate_id,
            next_start,
            stalled: false,
            stalled_reason: None,
        })
    }

    /// `resident_stalled` attention reading for this workspace's seat when the
    /// keeper could not fill it, including an opening awaiting its grant or audit.
    pub(crate) fn unfilled_seat_stall(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Option<SeatUnfilledStall>, OrbitError> {
        if self.0.base().role().is_replica() {
            return Ok(None);
        }
        let settings = self.0.host().current_resident_seats();
        if !settings.keeper_enabled {
            return Ok(None);
        }
        let Some(seat) = self.seat_for_workspace(&settings)? else {
            return Ok(None);
        };
        let scan = self.scan_seat_mandates(&seat.seat, None)?;
        let record = self.read_record(&seat.seat)?;
        if record.paused || active_human_stop(&scan.latest, &record).is_some() {
            return Ok(None);
        }
        if let Some(live) = scan.live.as_ref() {
            if !self.opening_unfinished_for_read(live, &record)? {
                return Ok(None);
            }
            if let Some(fill_error) = &record.last_fill_error {
                return Ok(Some(SeatUnfilledStall {
                    seat: seat.seat,
                    crew: seat.crew,
                    reason: fill_error.reason.clone(),
                    since: fill_error.since,
                    last_attempt_at: fill_error.last_attempt_at,
                }));
            }
            let _ = now;
            let reason = attached_opening_pending_reason(&seat.seat);
            return Ok(Some(SeatUnfilledStall {
                seat: seat.seat,
                crew: seat.crew,
                reason,
                since: live.created_at,
                last_attempt_at: live.created_at,
            }));
        }
        let Some(fill_error) = record.last_fill_error else {
            return Ok(None);
        };
        let _ = now;
        Ok(Some(SeatUnfilledStall {
            seat: seat.seat,
            crew: seat.crew,
            reason: fill_error.reason,
            since: fill_error.since,
            last_attempt_at: fill_error.last_attempt_at,
        }))
    }

    /// Show payload for a seat name passed to `orbit resident show <seat>`.
    pub(crate) fn show_seat(
        &self,
        seat: &ConfiguredSeat,
        keeper_enabled: bool,
        now: DateTime<Utc>,
    ) -> Result<Value, OrbitError> {
        let status = self.seat_status_at(seat, keeper_enabled, &Local, now)?;
        if let Some(task_id) = &status.task_id {
            return crate::app::resident::read::show_resident_mandate(self.0, task_id);
        }
        Ok(json!({
            "seat": status.seat,
            "crew": status.crew,
            "shift_start": status.shift_start,
            "keeper_enabled": status.keeper_enabled,
            "task_id": Value::Null,
            "state": status.status,
            "state_reason": status.reason,
            "seat_status": status,
            "last_mandate_id": status.last_mandate_id,
            "next_start": status.next_start,
            "stalled": status.stalled,
            "stalled_reason": status.stalled_reason,
            "mandate": Value::Null,
        }))
    }

    pub(in crate::app::resident) fn scan_seat_mandates(
        &self,
        seat: &str,
        exclude_task_id: Option<&str>,
    ) -> Result<SeatMandateScan, OrbitError> {
        let tasks = task::list_task_metadata_with_any_tag(
            self.0.stored(),
            &BTreeSet::from([RESIDENT_TAG.to_string()]),
        )?;
        let mut live: Option<SeatMandateEntry> = None;
        let mut latest: Option<SeatMandateEntry> = None;
        for metadata in tasks {
            if !metadata.tags.iter().any(|tag| tag == RESIDENT_TAG) {
                continue;
            }
            if exclude_task_id.is_some_and(|exclude| exclude == metadata.id) {
                continue;
            }
            let Ok(Some(artifact)) =
                task::get_task_artifact(self.0.stored(), &metadata.id, RESIDENT_MANDATE_ARTIFACT)
            else {
                continue;
            };
            let Ok(mandate) = check_resident_mandate(self.0, &artifact.content) else {
                continue;
            };
            if mandate.seat.as_deref().map(str::trim) != Some(seat.trim()) {
                continue;
            }
            let keeper_opened = self.keeper_opened(&metadata.id, &artifact);
            let history = task::get_task_history(self.0.stored(), &metadata.id)?;
            let view = crate::app::resident::read::resident_view(self.0, metadata, &history)?;
            let state = view.state().0;
            let human_stop = view.control.as_ref().ok().and_then(|control| {
                control.last.as_ref().and_then(|(entry, at)| {
                    (entry.action == ResidentControlAction::Stop && !is_deadline_stop(entry))
                        .then(|| (entry.clone(), *at))
                })
            });
            let entry = SeatMandateEntry {
                task_id: view.task.id,
                created_at: view.task.created_at,
                state,
                mandate,
                human_stop,
                handoff_pending: state == ResidentMandateState::Ended
                    && !crate::app::resident::resident_mandate_ended(view.task.status)
                    && view.task.status != TaskStatus::Review,
                keeper_opened,
            };
            if entry.state.is_live()
                && live.as_ref().is_none_or(|current| {
                    (entry.created_at, &entry.task_id) > (current.created_at, &current.task_id)
                })
            {
                live = Some(entry.clone());
            }
            if latest.as_ref().is_none_or(|current| {
                (entry.created_at, &entry.task_id) > (current.created_at, &current.task_id)
            }) {
                latest = Some(entry);
            }
        }
        Ok(SeatMandateScan { live, latest })
    }
}

/// A live keeper mandate whose opening the seat record does not mark finished.
/// Readers use [`ResidentSeats::opening_unfinished_for_read`], which also
/// honors a recorded success audit for a record written before the marker existed.
pub(super) fn keeper_opening_unfinished(
    live: &SeatMandateEntry,
    record: &SeatControlRecord,
) -> bool {
    live.keeper_opened && record.opened_task_id.as_deref() != Some(live.task_id.as_str())
}

fn keeper_fill_failure_reason(seat: &str, error: &str) -> String {
    format!("keeper could not fill seat `{seat}`: {error}")
}

fn attached_opening_pending_reason(seat: &str) -> String {
    format!("keeper attached the shift for seat `{seat}` but did not finish its opening")
}

/// Whether `entry` is an automated deadline expiry stop rather than a human/manager stop.
pub(in crate::app::resident) fn is_deadline_stop(entry: &ResidentControlEntry) -> bool {
    match entry.stop_cause {
        Some(ResidentStopCause::Deadline) => true,
        None => !entry.human_actor && entry.by == "system" && entry.reason.starts_with("deadline:"),
    }
}

/// The latest mandate's human stop if it has not been lifted by a later seat resume.
pub(super) fn active_human_stop<'a>(
    latest: &'a Option<SeatMandateEntry>,
    record: &SeatControlRecord,
) -> Option<(
    &'a SeatMandateEntry,
    &'a ResidentControlEntry,
    DateTime<Utc>,
)> {
    let entry = latest.as_ref()?;
    let (stop_entry, stopped_at) = entry.human_stop.as_ref()?;
    let resumed_this = record.resumed_after_mandate_id.as_deref() == Some(entry.task_id.as_str());
    let resumed_after = record.resumed_at.is_some_and(|at| at >= *stopped_at);
    if resumed_this || resumed_after {
        None
    } else {
        Some((entry, stop_entry, *stopped_at))
    }
}

/// Whether the latest ended mandate already covered the current shift window
/// (deadline still in the future and not superseded by an explicit seat resume).
pub(super) fn covered_by_ended_shift(
    latest: &Option<SeatMandateEntry>,
    record: &SeatControlRecord,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let entry = latest.as_ref()?;
    let deadline = entry.mandate.deadline?;
    if deadline <= now {
        return None;
    }
    let resumed_this = record.resumed_after_mandate_id.as_deref() == Some(entry.task_id.as_str());
    if resumed_this {
        return None;
    }
    if let Some((_, stopped_at)) = &entry.human_stop
        && record.resumed_at.is_some_and(|at| at >= *stopped_at)
    {
        return None;
    }
    Some(deadline)
}

fn waiting_for_handoff(previous: &str) -> String {
    format!("waiting for shift {previous} to hand off")
}

fn next_between_shifts_start(
    latest: &Option<SeatMandateEntry>,
    record: &SeatControlRecord,
    today_start: DateTime<Utc>,
    tomorrow_start: DateTime<Utc>,
    now: DateTime<Utc>,
    keeper_enabled: bool,
) -> Option<DateTime<Utc>> {
    if now < today_start {
        Some(today_start)
    } else if let Some(deadline) = covered_by_ended_shift(latest, record, now) {
        Some(deadline)
    } else if keeper_enabled {
        None
    } else {
        Some(tomorrow_start)
    }
}

fn format_seat_pause_reason(by: Option<&str>, reason: Option<&str>) -> String {
    match (by, reason) {
        (Some(by), Some(reason)) => format!("paused by {by}: {reason}"),
        (Some(by), None) => format!("paused by {by}"),
        (None, Some(reason)) => format!("paused: {reason}"),
        (None, None) => "paused".to_string(),
    }
}

/// Resolve `(date, time)` in `tz` to a UTC instant, handling DST folds and
/// spring-forward gaps without panicking.
pub(super) fn local_instant_for_date<Tz: TimeZone>(
    tz: &Tz,
    date: NaiveDate,
    time: NaiveTime,
) -> DateTime<Utc> {
    let naive = date.and_time(time);
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) => dt.with_timezone(&Utc),
        LocalResult::Ambiguous(earliest, _) => earliest.with_timezone(&Utc),
        LocalResult::None => {
            for offset_min in 1..=180 {
                if let Some(candidate) = naive.checked_add_signed(TimeDelta::minutes(offset_min)) {
                    match tz.from_local_datetime(&candidate) {
                        LocalResult::Single(dt) => return dt.with_timezone(&Utc),
                        LocalResult::Ambiguous(earliest, _) => return earliest.with_timezone(&Utc),
                        LocalResult::None => {}
                    }
                }
            }
            naive.and_utc()
        }
    }
}

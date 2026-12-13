//! Standing resident seats: host ownership validation, shift schedules,
//! per-seat state (`paused`, `resumed`, fill failures), one-live-mandate
//! enforcement, and seat control/status projections.

mod decision;
mod keeper;

use chrono::{DateTime, Local, LocalResult, NaiveDate, NaiveTime, TimeDelta, TimeZone, Utc};
use orbit_common::OrbitError;
use orbit_common::fs::io::{
    atomic_write_text, create_private_dir_all, open_read_only_no_follow, with_exclusive_file_lock,
};
use orbit_common::security::redaction::redact_home_dir;
use orbit_config::{ResidentSeatSettings, parse_resident_shift_start};
use orbit_registry::workspace_registry::{
    find_checkout_by_id, find_workspace, find_workspace_by_id, load_registry_from_read_only,
    registry_path_for,
};
use orbit_types::task::{TaskArtifact, TaskStatus};
use orbit_types::workflow::{
    RESIDENT_MANDATE_ARTIFACT, RESIDENT_TAG, ResidentMandate, ResidentRight,
};
use orbit_types::workspace::WorkspaceCheckoutRole;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use super::control::{
    ResidentChannelCaller, ResidentControlAction, ResidentControlEntry, ResidentStopCause,
};
use super::mandate::ResidentMandateState;
use super::read::check_resident_mandate;
use crate::app::task;
use crate::runtime::Run;
use crate::runtime::workspace::catalog::WorkspaceScope;
use decision::SeatControlWriter;

pub use keeper::ResidentKeeperDecision;

#[cfg(feature = "test-support")]
pub use keeper::{with_next_keeper_opening_audit_interrupt, with_next_keeper_rights_grant_failure};

/// Configuration key naming standing resident seats.
pub(crate) const RESIDENT_SEATS_KEY: &str = "resident.seats";

/// Schema identifier of `state/resident-seats.json`.
const SEAT_STATE_SCHEMA: &str = "resident.seats/v1";

/// Per-workspace durable seat control and fill-error state.
const SEAT_STATE_FILE: &str = "resident-seats.json";

thread_local! {
    /// Seat state files this thread holds the admission lock on.
    static HELD_SEAT_STATE: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Where a test learns that a writer reached this workspace's seat admission
/// boundary and is about to wait for it, keyed by the seat state file.
#[cfg(feature = "test-support")]
static ADMISSION_ARRIVAL_SIGNAL: std::sync::Mutex<Option<(PathBuf, std::sync::mpsc::Sender<()>)>> =
    std::sync::Mutex::new(None);

/// Test hook immediately after the pre-lock arrival signal.
#[cfg(feature = "test-support")]
static ADMISSION_ARRIVAL_HOOK: std::sync::Mutex<Option<(PathBuf, SeatControlGapHook)>> =
    std::sync::Mutex::new(None);

/// Test hook at the actual lock attempt.
#[cfg(feature = "test-support")]
static ADMISSION_PROBE: std::sync::Mutex<Option<(PathBuf, SeatAdmissionProbe)>> =
    std::sync::Mutex::new(None);

/// A test's callback for the interval inside a live seat control, keyed by the
/// seat state file.
#[cfg(feature = "test-support")]
static SEAT_CONTROL_GAP_HOOK: std::sync::Mutex<Option<(PathBuf, SeatControlGapHook)>> =
    std::sync::Mutex::new(None);

#[cfg(feature = "test-support")]
type SeatAdmissionProbe = std::sync::Arc<dyn Fn(bool) + Send + Sync>;

#[cfg(feature = "test-support")]
type SeatControlGapHook = std::sync::Arc<dyn Fn() + Send + Sync>;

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

/// One configured seat in workspace-name order with its staggered start time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConfiguredSeat {
    pub(crate) seat: String,
    pub(crate) crew: String,
    pub(crate) index: usize,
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
    schema: String,
    #[serde(default)]
    seats: BTreeMap<String, SeatControlRecord>,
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
pub(super) struct SeatMandateEntry {
    pub(super) task_id: String,
    pub(super) created_at: DateTime<Utc>,
    pub(super) state: ResidentMandateState,
    pub(super) mandate: ResidentMandate,
    pub(super) human_stop: Option<(ResidentControlEntry, DateTime<Utc>)>,
    pub(super) handoff_pending: bool,
    /// The shift keeper opened this mandate, even after a later edit rewrote it.
    pub(super) keeper_opened: bool,
}

/// Scanned mandates for one seat in the workspace task store.
#[derive(Debug, Clone, Default)]
pub(super) struct SeatMandateScan {
    pub(super) live: Option<SeatMandateEntry>,
    pub(super) latest: Option<SeatMandateEntry>,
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
            return super::read::show_resident_mandate(self.0, task_id);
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

    pub(super) fn scan_seat_mandates(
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
            let view = super::read::resident_view(self.0, metadata, &history)?;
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
                    && !super::resident_mandate_ended(view.task.status)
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
    fn keeper_opened(&self, task_id: &str, mandate: &TaskArtifact) -> bool {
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

    /// Commit a decision, then replay the live mandate and publish the seat
    /// record. The caller holds the seat lock. A failure before the decision
    /// is committed leaves both stores unchanged.
    fn commit_live_seat_control(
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
    fn seat_control_writer<'a>(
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

    fn matches_current_workspace(&self, seat: &str) -> Result<bool, OrbitError> {
        Ok(self.current_workspace_aliases()?.contains(seat))
    }

    fn current_workspace_aliases(&self) -> Result<BTreeSet<String>, OrbitError> {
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

/// A live keeper mandate whose opening the seat record does not mark finished.
/// Readers use [`ResidentSeats::opening_unfinished_for_read`], which also
/// honors a recorded success audit for a record written before the marker existed.
fn keeper_opening_unfinished(live: &SeatMandateEntry, record: &SeatControlRecord) -> bool {
    live.keeper_opened && record.opened_task_id.as_deref() != Some(live.task_id.as_str())
}

fn keeper_fill_failure_reason(seat: &str, error: &str) -> String {
    format!("keeper could not fill seat `{seat}`: {error}")
}

fn attached_opening_pending_reason(seat: &str) -> String {
    format!("keeper attached the shift for seat `{seat}` but did not finish its opening")
}

/// Whether `entry` is an automated deadline expiry stop rather than a human/manager stop.
pub(super) fn is_deadline_stop(entry: &ResidentControlEntry) -> bool {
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

/// Resolve `(date, time)` in `tz` to a UTC instant, handling DST folds and
/// spring-forward gaps without panicking.
fn local_instant_for_date<Tz: TimeZone>(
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

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn run_resident_shift_keeper_tick_in_tz_for_test<Tz: TimeZone>(
    core: &crate::Core,
    now: DateTime<Utc>,
    tz: &Tz,
) -> Result<Option<ResidentKeeperDecision>, OrbitError> {
    ResidentSeats(core.run()?).run_keeper_tick_in_tz(now, tz)
}

/// This workspace's seat status as the `list` and `show` readers project it
/// at `now` in timezone `tz`, as JSON. `None` when it has no seat.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn resident_seat_status_in_tz_for_test<Tz: TimeZone>(
    core: &crate::Core,
    now: DateTime<Utc>,
    tz: &Tz,
) -> Result<Option<Value>, OrbitError> {
    let seats = ResidentSeats(core.run()?);
    let settings = core.host()?.current_resident_seats();
    let Some(seat) = seats.seat_for_workspace(&settings)? else {
        return Ok(None);
    };
    let status = seats.seat_status_at(&seat, settings.keeper_enabled, tz, now)?;
    serde_json::to_value(status)
        .map(Some)
        .map_err(|error| OrbitError::Execution(format!("serialize seat status: {error}")))
}

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn validate_resident_seats_owned_for_test(
    core: &crate::Core,
    seats: &BTreeMap<String, String>,
) -> Result<(), OrbitError> {
    ResidentSeats(core.run()?).validate_owned_seats(seats)
}

/// Run `op` under the seat admission boundary, as a keeper tick mid-opening
/// holds it.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn with_seat_admission_for_test<T>(
    core: &crate::Core,
    op: impl FnOnce() -> Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    ResidentSeats(core.run()?).hold_seat_admission(op)
}

#[cfg(feature = "test-support")]
fn notify_admission_arrival(state_path: &Path) {
    if let Ok(slot) = ADMISSION_ARRIVAL_SIGNAL.lock()
        && let Some((path, signal)) = slot.as_ref()
        && path == state_path
    {
        let _ = signal.send(());
    }
    let hook = ADMISSION_ARRIVAL_HOOK.lock().ok().and_then(|slot| {
        slot.as_ref()
            .filter(|(path, _)| path == state_path)
            .map(|(_, hook)| hook.clone())
    });
    if let Some(hook) = hook {
        hook();
    }
}

/// Run `operation` with `signal` notified each time a writer that does not
/// already hold this workspace's seat admission reaches it, before it waits.
///
/// The signal is cleared when `operation` returns, including on panic.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn with_seat_admission_arrival_signal_for_test<T>(
    core: &crate::Core,
    signal: std::sync::mpsc::Sender<()>,
    operation: impl FnOnce() -> T,
) -> T {
    fn set(value: Option<(PathBuf, std::sync::mpsc::Sender<()>)>) {
        if let Ok(mut slot) = ADMISSION_ARRIVAL_SIGNAL.lock() {
            *slot = value;
        }
    }
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            set(None);
        }
    }
    set(Some((
        core.base()
            .shared_root()
            .join("state")
            .join(SEAT_STATE_FILE),
        signal,
    )));
    let _clear = Clear;
    operation()
}

/// Run a hook after the admission arrival signal and before the lock attempt.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn with_seat_admission_arrival_hook_for_test<T>(
    core: &crate::Core,
    hook: impl Fn() + Send + Sync + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            if let Ok(mut slot) = ADMISSION_ARRIVAL_HOOK.lock() {
                *slot = None;
            }
        }
    }
    if let Ok(mut slot) = ADMISSION_ARRIVAL_HOOK.lock() {
        *slot = Some((
            core.base()
                .shared_root()
                .join("state")
                .join(SEAT_STATE_FILE),
            std::sync::Arc::new(hook),
        ));
    }
    let _clear = Clear;
    operation()
}

/// Observe whether an admission lock attempt encounters an existing holder.
/// The callback runs on the attempting thread before its normal acquisition.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn with_seat_admission_probe_for_test<T>(
    core: &crate::Core,
    probe: impl Fn(bool) + Send + Sync + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            if let Ok(mut slot) = ADMISSION_PROBE.lock() {
                *slot = None;
            }
        }
    }
    if let Ok(mut slot) = ADMISSION_PROBE.lock() {
        *slot = Some((
            core.base()
                .shared_root()
                .join("state")
                .join(SEAT_STATE_FILE),
            std::sync::Arc::new(probe),
        ));
    }
    let _clear = Clear;
    operation()
}

/// Run `operation` with `hook` called inside every live seat `pause` or
/// `resume`, after the mandate history is written and before the seat record
/// is published, while the seat lock is held.
///
/// The hook is cleared when `operation` returns, including on panic.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn with_seat_control_gap_hook_for_test<T>(
    core: &crate::Core,
    hook: impl Fn() + Send + Sync + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    fn set(value: Option<(PathBuf, SeatControlGapHook)>) {
        if let Ok(mut slot) = SEAT_CONTROL_GAP_HOOK.lock() {
            *slot = value;
        }
    }
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            set(None);
        }
    }
    set(Some((
        core.base()
            .shared_root()
            .join("state")
            .join(SEAT_STATE_FILE),
        std::sync::Arc::new(hook),
    )));
    let _clear = Clear;
    operation()
}

#[cfg(feature = "test-support")]
thread_local! {
    static FAIL_NEXT_MANDATE_CONTROL: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Run `operation` with the next live-mandate control a seat `pause` or
/// `resume` applies failing once, after the seat-control decision is committed
/// and before its mandate history is written.
///
/// The failure is cleared when `operation` returns, including on panic.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn with_next_seat_mandate_control_failure<T>(operation: impl FnOnce() -> T) -> T {
    FAIL_NEXT_MANDATE_CONTROL.with(|flag| flag.set(true));
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            FAIL_NEXT_MANDATE_CONTROL.with(|flag| flag.set(false));
        }
    }
    let _clear = Clear;
    operation()
}

#[cfg(feature = "test-support")]
fn take_injected_mandate_control_failure() -> Option<OrbitError> {
    FAIL_NEXT_MANDATE_CONTROL.with(|flag| {
        flag.replace(false)
            .then(|| OrbitError::Execution("injected failure applying the mandate control".into()))
    })
}

//! Test-support hooks for the seat admission boundary and live seat control.

use chrono::{DateTime, TimeZone, Utc};
use orbit_common::OrbitError;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::ResidentKeeperDecision;
use super::SEAT_STATE_FILE;
use super::model::ResidentSeats;

/// Where a test learns that a writer reached this workspace's seat admission
/// boundary and is about to wait for it, keyed by the seat state file.
static ADMISSION_ARRIVAL_SIGNAL: std::sync::Mutex<Option<(PathBuf, std::sync::mpsc::Sender<()>)>> =
    std::sync::Mutex::new(None);

/// Test hook immediately after the pre-lock arrival signal.
static ADMISSION_ARRIVAL_HOOK: std::sync::Mutex<Option<(PathBuf, SeatControlGapHook)>> =
    std::sync::Mutex::new(None);

/// Test hook at the actual lock attempt.
pub(super) static ADMISSION_PROBE: std::sync::Mutex<Option<(PathBuf, SeatAdmissionProbe)>> =
    std::sync::Mutex::new(None);

/// A test's callback for the interval inside a live seat control, keyed by the
/// seat state file.
pub(super) static SEAT_CONTROL_GAP_HOOK: std::sync::Mutex<Option<(PathBuf, SeatControlGapHook)>> =
    std::sync::Mutex::new(None);

pub(super) type SeatAdmissionProbe = std::sync::Arc<dyn Fn(bool) + Send + Sync>;

pub(super) type SeatControlGapHook = std::sync::Arc<dyn Fn() + Send + Sync>;

/// Read whether the configured seat has an unfinished opening.
#[doc(hidden)]
pub fn unfilled_seat_stall_for_test(runtime: &crate::runtime::Run) -> Result<bool, OrbitError> {
    Ok(ResidentSeats(runtime).unfilled_seat_stall()?.is_some())
}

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

#[doc(hidden)]
pub fn validate_resident_seats_owned_for_test(
    core: &crate::Core,
    seats: &BTreeMap<String, String>,
) -> Result<(), OrbitError> {
    ResidentSeats(core.run()?).validate_owned_seats(seats)
}

/// Run `op` under the seat admission boundary, as a keeper tick mid-opening
/// holds it.
#[doc(hidden)]
pub fn with_seat_admission_for_test<T>(
    core: &crate::Core,
    op: impl FnOnce() -> Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    ResidentSeats(core.run()?).hold_seat_admission(op)
}

pub(super) fn notify_admission_arrival(state_path: &Path) {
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

thread_local! {
    static FAIL_NEXT_MANDATE_CONTROL: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Run `operation` with the next live-mandate control a seat `pause` or
/// `resume` applies failing once, after the seat-control decision is committed
/// and before its mandate history is written.
///
/// The failure is cleared when `operation` returns, including on panic.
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

pub(super) fn take_injected_mandate_control_failure() -> Option<OrbitError> {
    FAIL_NEXT_MANDATE_CONTROL.with(|flag| {
        flag.replace(false)
            .then(|| OrbitError::Execution("injected failure applying the mandate control".into()))
    })
}

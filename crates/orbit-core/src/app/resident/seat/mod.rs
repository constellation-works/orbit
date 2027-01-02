//! Standing resident seats: host ownership validation, shift schedules,
//! per-seat state (`paused`, `resumed`, fill failures), one-live-mandate
//! enforcement, and seat control/status projections.

mod control;
mod decision;
mod keeper;
mod model;
mod state;
mod status;
#[cfg(feature = "test-support")]
mod test_hook;
mod workspace;

use model::{SeatCompletedGrant, SeatFillError, SeatStateDocument};
use status::{active_human_stop, covered_by_ended_shift, keeper_opening_unfinished};

pub use keeper::ResidentKeeperDecision;
pub(super) use model::SeatMandateEntry;
pub(crate) use model::{ConfiguredSeat, ResidentSeats, SeatControlRecord};
pub(super) use state::SeatStateStore;
pub(super) use status::is_deadline_stop;
pub(super) use workspace::ensure_seat_is_this_workspace;
pub(crate) use workspace::validate_owned_seats;

#[cfg(feature = "test-support")]
pub use keeper::{
    with_next_keeper_mandate_attachment_failure, with_next_keeper_opening_audit_interrupt,
    with_next_keeper_rights_grant_failure,
};
#[cfg(feature = "test-support")]
pub use test_hook::{
    resident_seat_status_in_tz_for_test, run_resident_shift_keeper_tick_in_tz_for_test,
    unfilled_seat_stall_for_test, with_next_seat_mandate_control_failure,
    with_seat_admission_arrival_hook_for_test, with_seat_admission_arrival_signal_for_test,
    with_seat_admission_for_test, with_seat_admission_probe_for_test,
    with_seat_control_gap_hook_for_test,
};

/// Configuration key naming standing resident seats.
pub(crate) const RESIDENT_SEATS_KEY: &str = "resident.seats";

/// Schema identifier of `state/resident-seats.json`.
const SEAT_STATE_SCHEMA: &str = "resident.seats/v1";

/// Per-workspace durable seat control and fill-error state.
const SEAT_STATE_FILE: &str = "resident-seats.json";

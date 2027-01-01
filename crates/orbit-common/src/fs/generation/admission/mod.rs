//! Joining an authority: compatibility admission, the v1 fallback and quiesce.

mod guard;
mod join;
mod legacy;
mod lock;
mod waiters;

pub(super) use guard::refresh_requested_for_this_process;
pub use guard::{
    GenerationGuard, Participant, ParticipantRequest, pending_switch_for_this_process,
    process_handover, process_participation,
};
pub(super) use lock::{Admission, PROBE_SETTLE, admission};
pub use lock::{ExclusiveMaintenanceGuard, acquire_exclusive_maintenance, quiesce_bound};

#[cfg(test)]
mod tests;

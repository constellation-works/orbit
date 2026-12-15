//! The resident cycle's deterministic steps: `resident_observe` takes the
//! cycle lease, recovers a dead predecessor, records the cycle's grant and
//! builds the brief; `resident_finalize` closes the cycle, synthesizing an
//! `incomplete` checkpoint when the agent wrote none, and moves the assignment
//! to review when the agent checkpointed `handoff` or the mandate was stopped.

mod begin;
mod brief;
mod finish;

pub(crate) use begin::{ResidentCycleEvent, crew_supports_continuity};
pub use begin::{begin_resident_cycle, record_resident_cycle_event_for_run};
pub(super) use brief::{resident_open_requests, synthesized_cycles};
pub(crate) use finish::{append_resident_history, synthesize_resident_checkpoint};
pub use finish::{finish_resident_cycle, resident_cycle_id};

/// How long a cycle's lease lasts: the agent step's budget plus margin.
pub const RESIDENT_CYCLE_LEASE_MINUTES: i64 = 40;

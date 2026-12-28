//! Deterministic routine evaluation, retry and overlap coordination.

mod contract;
mod core;
mod fire;
mod missed_slots;
mod pass_history;
mod report;
mod retry;
mod timing;

pub use contract::{
    AutoTaskSweepReport, ExternalMergeSweepReport, RoutineDispatch, RoutineSweepReport,
    RunOwnerLiveness, SweepOptions, SweepOutcome,
};
pub use core::{duplicate_ownership_skipped, run_sweep_core, run_sweep_core_timed};
pub use fire::record_fire_intent;
pub use pass_history::record_held_pass;
pub use timing::{
    PassTimer, PassTiming, SlowestStep, SlowestWorkspace, StepGuard, StepTiming, SweepStep,
};

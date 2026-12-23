//! Deterministic routine evaluation, retry and overlap coordination.

mod contract;
mod core;
mod fire;
mod missed_slots;
mod report;
mod retry;
mod timing;

pub use contract::{
    AutoTaskSweepReport, ExternalMergeSweepReport, RoutineDispatch, RoutineSweepReport,
    RunOwnerLiveness, SweepOptions, SweepOutcome,
};
pub use core::{duplicate_ownership_skipped, run_sweep_core, run_sweep_core_timed};
pub use fire::record_fire_intent;
pub use timing::{
    PassTimer, PassTiming, SlowestStep, SlowestWorkspace, StepGuard, StepTiming, SweepStep,
};

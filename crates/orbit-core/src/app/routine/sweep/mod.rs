//! The stateless scheduler tick [ORB-10021, ORB-12237]: what runs when the OS
//! clock invokes `orbit clock tick`.
//! It never bootstraps a workspace from the caller's cwd, isolates per-routine
//! failures into report rows, and returns `Err` only for infrastructure
//! failures (registry unreadable, store unopenable) — an unconfigured host
//! is a clean no-op, because launchd/systemd will invoke this forever.

mod dispatch;
mod provider_usage;
mod tick;
mod workspaces;

pub use orbit_automation::routines::sweep::{
    AutoTaskSweepReport, ExternalMergeSweepReport, PassTimer, PassTiming, RoutineDispatch,
    RoutineSweepReport, RunOwnerLiveness, SweepOptions, SweepOutcome,
};
pub use tick::{
    SweepContext, record_failed_pass_start, run_sweep, run_sweep_pass, run_sweep_pass_timed,
};

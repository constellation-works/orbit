//! Bounded child-process execution, process-group supervision, build-budget admission, and signal helpers; imports `error`, `fs`, `security`, and `text`.

pub mod ancestry;
pub mod backoff;
pub mod bounded;
pub mod build;
pub mod build_budget;
pub mod cpu;
pub mod identity;
pub mod jitter;
mod launch;
/// Byte-bounded capture that records when a subprocess stream exceeded its limit.
pub mod output_capture;
mod owned_child;
#[cfg(unix)]
pub mod pipe;
pub mod shell;
#[cfg(unix)]
pub mod signal;
pub mod stopped_descendants;
pub mod supervisor;

pub use backoff::{
    exponential_backoff_chrono, exponential_backoff_duration, exponential_backoff_u64,
};
pub use bounded::{
    BoundedRunError, CapturedOutput, run_bounded, run_bounded_capped,
    run_bounded_capped_complete_typed, run_bounded_capped_typed,
};
pub use launch::{Launch, RecordChild};
pub use owned_child::{OwnedChild, wait_child_exit};

#[cfg(test)]
mod tests;

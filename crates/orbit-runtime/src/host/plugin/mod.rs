//! Host plugins: the manifest-derived contributions, recorded grants,
//! install layout, and the load pass that registers them on the runtime.

pub mod backend;
#[cfg(unix)]
pub mod broker;
pub mod build_witness;
pub mod cache;
pub mod config;
pub mod content;
pub mod definitions;
pub mod discovery;
pub mod grants;
pub mod host;
pub mod paths;
mod refusal;
pub mod requirements;
pub mod sandbox_mask;
pub mod secrets;
#[cfg(unix)]
mod store_report;
mod witness_file;

use crate::host::exec::command_exec::MAX_TIMEOUT_MS;

pub use refusal::refused_claim_json;
#[cfg(unix)]
pub use store_report::{report_audit_row, report_invocation};

/// How long a caller that hands one tool call to a host waits for it in all,
/// from the first send to the last answer byte: the longest a single call may
/// run, plus 10 s of grace. `orbit.command.exec` may run for up to its
/// `MAX_TIMEOUT_MS` (600 s), longer than a plugin backend's ceiling (300 s).
/// The run broker's client and a plugin backend's host route share this one
/// wait. Time a call spends queued on the host counts against it, so a call
/// queued behind others can still pass it; it is then reported as an unknown
/// outcome while the host may still be running it.
pub const HOST_CALL_WAIT: std::time::Duration = std::time::Duration::from_millis(
    max_ms(
        MAX_TIMEOUT_MS,
        orbit_tools::plugin::PLUGIN_TIMEOUT_CEILING_MS,
    ) + 10_000,
);

const fn max_ms(a: u64, b: u64) -> u64 {
    if a > b { a } else { b }
}

#[cfg(test)]
mod tests;

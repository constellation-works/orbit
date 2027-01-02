//! Tracing subscriber setup, the log line form, trace contexts, log rotation, and audit
//! execution IDs; imports `fs` and `security`.

/// Correlation IDs shared by audit entries and callbacks on the same dispatch thread.
pub mod audit_id;
pub mod log_record;
pub mod log_rotation;
pub mod logging;
mod stderr_gate;
pub mod trace;

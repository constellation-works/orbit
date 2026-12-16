//! The delivery-authority facts a run's input JSON carries.
//!
//! Whether a delivery run may complete its task ([`run_completion`]) and
//! whether it is a claimed leaf ([`is_claimed_run`]) decide merge authority,
//! auto-fix admission, source-repair proof, hold rules and recovery. Every
//! reader asks these two functions rather than spelling the keys itself.

use serde_json::Value;

/// How far a delivery run may take its task, from the input's `completion`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunCompletion {
    /// `"done"`: the run may merge and complete the task.
    Done,
    /// `"review"`: the run stops at review.
    Review,
}

/// The run's completion mode; a missing, non-string or other value is `None`.
pub fn run_completion(input: &Value) -> Option<RunCompletion> {
    match input.get("completion").and_then(Value::as_str) {
        Some("done") => Some(RunCompletion::Done),
        Some("review") => Some(RunCompletion::Review),
        _ => None,
    }
}

/// Whether the run is a claimed leaf: true only for the JSON boolean `true`.
pub fn is_claimed_run(input: &Value) -> bool {
    input.get("claimed").and_then(Value::as_bool) == Some(true)
}

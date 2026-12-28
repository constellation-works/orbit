//! Seams for tests of the registered process-secret store.

use std::time::Duration;

use crate::security::redaction;

/// Make every secret registered with `register_process_secret` `by` older.
pub fn age_process_secrets(by: Duration) {
    redaction::age_issued_secrets(by);
}

/// Registered secret forms still held, expired or not.
pub fn process_secret_count() -> usize {
    redaction::issued_secret_count()
}

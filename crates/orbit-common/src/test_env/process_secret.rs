//! Seams for tests of the registered process-secret store.

use std::time::Duration;

/// Make every secret registered with `register_process_secret` `by` older.
pub fn age_process_secrets(by: Duration) {
    crate::security::redaction::age_issued_secrets(by);
}

/// Registered secret forms still held, expired or not.
pub fn process_secret_count() -> usize {
    crate::security::redaction::issued_secret_count()
}

//! Job names task, run and automation flows dispatch on. Run records
//! persist these strings, so their values never change.

/// The job the `pilot_warnings_held` trigger submits.
pub const ESCALATION_TRIAGE_JOB: &str = "escalation_triage_pipeline";

/// The job that verifies review-filed findings.
pub const FINDING_VERIFICATION_JOB: &str = "finding_verification_pipeline";

//! Human and structured output for `orbit doctor` (`providers`, `fs-access`,
//! `admission-receipts`, and workspace diagnostics), including severity-ordered
//! findings shown after the terminal table.

mod finding;
mod payload;
mod repair;
mod report;
mod short;

pub use finding::findings_block;
#[allow(
    unused_imports,
    reason = "unused in the integration harness, which omits the command dispatchers"
)]
pub(crate) use payload::{
    admission_receipts_payload, artifact_blobs_payload, fs_access_payload, providers_payload,
};
#[allow(
    unused_imports,
    reason = "unused in the integration harness, which omits the command dispatchers"
)]
pub(crate) use repair::push_repaired;
pub(crate) use report::report_output;
pub(crate) use short::short_report;

/// Which diagnostic rows `orbit doctor` renders.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DoctorReportFilter {
    /// Every diagnostic row.
    AllChecks,
    /// Short, actionable findings.
    Findings,
}

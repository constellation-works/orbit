//! Classification and evidence shared by failed-check readers.

/// The class of one failed hosted check, ordered so the class that decides
/// for several jobs is the greatest. [`Unknown`] records a log that could
/// not be read. It never outranks a readable job, and a set of only unknown
/// logs spends nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum CheckFailureClass {
    Unknown,
    Transient,
    Inherited,
    Flaky,
    Candidate,
    BaseSuspect,
    Inconclusive,
}

impl CheckFailureClass {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Transient => "transient",
            Self::Inherited => "inherited",
            Self::Flaky => "flaky",
            Self::Candidate => "candidate",
            Self::BaseSuspect => "base-suspect",
            Self::Inconclusive => "inconclusive",
        }
    }
}

/// One failed job, or one failed required check run outside a workflow, on
/// the pull request's head.
pub(in crate::executor::automation::vcs) struct FailedJob {
    /// The workflow run to rerun; none for a check run outside a workflow.
    pub(super) run_id: Option<u64>,
    /// The job's, or the check run's, provider identity.
    pub(super) job_id: u64,
    pub(super) label: String,
    pub(super) class: CheckFailureClass,
    pub(super) signature: String,
    pub(super) why: String,
    pub(super) excerpt: String,
    /// The moved base tip's same job succeeded. A failure that remains on a
    /// head containing that tip is then the candidate's, not the base's.
    pub(super) tip_passes: bool,
}

/// The unclassified reason for logs that could not be read, one job at a time.
pub(in crate::executor::automation::vcs::checks) fn unreadable_job_text(
    jobs: &[FailedJob],
) -> String {
    let text = jobs
        .iter()
        .filter(|job| job.class == CheckFailureClass::Unknown)
        .map(|job| format!("the log of '{}' could not be read: {}", job.label, job.why))
        .collect::<Vec<_>>()
        .join("; ");
    if text.is_empty() {
        "no readable failed-job log decided the classification".to_string()
    } else {
        text
    }
}

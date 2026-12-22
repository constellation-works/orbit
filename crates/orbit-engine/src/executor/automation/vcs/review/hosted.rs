//! Hosted checks explicitly owed by the review. These facts cannot grant a merge.

use crate::executor::automation::vcs::pr::answer::{CheckState, PullRequestStatus};

/// [ORB-15677] Where the owner-owed hosted checks stand on a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) enum OwedHostedChecks {
    /// Every named check reported an explicit success, and none is still
    /// running or finished without one.
    Passed,
    /// A named check has not reported yet, is still running, or completed
    /// without an explicit success (skipped or neutral).
    Waiting(Vec<String>),
    /// A named check failed, or its state is unreadable.
    Failed(String),
}

pub(in crate::executor::automation::vcs) struct Requirements<'a>(
    pub(in crate::executor::automation::vcs) &'a [String],
);

impl Requirements<'_> {
    /// Judge the hosted checks `names` against the pull request's status rollup.
    /// A rollup entry answers a name by its own name or as `<workflow> / <job>`,
    /// as the forge displays it. A name no entry answers has not reported yet.
    ///
    /// Only an explicit success satisfies a name: a CheckRun conclusion of
    /// `SUCCESS`, or a StatusContext state of `SUCCESS`. A completed `SKIPPED`
    /// or `NEUTRAL` conclusion is not that analysis, so the owner keeps waiting
    /// [ORB-15812]. Branch protection still classifies those conclusions as
    /// satisfied.
    pub(in crate::executor::automation::vcs) fn verify(
        &self,
        pull_request: &PullRequestStatus,
    ) -> OwedHostedChecks {
        let names = self.0;
        if names.is_empty() {
            return OwedHostedChecks::Passed;
        }
        let checks = pull_request.status_checks.as_deref().unwrap_or_default();
        let mut waiting = Vec::new();
        for name in names {
            let mut answered = false;
            let mut pending = false;
            for check in checks {
                if !check.matches_name(name) {
                    continue;
                }
                answered = true;
                match check.owed_state {
                    Some(CheckState::Passed) => {}
                    Some(CheckState::Pending) => pending = true,
                    Some(CheckState::Failed) => {
                        return OwedHostedChecks::Failed(format!("hosted check '{name}' failed"));
                    }
                    None => {
                        return OwedHostedChecks::Failed(format!(
                            "hosted check '{name}' reports an unreadable state"
                        ));
                    }
                }
            }
            if !answered || pending {
                waiting.push(name.clone());
            }
        }
        if waiting.is_empty() {
            OwedHostedChecks::Passed
        } else {
            OwedHostedChecks::Waiting(waiting)
        }
    }
}

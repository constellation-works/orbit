//! Hosted checks explicitly owed by the review. These facts cannot grant a merge.

use crate::executor::automation::vcs::pr::answer::{CheckState, PullRequestStatus, StatusCheck};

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

/// How two reads of the same head judged the review-owed hosted checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) enum OwedHostedChecksComparison {
    /// Both reads agree, returning the verdict (or the newest read reported a
    /// failure, which stops or holds the landing regardless of the earlier read).
    Agreed(OwedHostedChecks),
    /// The two reads disagreed on these review-owed check names.
    Disagreed(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SingleOwed {
    Passed,
    Pending,
    Missing,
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
        self.verify_checks(pull_request.status_checks.as_deref().unwrap_or_default())
    }

    /// Judge the hosted checks `names` against one list of check entries.
    pub(in crate::executor::automation::vcs) fn verify_checks(
        &self,
        checks: &[StatusCheck],
    ) -> OwedHostedChecks {
        let names = self.0;
        if names.is_empty() {
            return OwedHostedChecks::Passed;
        }
        let mut waiting = Vec::new();
        for name in names {
            match verify_one(name, checks) {
                SingleOwed::Passed => {}
                SingleOwed::Pending | SingleOwed::Missing => waiting.push(name.clone()),
                SingleOwed::Failed(reason) => return OwedHostedChecks::Failed(reason),
            }
        }
        if waiting.is_empty() {
            OwedHostedChecks::Passed
        } else {
            OwedHostedChecks::Waiting(waiting)
        }
    }

    /// Compare an `earlier` read and a `newer` read of the same head for the
    /// review-owed hosted checks. A failure or unreadable state on `newer`
    /// always returns [`OwedHostedChecks::Failed`]. Any other difference
    /// between the two reads returns [`OwedHostedChecksComparison::Disagreed`]
    /// so the caller re-reads within its existing budget instead of merging.
    pub(in crate::executor::automation::vcs) fn verify_pair(
        &self,
        earlier: &[StatusCheck],
        newer: &[StatusCheck],
    ) -> OwedHostedChecksComparison {
        let names = self.0;
        if names.is_empty() {
            return OwedHostedChecksComparison::Agreed(OwedHostedChecks::Passed);
        }
        let mut disagreed = Vec::new();
        let mut waiting = Vec::new();
        for name in names {
            let prev = verify_one(name, earlier);
            let curr = verify_one(name, newer);
            if let SingleOwed::Failed(reason) = curr {
                return OwedHostedChecksComparison::Agreed(OwedHostedChecks::Failed(reason));
            }
            if prev != curr {
                disagreed.push(name.clone());
            } else if matches!(curr, SingleOwed::Pending | SingleOwed::Missing) {
                waiting.push(name.clone());
            }
        }
        if !disagreed.is_empty() {
            OwedHostedChecksComparison::Disagreed(disagreed)
        } else if !waiting.is_empty() {
            OwedHostedChecksComparison::Agreed(OwedHostedChecks::Waiting(waiting))
        } else {
            OwedHostedChecksComparison::Agreed(OwedHostedChecks::Passed)
        }
    }
}

fn verify_one(name: &str, checks: &[StatusCheck]) -> SingleOwed {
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
                return SingleOwed::Failed(format!("hosted check '{name}' failed"));
            }
            None => {
                return SingleOwed::Failed(format!(
                    "hosted check '{name}' reports an unreadable state"
                ));
            }
        }
    }
    if !answered {
        SingleOwed::Missing
    } else if pending {
        SingleOwed::Pending
    } else {
        SingleOwed::Passed
    }
}

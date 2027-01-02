//! The cheap re-poll of a pull request whose checks were still pending.
//!
//! Commit check runs can only justify another wait while the pull request is
//! still open on the same candidate. They cannot report a merge, closure or
//! retargeting, even if a check on the old head never finishes. So every poll
//! refreshes the pull request's identity before it reads them.

use orbit_common::OrbitError;
use std::path::Path;

use crate::executor::automation::vcs::pr::answer::PullRequestStatus;
use crate::executor::automation::vcs::pr::check_run::CommitCheckRuns;
use crate::executor::automation::vcs::pr::{
    DeliveryPin, PendingCheckTarget, PendingChecksVerdict, ReadView, read_commit_check_runs,
};

/// What one cheap poll established. Only [`Self::Pending`] justifies another
/// wait on its own; callers decide what a failed read means for them.
pub(super) enum PendingCheckAnswer {
    /// Still open on the polled head, with a check still pending.
    Pending {
        identity: Box<PullRequestStatus>,
        runs: CommitCheckRuns,
    },
    /// Merged, closed, retargeted or on another head.
    Moved(Box<PullRequestStatus>),
    /// The check runs need the full read: concluded, failed or stale.
    Settled,
    IdentityUnread(OrbitError),
    RunsUnread(OrbitError),
}

/// The pull request and pending checks one cheap poll looks at.
pub(super) struct PendingCheckPoll<'a> {
    pub(super) pull_requests: &'a ReadView<'a>,
    pub(super) workspace: &'a Path,
    pub(super) pr_number: &'a str,
    pub(super) target: &'a PendingCheckTarget,
    /// The branches this delivery may land, when the caller has a candidate.
    pub(super) pin: Option<&'a DeliveryPin>,
    pub(super) deadline_ms: u64,
}

impl PendingCheckPoll<'_> {
    pub(super) fn read(&self) -> PendingCheckAnswer {
        let identity =
            match self
                .pull_requests
                .wait_identity(self.workspace, self.pr_number, self.deadline_ms)
            {
                Ok(identity) => Box::new(identity),
                Err(error) => return PendingCheckAnswer::IdentityUnread(error),
            };
        if !self.still_open_on_target(&identity) {
            return PendingCheckAnswer::Moved(identity);
        }
        match read_commit_check_runs(
            self.pull_requests,
            self.workspace,
            &self.target.head_sha,
            Some(self.deadline_ms),
        ) {
            Ok(runs) if matches!(self.target.assess(&runs), PendingChecksVerdict::Pending) => {
                PendingCheckAnswer::Pending { identity, runs }
            }
            Ok(_) => PendingCheckAnswer::Settled,
            Err(error) => PendingCheckAnswer::RunsUnread(error),
        }
    }

    fn still_open_on_target(&self, identity: &PullRequestStatus) -> bool {
        identity.state.as_deref() == Some("OPEN")
            && identity.merged_at.is_none()
            && identity.head_sha.as_deref() == Some(self.target.head_sha.as_str())
            && self.pin.is_none_or(|pin| {
                pin.ensure_candidate_identity(identity, self.pr_number)
                    .is_ok()
            })
    }
}

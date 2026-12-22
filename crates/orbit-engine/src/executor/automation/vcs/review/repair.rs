//! Evidence for resuming a settlement that already committed a repair.
//! The reader stops at the first mismatch, before fetching more facts.

use orbit_types::workflow::CommitIdentity;

/// Commit-message trailer naming the review attempt a repair commit belongs to.
pub const REVIEW_ATTEMPT_TRAILER: &str = "Orbit-Review-Attempt";

pub(in crate::executor::automation::vcs) struct Repair<'a> {
    pub(in crate::executor::automation::vcs) head: &'a str,
    pub(in crate::executor::automation::vcs) candidate_commit: &'a str,
    pub(in crate::executor::automation::vcs) attempt_id: &'a str,
}

impl Repair<'_> {
    pub(in crate::executor::automation::vcs) fn is_direct_child(&self, lineage: &str) -> bool {
        lineage
            .split_whitespace()
            .eq([self.head, self.candidate_commit])
    }

    pub(in crate::executor::automation::vcs) fn belongs_to_attempt(&self, message: &str) -> bool {
        let trailer = format!("{REVIEW_ATTEMPT_TRAILER}: {}", self.attempt_id);
        message.lines().any(|line| line.trim() == trailer)
    }

    pub(in crate::executor::automation::vcs) fn verify(
        &self,
        commit: CommitIdentity,
        identities: &[(String, String)],
    ) -> Option<CommitIdentity> {
        (commit.commit == self.head
            && identities.iter().any(|(author, committer)| {
                commit.author == *author && commit.committer == *committer
            }))
        .then_some(commit)
    }
}

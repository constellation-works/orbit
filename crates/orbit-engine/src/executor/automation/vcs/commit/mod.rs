mod actions;
mod already;
mod author;
mod checkpoint;
mod clean_tree;
mod detached;
mod diagnostics;
mod diff_capture;
mod evidence_tree;
mod finding_invalid;
mod git_ops;
mod implementer;
mod message;
mod no_diff;
mod published_replay;
mod recovery;
mod regression;
mod repair;
mod scope;
mod squash;
mod summary;
mod tagged_no_diff;

pub(super) use actions::commit_failure_candidate;
pub use actions::git_commit;
pub(crate) use author::orbit_committer_identity;
pub(super) use checkpoint::{
    claimed_clean_base_checkpoint, verified_clean_tree_checkpoint, verify_clean_tree_handoff,
    verify_clean_tree_handoff_at_revision,
};
pub(super) use detached::{
    commit_claimed_partial, commit_snapshot_detached, commit_worktree_detached,
};
pub use diff_capture::capture_uncommitted_diff;
pub(crate) use diff_capture::persist_uncommitted_diff_artifact;
pub(super) use evidence_tree::write_evidence_tree;
pub(crate) use implementer::require_implementer_no_diff_artifacts;
pub use message::reviewer_repair_message;
pub(super) use message::{is_partial_repair_message, partial_repair_message};
pub(crate) use recovery::{
    RecoveryCommit, RecoveryCommitRefusal, RecoveryCommitRequest, commit_recovery_repair,
};
pub(super) use repair::{
    commit_reviewer_repairs_in, reviewer_repair_identities, stage_everything, staged_paths,
};
pub use scope::validate_claim_new_paths;
pub(super) use scope::{WideningProvenance, attribute_candidate_paths};
pub use squash::compose_squash_merge_message;
pub(super) use squash::squash_merge_fields;
pub(super) use tagged_no_diff::DECISION as NO_DIFF_EXPECTED_SKIP;

#[cfg(test)]
mod tests;

pub(super) use published_replay::final_recovery_publication_lease;
pub(crate) use published_replay::{PUBLISHED_REPLAY_STEPS, published_candidate_matches};

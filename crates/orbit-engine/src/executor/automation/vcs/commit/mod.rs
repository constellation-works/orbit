mod already;
pub(super) mod attribution;
mod author;
mod checkpoint;
mod clean_tree;
pub(super) mod convention;
pub(super) mod delivery_marker;
mod detached;
mod diagnostics;
mod diff_capture;
mod evidence_tree;
pub(super) mod finding_invalid;
pub(super) mod forge_text;
mod git_ops;
pub(super) mod handoff;
mod implementer;
mod message;
mod no_diff;
mod published_replay;
mod recovery;
mod regression;
mod repair;
mod repair_record;
pub(super) mod retry_lineage;
mod scope;
mod squash;
mod summary;
pub(super) mod tagged_no_diff;

pub(super) use author::{GitAuthor, commit_author_for_tasks};
pub(super) use checkpoint::{
    PinnedHead, claimed_clean_base_checkpoint, head_descends_from_pin, head_matches_final_recovery,
    head_matches_settled_review, validate_pinned_head, verified_clean_tree_checkpoint,
    verify_clean_tree, verify_clean_tree_handoff, verify_clean_tree_handoff_at_revision,
};
pub use delivery_marker::delivery_commit;
pub(super) use detached::{
    commit_claimed_partial, commit_snapshot_detached, commit_worktree_detached,
};
pub(super) use diagnostics::{changed_head_error, empty_stage_error, with_context};
pub use diff_capture::capture_uncommitted_diff;
pub(crate) use diff_capture::persist_uncommitted_diff_artifact;
pub(super) use evidence_tree::write_evidence_tree;
pub(super) use git_ops::{Index, check_conflicts, ensure_named_branch, staged_changed_files};
pub(crate) use implementer::require_implementer_no_diff_artifacts;
pub use message::reviewer_repair_message;
pub(super) use message::{
    delivery_commit_message, is_partial_repair_message, partial_repair_message,
};
pub(crate) use published_replay::{PUBLISHED_REPLAY_STEPS, published_candidate_matches};
pub(super) use published_replay::{
    final_recovery_publication_lease, final_recovery_published_candidate,
};
pub(super) use recovery::commit_recovery_repair_with_writer;
pub(crate) use recovery::{
    RecoveryCommit, RecoveryCommitRefusal, RecoveryCommitRequest, commit_recovery_repair,
};
pub(super) use regression::resolve_regression_landed_commits;
pub(super) use repair::reviewer_repair_identities;
pub use repair::{commit_reviewer_repairs, commits_between, uncommitted_paths};
pub(crate) use repair_record::record_repairs;
pub(super) use repair_record::{repair_commits, with_repair_entries};
pub use scope::validate_claim_new_paths;
pub(super) use scope::{
    NewPathPolicy, WideningProvenance, attribute_candidate_paths, task_candidate_paths,
};
pub use squash::compose_squash_merge_message;
pub(super) use squash::squash_merge_fields;
pub(super) use summary::ensure_durable_execution_summary;
pub(super) use tagged_no_diff::DECISION as NO_DIFF_EXPECTED_SKIP;

#[cfg(test)]
mod tests;

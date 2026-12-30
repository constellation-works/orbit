//! Activity dispatch and the engine's deterministic actions, by area:
//!
//! - dispatch and providers: v2 agent, local-shell and sandboxed CLI dispatch,
//!   name resolution, provider capacity, limits and usage windows, the
//!   source-inspection read surface, script steps and reviewer wall clock;
//! - recovery and resume: step and final recovery, recovery evidence, forge
//!   holds, candidate resume and the claimed candidate's paths;
//! - delivery: base sync, commit verification, local completion push, the
//!   pre-push probe, PR landing and handoff landing, a re-claim's reuse of its
//!   earlier pull request, the before-PR review fixes, the before-landing
//!   review, completion re-review rounds and the review gate's paths;
//! - collection and bookkeeping: CI and Dependabot collection, guarded `gh`
//!   reads, prerequisite snapshots, admission audit, history notes, batch
//!   task completion and worktree lifecycle.
//!
//! One integration-test binary per area keeps link cost down; add a module
//! here rather than a new top-level `tests/*.rs` file
//! (`docs/design-patterns/test_strategy.md`).

// Integration fixtures unwrap setup invariants.
#![allow(clippy::expect_used, clippy::unwrap_used)]

mod admission_audit;
mod base_sync;
mod before_landing_review;
mod candidate_resume;
#[cfg(unix)]
mod ci_collect;
mod claimed_candidate_paths;
#[cfg(unix)]
#[path = "claimed_pr_reuse/scenarios.rs"]
mod claimed_pr_reuse;
mod commit_verifier;
mod completion_review;
#[cfg(unix)]
mod dependabot_collect;
#[path = "final_recovery/scenarios.rs"]
mod final_recovery;
#[cfg(unix)]
mod forge_hold;
mod git_fixture;
#[path = "../support/git.rs"]
mod git_test_support;
#[cfg(unix)]
mod guarded_gh_reads;
mod handoff_landing;
mod held_fixture;
mod history_note;
mod local_completion_push;
mod pr_landing;
#[cfg(unix)]
mod pre_push_probe;
#[cfg(unix)]
mod prerequisite_snapshot;
#[cfg(unix)]
mod provider_capacity;
#[cfg(unix)]
mod provider_limit;
#[cfg(unix)]
mod provider_usage_window;
mod recovery_evidence;
mod review_fixes;
mod review_gate_paths;
#[cfg(unix)]
mod reviewer_wall_clock;
mod script_steps;
#[cfg(unix)]
mod source_inspection;
mod task_complete_batch;
mod v2_cli_agent;
#[cfg(unix)]
mod v2_cli_sandbox;
mod v2_local_shell;
mod v2_name_resolution;
mod v2_runtime;
mod v2_worktree_lifecycle;

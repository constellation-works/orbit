//! v2 activity/job execution engine with template rendering and retry logic.
//!
//! Orchestrates the full lifecycle of running a v2 activity or job:
//! resolving input via Handlebars templates, dispatching through the internal
//! activity runtime, recording step results, and handling retries.
//!
//! # Role
//! Depends on `orbit-agent`, `orbit-exec`, `orbit-store`, `orbit-tools`, and
//! `orbit-common`. Consumed by `orbit-core`.
//!
//! # Key exports
//! - v2 dispatcher, job executor, and audit writer types re-exported at the
//!   crate root
//! - [`RuntimeHost`] — the single capability boundary used by job execution,
//!   the supertrait of [`RunLifecycle`], [`ReviewGate`], [`HostEnvironment`],
//!   [`Dispatch`], and [`Recovery`]
//! - [`RuntimeHostRunSettings`] — the [`RunSettings`] a host resolved once
//!   when it was built, a supertrait of [`HostEnvironment`]
//! - [`execute_deterministic_action`] — the built-in automation actions
//!   (git/PR/worktree/task-update) v2 job steps invoke
//! - [`ci_log_signature`] — the normalized CI error signature, shared by
//!   collection's reproduction check and `orbit-core`'s CI failure filing
//! - [`ci_run_event`] — which run events build their branch's own commit,
//!   shared the same way
//!
//! # Dependency direction
//! orbit-common, orbit-agent, orbit-exec, orbit-store, orbit-tools
//! → `orbit-engine` → orbit-core

#![deny(clippy::print_stderr, clippy::print_stdout)]
// Legacy execution-engine surfaces still need a focused documentation pass.
#![allow(missing_docs)]
// Unit tests use unwrap/expect for fixture setup; production call sites remain linted.
#![cfg_attr(test, allow(clippy::expect_used, clippy::unwrap_used))]
#![cfg_attr(
    not(any(test, feature = "test-support")),
    deny(clippy::disallowed_methods)
)]

pub mod activity_job;
mod condition;
mod context;
mod executor;

/// Git ports and helpers, with the branch writer that publishes through them.
pub mod git {
    pub use crate::executor::automation::vcs::git::*;
    pub use crate::executor::automation::vcs::{HostWriter, publish_with};
}

mod sandbox_spawn;
mod template;
#[cfg(feature = "test-support")]
pub mod test_support;

pub use activity_job::{
    DispatchError, DispatchInvocationTrace, DispatchOutcome, JobOutcome,
    LinuxRuntimeWriteAuthority, ResolvedCliExecutor, ResolvedSandbox, ResolvedShellExecutor,
    SandboxMask, V2AuditWriter, V2DispatchInput, V2SqliteSink, dispatch_error_to_orbit,
    dispatch_v2_activity, execute_job_with_resume, load_activity_asset, resolve_crew_settings,
    resolve_job_catalog_refs_for_execution, resolve_job_catalog_refs_with_scripts_for_execution,
    validate_job, validate_job_deterministic_actions,
};
pub use context::{
    AGENT_STALL_MINUTES, AutoTaskAdmission, AutoTaskObservation, AutoTaskReadiness,
    AutoTaskStepRequest, ClaimExecutionContext, CompletionObservationAdmission,
    CompletionOwnerLiveness, CrewConfig, DeliverySettings, ExecutionSettings,
    FinalRecoveryAdmission, FinalRecoveryAdmissionRequest, FinalRecoveryApplication,
    FinalRecoveryApplied, GeneratedPath, HandoffLandingContext, HandoffLandingStep,
    HandoffLandingUpdate, PLUGIN_BROKER_ENV, PluginBrokerHandle, PluginBrokerRun,
    PrAutoFixAdmission, PrAutoFixRequest, PrConfig, PublishedCompletionObservation,
    RebaseRecoveryAttemptScope, ResolvedActivityTools, ReviewLandingRequest, ReviewReleaseRequest,
    ReviewReportCorrectionRequest, ReviewerInvocationRequest, RuntimeHost, RuntimeHostRunSettings,
    STEP_RECOVERY_DECISION_SCHEMA_VERSION, SUPERVISION_VARIABLES, ScratchGcEntry, ScratchGcReport,
    ScriptActEnd, ScriptActLoaded, ScriptActRefusal, ScriptStepEnd, ScriptStepLine,
    ScriptStepOutputs, ScriptStepRan, ScriptStepRequest, ScriptStepRun, SteeringGateReading,
    SteeringRoundAdmission, StepRecoveryDecisionRead, StepRecoveryDecisionRequest,
    StepRecoveryDecisionSlot, StepRecoveryVerdict, TaskActivityUpdate, TaskAutomationUpdate,
    UnlockedPathValidation, ValidatedTree, VcsEnvironment, WORKFLOW_RUN_FAILED_EVENT,
    WORKFLOW_RUN_INTERRUPTED_EVENT, WORKTREE_PARKED_RECLAIM_AFTER_HOURS, WorkerClaim,
    WorktreeGcTaskLookup, admit_published_completion_observation, baseline_red_hold_update,
    blocked_workflow_failure_update, blocked_workflow_held_update,
    blocked_workflow_interruption_update,
};
pub use context::{
    CompletionPollWait, Dispatch, HostEnvironment, Recovery, ReviewGate, RunLifecycle, RunSettings,
};
pub use executor::automation::ci::log_signature as ci_log_signature;
pub use executor::automation::ci::run_event as ci_run_event;
pub use executor::automation::execute_action as execute_deterministic_action;
pub use executor::automation::merge_clearance::{
    MergeClearance, clear_merge, delivery_stop_message_is_unread, delivery_task_ids,
    held_merge_refusal, unread_delivery_refusal, unread_merge_refusal, unread_task_refusal,
};
pub use executor::automation::review::normalize_review_decision;
pub use executor::automation::vcs::candidate::claim::CandidateCheckout;
pub use executor::automation::vcs::candidate::claim::{
    observe_accepted_published_handoff, observe_candidate, observe_no_diff_candidate,
    observe_published_candidate, verify_handoff_pull_request_head,
};
pub use executor::automation::vcs::git::BaseSyncMode;
pub use executor::automation::vcs::is_base_modified_merge_refusal;
pub use executor::automation::vcs::is_mutating_private_vcs_operation;
pub use executor::automation::vcs::pr;
pub use executor::automation::vcs::review_gate;
pub use executor::automation::vcs::run_private_operation as run_private_vcs_operation;
pub use executor::automation::vcs::validation;
pub use executor::automation::vcs::{
    BaselineHoldStatus, CheckState, ClaimedKnownRed, DependencyDeliveryEvidence,
    DependencyDeliveryScan, KnownRedUnconfirmed, PullRequestStatus, ReviewedMergeOutcome,
    ReviewedMergeRefusal, WORKTREE_IDENTITY_INPUT_KEYS, WorktreeGcOptions, WorktreeGcResult,
    baseline_hold_status, capture_uncommitted_diff, classify_owed_rollup_context,
    classify_rollup_context, collect_worktrees, compose_squash_merge_message, delivery_commit,
    fetch_remote_base, judge_light_delivery, paths_have_unresolved_adoption_conflicts,
    prune_worktrees, recorded_baseline_hold_status, review_skip_decision, run_deferral_probe,
    run_worktree_has_reclaim_output, run_worktree_paths, undelivered_dependency_for_admission,
    validate_claim_new_paths, verify_claimed_known_red, verify_claimed_known_red_base,
    verify_refreshed_head_from_base,
};
pub use executor::automation::vcs::{
    HandoffHeadVerificationError, MergedBaseRefresh, verify_merged_base_refresh,
};
pub use executor::automation::vcs::{
    MergedPullDiff, approved_candidate_hold, candidate_commit_completion_hold,
    candidate_completion_hold, fetch_merged_pull_for_completion_hold, merged_pull_completion_hold,
    merged_pull_completion_hold_local,
};
pub use executor::automation::vcs::{PR_MERGE_ATTRIBUTION_FIELD, PRIVATE_VCS_PR_MERGE};
pub use executor::automation::vcs::{
    bind_completion_core_hold, completion_core_capacity_restored, shared_github_quota_reset,
};
pub use executor::automation::vcs::{landing_merged_past_head, landing_wait_gate_cleared};
pub use orbit_agent::{ANTIGRAVITY_THIRD_PARTY_FAMILIES, provider_supports_continuity};

#[cfg(test)]
#[path = "../tests/support/git.rs"]
mod git_test_support;
#[cfg(test)]
mod tests;

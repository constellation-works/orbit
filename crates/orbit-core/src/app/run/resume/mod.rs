//! [ORB-10470] Resume planning: retry-lineage ownership + checkpoint reuse.
//!
//! A resumed run is not a fresh submission. It re-enters a workflow that a
//! previous attempt already admitted, in a worktree that attempt created,
//! against tasks that attempt stamped with its own `job_run_id`. Three durable
//! facts therefore have to be reconciled *before* the resumed run reaches its
//! delivery tail (F2026-07-121 / F2026-07-122):
//!
//! 1. **Blocked tasks.** A terminal run failure or interruption blocks every
//!    coupled task (`app::run::record::block_on_run_failure`; `workflow_run_failed`
//!    or `workflow_run_interrupted`). The run's own failure handoff can block
//!    the task first (`pr_failure_handoff`, `pr_conflict_blocked`,
//!    `validation_environment_blocked`, `review_gate_escalation`), and
//!    finalization then leaves that block in place because `blocked` is not
//!    blockable again. `blocked` is also outside the workflow-admission
//!    allowlist. If the resumed run replays `worktree_setup`, admission
//!    rejects the very task the resume exists to recover — a catch-22.
//!    Resume readmits a block only when that latest system entry attributes
//!    itself to this lineage. An operator block stays untouched.
//! 2. **Ownership drift.** When checkpoints *are* reused, `worktree_setup` is
//!    skipped, so nothing re-claims the task. Downstream delivery steps keep
//!    consuming the checkpointed `steps.<worktree>.output.job_run_id` as their
//!    batch id, while the task record may have been re-stamped by an
//!    intervening failed attempt in the same lineage. A task bound to a run
//!    outside that lineage — including another machine's claim — is refused
//!    here, before those checkpoints or a validation input are reused.
//!
//! 3. **Delivery stage.** A final-recovery escalation, or a failure-handoff
//!    block attributed to this lineage, can block a task after promotion to
//!    review. Reusing that promotion checkpoint must restore review, rather
//!    than readmitting implementation that completion skips.
//!
//! These are repaired by reconciling against the run's **explicit retry
//! lineage** — the source run, its `retry_source_run_id` ancestors, and the
//! runs descended from them — and never against an unrelated run. A task
//! whose binding (`job_run_id` and `job_run_machine`) is outside that lineage
//! is not resumed and not re-stamped. Planning refuses before any step runs
//! and names the current binding; the next action is to continue that binding
//! on its machine, or to admit a new attempt after an authorized rebind.
//! Resume does not rebind a foreign claim. A legitimate resume re-keys only
//! the pipeline document's run id. Ownership ids inside checkpoints and the
//! copied input stay the batch that created the worktree; rewriting them
//! would make validation name a run that does not own the task. The attach
//! guard in `runtime_host` stays fail-closed for a non-owning run.

mod binding;
mod completion_repair;
mod final_recovery;
mod forge_hold_resume;
mod orphan_adoption;
mod plan;
mod pr_repair;
mod quota_scope;
mod source_repair;
mod stale_base;
mod submit;
mod upgrade_resume;

use submit::submit_planned_resume;

pub(crate) use binding::shelving_run_id;
pub(crate) use binding::task_ids_from_input;
pub(crate) use completion_repair::OUT_OF_RUN_AUTO_FIX_KEY;
pub(crate) use final_recovery::{admit_run_final_recovery, apply_run_final_recovery};
pub(crate) use forge_hold_resume::auto_resume_forge_held_runs;
pub(crate) use orphan_adoption::{AdoptionAuthority, adopt_orphaned_deliveries};
pub(crate) use plan::ResumePlan;
pub(crate) use plan::{
    observe_job_run_resumable, observe_job_run_resumable_for_final_recovery, plan_job_run_resume,
    reconcile_resume_task_ownership,
};
pub(super) use plan::{plan_completion_repair_resume, resume_lineage_run_ids};
pub use pr_repair::{LiveOutOfRunAutoFix, TaskAutoFixError, TaskAutoFixRefusal};
pub(crate) use pr_repair::{
    admit_ci_rerun, admit_handoff_base_update, admit_pr_auto_fix, admit_pr_base_update,
    admit_pr_infrastructure, live_out_of_run_auto_fixes, pr_auto_fix_spent,
    recover_merge_quota_holds, repair_out_of_run_pull_requests,
};
pub(crate) use pr_repair::{auto_fix_stopped, unrepaired_check_repair};
pub(crate) use pr_repair::{handed_back_hold, held_refusal};
pub use pr_repair::{start_task_pr_auto_fix, task_pr_auto_fix_readiness};
pub(crate) use source_repair::PublishedResume;
pub(crate) use source_repair::{
    DeliveryRecoveryAuthority, PreWorktreeStopRestoration, SOURCE_REPAIR_PRE_WORKTREE_FAILED_EVENT,
    SOURCE_REPAIR_PRE_WORKTREE_STOPPED_EVENT, authenticate_published_completion,
    classify_published_completion, desktop_native_publication_proof,
    escalated_publication_local_gate, escalated_publication_local_gate_with,
    escalated_publication_requeue_record_with, failure_handoff_local_gate,
    failure_handoff_requeue_record_with, footprint_held_settlement_source, has_kept_publication,
    held_forge_observation_source, is_source_repair_linked_coupling, owner_publication_binding,
    owner_published_candidate, pipeline_conflict_source_repair_route,
    pre_worktree_failed_source_repair_from_status, preservation_to_append_with,
    published_completion_policy, published_owner_requeue_record, published_owner_requeue_refusal,
    published_resume, published_resume_for_settlement, read_owner_publication_binding,
    record_completion_core_quota_hold, recorded_push, source_repair_request,
    source_repair_retained_patch, stopped_native_settlement_proof, submit_delivery_recovery,
    unbound_publication_on_record_with, validate_source_repair_admission,
};
pub(crate) use stale_base::{
    STALE_BASE_REFUSAL, has_admitted_local_setup_after_hold, retain_local_host_runs,
    stale_base_hold, stale_owner_base_cleared,
};
pub(crate) use submit::submit_drain_resume;
pub use submit::submit_resume_run;
pub(crate) use submit::{DrainResume, MergeQuotaRecovery, merge_quota_recovery_now};
pub use submit::{ResumeSubmissionProfile, ResumeSubmissionReceipt};
pub(in crate::app::run) use upgrade_resume::upgrade_interrupted;
pub(crate) use upgrade_resume::{
    auto_resume_upgrade_interrupted_runs, drain_upgrade_boundary, is_claimed_execution,
    yield_run_at_step_boundary,
};

#[cfg(feature = "test-support")]
pub use forge_hold_resume::with_before_quota_resume_hook;
#[cfg(feature = "test-support")]
pub use plan::{job_run_resumability_unavailable_for_test, observe_job_run_resumable_for_test};
#[cfg(feature = "test-support")]
pub use submit::with_merge_quota_recovery_time;
#[cfg(feature = "test-support")]
pub use upgrade_resume::record_upgrade_interruption_for_test;

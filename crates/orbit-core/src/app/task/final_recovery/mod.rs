//! The deterministic applier for `final_recovery` decisions.
//!
//! The final-recovery agent only proposes. Every lifecycle write a decision
//! implies happens here, under the task write lock, after re-checking the
//! task against the revision observed when the run failed. The engine hook
//! and the out-of-pipeline backstop both apply decisions through this one
//! module, so a decision means the same thing whichever path produced it.

mod apply;
mod base_check;
mod mechanical;
mod persist;
mod plan;
mod planning;
mod publication;
mod request;
mod requeue_count;
mod revision;
mod verify;
pub(super) mod wait;

pub use crate::runtime::run::task_coupling::FINAL_RECOVERY_REQUEUED_EVENT;
pub(crate) use apply::{
    apply_classified_final_recovery, final_recovery_revision_after, recorded_final_recovery,
    recorded_final_recovery_with,
};
pub use apply::{apply_final_recovery, final_recovery_revision};
pub(in crate::app::task) use mechanical::{
    base_red_block_episode, base_red_owner, mechanical_bound, operator_only_requeue,
};
pub(in crate::app::task) use planning::first_sentences;
pub(crate) use request::TERMINAL_REFUSAL_MARK;
pub use request::{
    FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest, FinalRecoveryRequeueBound,
};
pub use revision::FinalRecoveryTaskRevision;

/// History event a `resume_run` step appends; the requeue bound counts it
/// with requeues, and its note names the resumed run so a run resumes once.
pub const FINAL_RECOVERY_RESUMED_EVENT: &str = "final_recovery_resumed";

/// History event a `rerun_ci` step appends; its note names the head whose
/// failed checks were re-run so a head is re-run once.
pub const FINAL_RECOVERY_CI_RERUN_EVENT: &str = "final_recovery_ci_rerun";

/// History event a final-recovery requeue appends when it refuses to
/// preserve a publication whose source the next run's candidate resume would
/// refuse; its JSON note names the source run and the failed identity
/// predicate (`reason`).
pub const FINAL_RECOVERY_UNRESUMABLE_PUBLICATION_EVENT: &str =
    "final_recovery_unresumable_publication";

#[cfg(test)]
mod tests;

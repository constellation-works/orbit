//! Conservative revalidation of a task's existing delivery. The worker's
//! structured report is a claim; Git identity, scope, and captured checks must
//! agree before the pipeline can skip creating a new delivery.
//!
//! `covering_task_id` names this task (same-task retry) or a sibling whose
//! covering commit already landed the required change on the pinned HEAD.
//!
//! When this run's resumed candidate is already that covering commit's
//! content, an empty declaration is widened from the candidate's own paths
//! before the covering-scope check. The empty-scope refusal stays when no
//! such candidate is absorbed.

mod check;
mod covering_hunk;
mod scope;
mod verifier;

pub(in crate::executor::automation::vcs::commit) use check::log_matches;
pub(in crate::executor::automation::vcs::commit) use verifier::{
    ARTIFACT, AlreadyLanded, DECISION, run_in_lineage,
};

//! The human answer entry and its per-gate apply transaction.

mod apply;
mod council;
mod entry;

pub(super) use entry::AnswerAdmission;
pub use entry::answer_decision_request_as_human;
pub(crate) use entry::{
    answer_decision_request_as_human_admitted, answer_decision_request_as_human_with_commit_hook,
    answer_final_recovery_triage_as_resident,
};

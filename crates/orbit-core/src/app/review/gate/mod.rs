//! The before-PR review gate: admit a fresh reviewer, then settle its
//! report into an honest verdict and certificate [ORB-11333].

mod admit;
mod baseline;
mod context;
mod correction;
mod host_evidence;
mod host_gates;
mod judgement;
mod owed;
mod release;
mod required_check;
mod settle;

pub(crate) use admit::review_gate_admit;
pub(super) use context::lineage_root;
pub(crate) use correction::{review_report_correction, review_report_evidence_hold};
pub(crate) use release::{
    best_effort_release_run_review_attempts, record_reviewer_invocation, release_review_attempt,
};
pub(crate) use settle::review_gate_settle;

#[cfg(test)]
mod tests;

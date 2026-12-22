//! Apply and validate a human decision answer.

mod act;
mod admission;
#[cfg(feature = "test-support")]
pub(crate) mod answer_checkpoint;
mod fresh;
mod option;
mod plugin_apply;
mod record;
mod resident;

use orbit_types::task::{DecisionApplyProvenance, DecisionApplyRecord};
use serde_json::Value;

use crate::app::task::DeferredApprovalEffects;
use crate::app::task::TriageTarget;

pub(crate) use act::{as_dashboard_press, complete_when_every_act_applied, record_act_row};
pub(in crate::app::task) use admission::{decision_comment, ensure_request_answerable};
pub(in crate::app::task) use fresh::{DerivedAnswer, admit_derived_answer, with_derived_answer};
pub(crate) use option::option_returns_blocked_task_to_backlog;
pub use record::answer_decision_request_as_human;
pub(crate) use record::{
    answer_decision_request_as_human_admitted, answer_decision_request_as_human_with_commit_hook,
    answer_final_recovery_triage_as_resident,
};
pub(crate) use resident::resident_triage_refusal;

/// What an answer's comment says when its rewrite discarded the task's
/// published or kept candidate, which the rewritten specification no longer
/// matches.
const CANDIDATE_DISCARDED_NOTE: &str = "\nCandidate discarded: the rewrite changed the specification the task's published candidate implements, so that candidate (and its open pull request) is closed and the next run implements fresh.";

#[derive(Default)]
struct DecisionAnswerEffects {
    deferred_approval: Option<DeferredApprovalEffects>,
    requirements_rewritten: bool,
    /// The answer left a blocked owner-question task blocked because its
    /// Linux host evidence is already recorded. After this answer is saved,
    /// settlement requeues it with `review_evidence_received` [ORB-29978].
    resume_owner_evidence: bool,
    /// A plugin request's apply call, admitted under the task lock and run
    /// once that lock is released.
    plugin_apply: Option<PluginApplyCall>,
    /// An act request's approved acts, admitted under the task lock and
    /// called once that lock is released.
    act_apply: Option<act::ActApplyCall>,
}

/// One admitted apply call of an answered plugin request.
struct PluginApplyCall {
    task_id: String,
    request_id: String,
    tool: String,
    /// The pinned input with the reserved `decision` object added.
    input: Value,
    /// The `pending` block the answer records.
    record: DecisionApplyRecord,
    decision: DecisionApplyProvenance,
}

/// One triage option's edit to the held task.
struct TriageEdit {
    target: TriageTarget,
    /// The option's replacement text as the proposal recorded it.
    replacement: String,
    /// `replacement` as a criteria list; what an acceptance-criteria target
    /// writes.
    criteria: Vec<String>,
}

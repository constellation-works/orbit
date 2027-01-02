//! Deterministic support actions for the task-pilot workflow [ORB-10510].
//!
//! The agent leg only proposes task metadata. These actions own discovery,
//! partitioning and canonical selector validation. Ordinarily the sole write
//! is persisting assessed complexity and replacing `context_files` on the exact
//! tasks prepared for the run, with the assessment audit and replay receipt in
//! the same task-bundle commit. A CI-failure sweep may additionally request
//! explicit admission: after the selectors and every recommendation validate,
//! this boundary promotes only a current, warning-free repair from `proposed`
//! to `backlog`. An `--approve-proposed` drain requests the same promotion
//! under its own verified authority, through the ordinary approve transition.
//!
//! A selector that does not exist at the pinned source is accepted only when
//! the task's durable creation grant names it exactly. Preparation records
//! the grant's identity, apply refuses a task whose grant changed since, and
//! the atomic write compares it again under the task lock. The pilot cannot
//! drop a granted target: apply keeps any it omitted.
//!
//! A review-filed task's selectors are the review's evidence [ORB-15285]. On
//! a `selectors` assessment apply keeps every one the pilot omitted that
//! still resolves at the pinned source, in the filed order, unless the pilot
//! explicitly records a verified read-only drop with its inspection reason.
//! Unexplained omissions stay protected; proposed change targets and operator
//! creation grants cannot be overridden by drop records.
//!
//! A typed host finding routes the task in the same commit [ORB-15278]: a
//! `required_os` finding naming one OS adds its `os:` tag to a task that
//! carries none (an operator's `os:` tags are never touched), and a
//! `required_machine` finding is recorded with the native-host hold, so pull
//! admission refuses every other machine. A `post_deploy` finding names
//! criteria only the deployed build on a named host can evidence; it routes
//! and holds nothing, and lets an implementer hand them off as owed. A
//! `user_facing_ui` finding adds the `ui` tag to a task that lacks it; apply
//! never removes one. A `verified_no_diff` assessment that is a no-diff
//! deliverable rather than an already-fixed finding adds `no-diff-expected`
//! the same way [ORB-26836]; see `no_diff`. A pilot-block-patterns task whose
//! prepared corpus mapping is set is not that deliverable, so apply does not
//! add the tag. See `corpus_mapping`.
//!
//! An applied assessment also holds or gates the task: backlog holds from
//! applied findings (`admission`), prerequisite resolution (`blockers`) and
//! verified-no-diff holds (`no_diff`).

mod admission;
mod apply;
mod assessment;
mod attachment_budget;
mod audit;
mod auto_effort;
mod blockers;
mod cfg_gate;
mod comment_hygiene;
mod consequential;
mod corpus_mapping;
mod drain_promotion;
mod feasibility;
mod gate_source;
mod guide_gate;
mod input;
mod named_step;
mod no_diff;
mod note;
mod persist;
mod post_deploy;
mod prepare;
mod promotion;
mod recheck;
mod request;
mod reuse;
mod skip;
mod source;
mod ui_qa;
mod utility_warning;
mod validation_tool;

use chrono::{DateTime, Utc};
use orbit_types::task::{CommentReceipt, TaskComment, TaskDecision, TaskHistoryEntry, TaskStatus};
use serde_json::{Value, json};
use std::borrow::Cow;

use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::legacy_decision;
use admission::pilot_native_hold_ignoring_pilot_skip;
use assessment::{
    OwnerMachineCheck, SelectorCheck, ValidatedSelectors, contract_conflicts, criteria_label,
    explicit_owner_host_criteria, normalize_evidence_gaps, require_explicit_owner_machine,
    required_machine, required_os, retained_review_evidence, reviewed_evidence_drops, routing_os,
    unauthorized_missing_targets, user_facing_ui, validate_after_selectors,
    validate_recommendations,
};
use audit::persist_pilot_audit;
use auto_effort::pilot_effort_key;
use blockers::{
    discover_pilot_dependency_graph, observe_pilot_dependency_closure,
    reread_pilot_dependency_graph,
};
use post_deploy::post_deploy;
use reuse::task_pilot_scheduling_assessment;

pub(crate) use admission::{
    HostOperationalHold, MachineRequirement, NativeOsHold, NativeOsRequirement,
    OperatorValidationHold, OperatorValidationRequirement, OwnerHostClaimContext,
    PilotAdmissionHold, STABLE_TIER_BREAKING_HOLD, STABLE_TIER_BREAKING_TAG,
    StableTierBreakingHold, explicit_owner_host_claim_hold, load_backlog_handoff_rows,
    operator_validation_requirements, pilot_admission_hold, pilot_admission_hold_from_row,
    pilot_admission_hold_in, pilot_admission_hold_with_audit, pilot_hold_resolution,
    record_backlog_pilot_operator_handoffs, record_host_operational_hold,
    record_operator_validation_hold, record_pilot_admission_as_human,
    record_pilot_handoffs_from_rows, stable_tier_breaking_hold, task_pilot_assessed,
};
pub(crate) use apply::apply;
pub(super) use assessment::member_ready;
pub(crate) use audit::{
    PilotAuditReadError, get_task_pilot_comments, observe_task_pilot_audit,
    observe_task_pilot_comments, pilot_notes_readout, resolve_task_pilot_comments,
    task_pilot_audit, task_pilot_audit_with, task_pilot_audit_with_reader,
};
pub(crate) use auto_effort::pilot_partition_draw;
pub(crate) use blockers::approval_blocker_warnings;
pub(crate) use blockers::{
    normalize_pilot_self_blockers, pilot_blocker_task_ids, pilot_dependency_closure,
};
pub(crate) use drain_promotion::{
    ExplicitAssessmentReuse, approval_note, approval_readiness_gap, approved_by_drain,
    classify_explicit_assessment_reuse, drain_dispatched_pilot, held_classification,
    live_approving_drain, live_execution_claim_tasks, promote_reusable_assessment,
};
pub(crate) use feasibility::feasibility_rules_digest;
pub(crate) use input::{
    bounded_usize, requested_workspace_root, required_string, required_string_array, string_array,
};
pub(crate) use no_diff::{
    NoDiffClosure, PILOT_VERIFIED_NO_DIFF, VerifiedNoDiff, close_verified_no_diff, verified_no_diff,
};
pub(crate) use post_deploy::{PostDeployRequirement, pilot_post_deploy};
pub(crate) use prepare::prepare;
pub use promotion::task_pilot_warning_findings;
pub(crate) use promotion::{
    APPROVAL_HOLD_TAG, DECISION_PENDING, HeldPilotWarnings, PILOT_HOLD_CLEARANCE_SUMMARY,
    PromotionFindings, auto_approval_hold, configured_hold_tag, drops_auto_approval_hold,
    held_pilot_warnings, listed_start_refusal, observe_held_pilot_warnings,
    observe_task_pilot_warning_findings, promotion_findings, recommendation_has_evidence,
    resident_promotion_assessment, warning_hold_findings,
};
pub(crate) use request::PilotRequestMode;
pub use request::{
    TaskPilotRefusal, TaskPilotSubmission, TaskPilotSubmissionDashboardView, TaskPilotSubmitError,
};
pub(crate) use reuse::{
    pilot_context_files_edit_history, pilot_requirement_edit_history,
    task_pilot_preparation_assessment,
};
pub(crate) use skip::{
    is_no_diff_task, no_diff_tag, no_pilot_tag, pilot_skip_history, refuse_unauthorized_pilot_skip,
    skips_pilot,
};
pub(crate) use source::{
    INSPECTION_PROOF_KEY, SourceSnapshot, inspection_proof_error, inspection_proof_required,
    is_commit_id, requested_base_branch, resolve_source_snapshot, tree_of,
    validate_task_pilot_base_branch,
};
pub(crate) use utility_warning::FOOTPRINT_UNRESOLVED;

// An entry point a shipped build reaches only through `exec`; fixtures drive it directly.
#[cfg(feature = "test-support")]
pub use admission::has_resolvable_pilot_admission_hold;
#[cfg(feature = "test-support")]
pub use blockers::task_pilot_blocker_warnings;

/// History event `system` records on a task whose task-pilot run finished
/// without deciding about it. Its typed decision names the run. Later drains
/// hold the task on it until a real change, whichever drain or standalone
/// run dispatched that pilot [ORB-19544].
pub(crate) const UNRESOLVED_PILOT_EVENT: &str = "task_pilot_unresolved";

/// Actor that seals a task-pilot replay receipt on its audit comment.
const PILOT_ACTOR: &str = "task-pilot";

/// The tag a `user_facing_ui` finding adds: tasks whose change a user sees.
const UI_TAG: &str = orbit_types::task::UI_TAG;

/// Field carrying the deterministic validation-tool feasibility findings, on
/// both a prepared task snapshot and the assessment apply reports for it
/// [ORB-11980].
pub(super) const VALIDATION_TOOL_WARNINGS: &str = "validation_tool_warnings";

/// Prepared-snapshot and partition field listing the `(criterion, tool)`
/// operator-only tool mentions the deterministic detector found, which the
/// pilot classifies in `operator_tool_classifications` [ORB-21291]. Written
/// only when a task has one, so other tasks keep their prepared shape.
pub(super) const OPERATOR_TOOL_CANDIDATES: &str = "operator_tool_candidates";

/// Prepared-snapshot field carrying the host-verified deterministic
/// `comment-hygiene` batch preparation result [ORB-26787]. Written only for
/// selector-free `comment-hygiene` chores.
pub(super) const COMMENT_HYGIENE_BATCH: &str = "comment_hygiene_batch";

/// Partition field mapping each qualifying `comment-hygiene` task ID to its
/// deterministic batch preparation payload [ORB-26787].
pub(super) const COMMENT_HYGIENE_BATCHES: &str = "comment_hygiene_batches";

/// Prepared-snapshot field carrying the effective `[workflow.agent_corpus]`
/// mapping for a task whose template depends on the corpus. Written whether
/// or not a mapping is set, and omitted for every other task.
pub(super) const AGENT_CORPUS_MAPPING: &str = "agent_corpus_mapping";

/// Partition field mapping each corpus-dependent task ID to the effective
/// `[workflow.agent_corpus]` mapping prepare stated for it.
pub(super) const AGENT_CORPUS_MAPPINGS: &str = "agent_corpus_mappings";

/// Prepared-snapshot fields carrying the task's durable context creation
/// grant: the exact selectors it authorizes and the identity of the record.
pub(super) const CONTEXT_CREATION_SELECTORS: &str = "context_creation_selectors";

pub(super) const CONTEXT_CREATION_IDENTITY: &str = "context_creation_identity";

/// Prepared-snapshot and partition field carrying the existing selectors
/// trusted preparation explicitly established as required changes.
pub(super) const REQUIRED_EXISTING_SELECTORS: &str = "required_existing_selectors";

/// Assessment fields apply attaches: granted creation targets the pilot
/// omitted and apply kept, and dropped missing selectors no grant covers,
/// each naming the operator reauthorization path.
pub(super) const CONTEXT_CREATION_RETAINED: &str = "context_creation_retained";

pub(super) const CONTEXT_REAUTHORIZATION_REQUIRED: &str = "context_reauthorization_required";

/// Assessment field apply attaches: a review-filed task's evidence selectors
/// the pilot omitted and apply kept.
pub(super) const CONTEXT_EVIDENCE_RETAINED: &str = "context_evidence_retained";

/// Optional agent-proposed selector/reason records, validated before review
/// evidence can leave the lock footprint and persisted in the assessment.
pub(super) const CONTEXT_EVIDENCE_DROPPED: &str = "context_evidence_dropped";

/// The pilot's finding that a review-filed bug's defect does not exist at
/// the pinned revision: null, or `{"evidence": "..."}` citing `path:line`.
/// Apply records it as a REJECTED finding verdict and rejects the task.
pub(super) const FINDING_INVALID: &str = "finding_invalid";

/// The pilot's typed finding that an acceptance criterion names behaviour
/// the pinned code or contract contradicts: an array of
/// `{"criterion": <1-based index>, "evidence": "..."}`. Every entry holds
/// promotion; there is no advisory opt-out. Absent or null on a historical
/// receipt reads as empty.
pub(super) const CONTRACT_CONFLICTS: &str = "contract_conflicts";

/// Assessment field apply attaches when it rewrote a model formatting slip
/// (today a scalar or missing `evidence_gaps`) instead of rejecting it.
pub(super) const PILOT_NORMALIZATIONS: &str = "pilot_normalizations";

/// The history entry recording that pilot run `run_id` left a task
/// undecided. The note keeps the JSON text history views have always shown;
/// readers take the run from the typed decision.
pub(crate) fn unresolved_pilot_entry(run_id: &str, at: DateTime<Utc>) -> TaskHistoryEntry {
    TaskHistoryEntry::new(at, SYSTEM_ACTOR_LABEL, UNRESOLVED_PILOT_EVENT)
        .with_note(Some(json!({ "pilot_run_id": run_id }).to_string()))
        .with_decision(Some(TaskDecision::PilotUnresolved {
            pilot_run_id: run_id.to_string(),
        }))
}

/// The run an undecided-pilot record names: its typed decision, or the JSON
/// note of a record written before the decision existed.
pub(crate) fn unresolved_pilot_run_id(entry: &TaskHistoryEntry) -> Option<Cow<'_, str>> {
    if entry.event != UNRESOLVED_PILOT_EVENT {
        return None;
    }
    match &entry.decision {
        Some(TaskDecision::PilotUnresolved { pilot_run_id }) => {
            Some(Cow::Borrowed(pilot_run_id.as_str()))
        }
        Some(_) => None,
        None => legacy_decision::unresolved_pilot_note_run_id(entry).map(Cow::Owned),
    }
}

/// Whether an automatic/child pilot selection may assess a task in `status`.
pub(crate) fn pilot_assessable_status(status: TaskStatus) -> bool {
    matches!(status, TaskStatus::Proposed | TaskStatus::Backlog)
}

/// Whether an explicit operator pilot selection (`orbit task repilot`,
/// `orbit.task.recover` action `repilot`, or `orbit run pilot --task <id>`)
/// may assess a task in `status`. Includes `review` so an operator can refresh
/// a stale pilot on a published PR before `source_repair` without discarding
/// the candidate or leaving `review`.
pub(crate) fn explicit_pilot_assessable_status(status: TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Proposed | TaskStatus::Backlog | TaskStatus::Review
    )
}

/// Task-pilot audit comments that carry a receipt, newest first.
///
/// Double-ended so `applied_material` can walk oldest first. Operation ids
/// are not proven unique on historical comments: the store refuses a second
/// atomic apply of the same event type, and a legacy text receipt can still
/// share an id with a later typed comment.
pub(super) fn pilot_receipts(
    comments: &[TaskComment],
) -> impl DoubleEndedIterator<Item = (&TaskComment, CommentReceipt<'_>)> + '_ {
    comments.iter().rev().filter_map(|comment| {
        if comment.by != PILOT_ACTOR {
            return None;
        }
        comment.receipt().map(|receipt| (comment, receipt))
    })
}

/// Operation id of the newest task-pilot receipt comment.
pub(crate) fn latest_pilot_operation_id(comments: &[TaskComment]) -> Option<&str> {
    pilot_receipts(comments)
        .next()
        .map(|(_, receipt)| receipt.operation_id)
}

/// Superseded task outcome whose object is `{task_id, outcome, reason, status, detail}`.
///
/// `source_superseded` omits `status`, and a task held by another pilot names
/// `run_id` instead. Those shapes stay at their call sites.
fn superseded_outcome(task_id: &str, reason: &str, status: TaskStatus, detail: &str) -> Value {
    json!({
        "task_id": task_id,
        "outcome": "superseded",
        "reason": reason,
        "status": status,
        "detail": detail,
    })
}

#[cfg(test)]
mod tests;

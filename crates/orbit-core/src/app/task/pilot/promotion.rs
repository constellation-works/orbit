//! The pilot findings that withhold a `proposed` → `backlog` promotion,
//! whichever authority asked for it.
//!
//! The CI sweep and an `--approve-proposed` drain decide differently about
//! what qualifies a task, but both refuse the same evidence: a duplicate, an
//! already-landed repair, or any conflict or holding warning finding. Both also
//! honour the filer's `no-auto-approve` opt-out and the tags
//! `workflow.approval_hold_tags` keeps for a person. Reading and validating those
//! findings lives here once so the two modes cannot drift.

use orbit_common::OrbitError;
use orbit_engine::DispatchError;
use orbit_store::RegisteredTaskResolution;
use orbit_types::task::{
    APPROVAL_HOLD_TAGS_KEY, NO_AUTO_APPROVE_TAG, NO_DRAIN_TAG, Task, TaskComment, TaskStatus,
    TaskType, is_valid_orb_task_id, normalize_task_tags,
};
use orbit_types::workflow::{DrainHoldFinding, normalize_instruction_tag};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::BTreeSet;

use super::drain_promotion::{ExplicitAssessmentReuse, PromotionPolicy, classify_reuse};
use super::feasibility::{CLAIMED_DECISION_ROUTE, SANDBOXED_GIT_METADATA};
use super::{CONTRACT_CONFLICTS, VALIDATION_TOOL_WARNINGS};
use crate::app::task::get_task_history;
use crate::app::task::has_open_plugin_decision;
use crate::app::task::pilot::observe_pilot_dependency_closure;
use crate::app::task::pilot::observe_task_pilot_comments;
use crate::app::task::pilot::pilot_dependency_closure;
use crate::app::task::pilot::resolve_task_pilot_comments;

/// Warning-shaped findings. `validation_tool_warnings` is the deterministic
/// boundary's own finding rather than the pilot's, but it withholds promotion
/// for the same reason the others do: the task would be admitted with an
/// acceptance check the implementation lane cannot run [ORB-11980].
/// `contract_conflicts` is the pilot's typed per-criterion contradiction
/// finding; it holds for the same reason and has no advisory opt-out.
pub(super) const WARNING_FIELDS: [&str; 7] = [
    "start_prerequisites",
    "blocked_by",
    "adr_conflicts",
    CONTRACT_CONFLICTS,
    "utility_warnings",
    "surface_warnings",
    VALIDATION_TOOL_WARNINGS,
];

/// The `hold` marker on the `utility_warnings` finding the apply boundary
/// writes when the pilot could not establish a task's lock footprint and so
/// returned `unassessed` for a task that keeps its assessed tier [ORB-22153].
/// The finding is independent of the tier and of the selectors, so it holds
/// promotion however either is set.
pub(crate) const FOOTPRINT_UNRESOLVED: &str = "footprint_unresolved";

/// The `hold` marker on the `utility_warnings` finding apply writes when the
/// description leaves an ownership or policy choice, or an unenumerated
/// surface a stop rule reaches, undecided [ORB-23255]. The finding holds
/// even when its text names a done or dependency task.
pub(crate) const UNDECIDED_CONSEQUENTIAL_DECISION: &str = "undecided_consequential_decision";

/// Findings whose named prerequisites may already be enforced or completed.
const PREREQUISITE_FIELDS: [&str; 3] = ["blocked_by", "utility_warnings", "surface_warnings"];

/// Guidance for reassessing a pilot warning or hold in attention items.
pub(crate) const PILOT_HOLD_CLEARANCE_SUMMARY: &str = concat!(
    "After editing the description, acceptance criteria or context_files, run `task repilot`; ",
    "automatic re-pilot depends on the routine. A comment alone does not clear the hold."
);

/// Classification for a proposal whose tag `workflow.approval_hold_tags` lists.
pub(crate) const APPROVAL_HOLD_TAG: &str = "approval_hold_tag";

/// Classification for a proposal waiting for a plugin decision.
pub(crate) const DECISION_PENDING: &str = "decision_pending";

/// `kind` of the readout finding for a proposed task whose pilot audit cannot
/// be resolved.
const PILOT_ASSESSMENT_UNAVAILABLE_KIND: &str = "pilot_assessment_unavailable";

pub(crate) struct PromotionFindings<'a> {
    pub(crate) duplicate_of: &'a Value,
    pub(crate) already_landed: &'a Value,
    /// One `{field, value}` entry per warning finding.
    pub(crate) warnings: Vec<Value>,
}

/// The assessment whose warning findings hold a `proposed` task's promotion:
/// the receipt that persisted it, the pilot run that wrote it, and the
/// findings that hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HeldPilotWarnings {
    /// Operation id of the task-pilot receipt carrying the assessment.
    pub(crate) operation_id: String,
    /// The task-pilot run that wrote the assessment, when the audit names it.
    pub(crate) pilot_run_id: Option<String>,
    /// Every holding finding, never empty.
    pub(crate) findings: Vec<DrainHoldFinding>,
}

/// The tag that keeps a proposal from every automatic promotion authority
/// until a person approves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AutoApprovalHold {
    /// `no-drain` or `no-auto-approve` when the filer opted out, otherwise
    /// [`APPROVAL_HOLD_TAG`].
    pub(crate) classification: &'static str,
    /// The tag that holds the proposal.
    pub(crate) tag: String,
}

impl AutoApprovalHold {
    /// The tag and what releases the proposal. `None` for a filer's opt-out,
    /// whose classification already is the tag.
    pub(crate) fn detail(&self) -> Option<String> {
        (self.classification == APPROVAL_HOLD_TAG).then(|| {
            format!(
                "tagged `{}`, which `{APPROVAL_HOLD_TAGS_KEY}` keeps from automatic approval; \
                 a person approves the task to release it",
                self.tag
            )
        })
    }

    /// [`Self::detail`] as hold evidence.
    pub(crate) fn evidence(&self) -> Value {
        self.detail().map_or(Value::Null, Value::String)
    }
}

/// Certify the latest assessment while the caller holds the proposal's
/// write lock and can commit the corresponding approval in that lock.
pub(crate) fn resident_promotion_assessment(
    rt: &crate::runtime::Run,
    task: &Task,
) -> Result<String, OrbitError> {
    let refused = |reason: &str| {
        OrbitError::PolicyDenied(format!("resident_held_promotion_refused: {reason}"))
    };
    if !matches!(
        task.task_type,
        TaskType::Bug | TaskType::Refactor | TaskType::Chore
    ) || task
        .tags
        .iter()
        .any(|tag| matches!(tag.as_str(), "breaking-change" | "design" | NO_DRAIN_TAG))
    {
        return Err(refused(
            "only bug, refactor or chore proposals without breaking-change, design or no-drain qualify",
        ));
    }
    let hold_tags = rt.base().approval_hold_tags();
    if let Some(tag) = configured_hold_tag(hold_tags, &task.tags) {
        return Err(refused(&format!(
            "`{tag}` is listed in `{APPROVAL_HOLD_TAGS_KEY}`, so a person approves the proposal"
        )));
    }
    if let Some(hold) = super::stable_tier_breaking_hold(rt.host(), task, &|| {
        get_task_history(rt.stored(), &task.id)
    })? {
        return Err(refused(&hold.detail()));
    }
    match classify_reuse(rt, task, true, PromotionPolicy::ResidentHeld)? {
        ExplicitAssessmentReuse::Promote { operation_id } => Ok(operation_id),
        ExplicitAssessmentReuse::Hold { reason, .. } => Err(refused(&format!(
            "the latest task pilot withholds approval ({reason}). Inspect the assessment or ask an operator to approve"
        ))),
        ExplicitAssessmentReuse::NotReusable => {
            Err(refused("the proposal needs a current, clean task pilot"))
        }
    }
}

/// Why `task` cannot start by one answer given to several proposals, or `None`
/// when its checks passed. Such an answer shows only names, so everything the
/// operator's own approval of one proposal overrides or warns about refuses it
/// here: a tag or a rule that keeps the task for a person, an open question, a
/// missing footprint, and any pilot warning. The caller holds the task's lock.
pub(crate) fn listed_start_refusal(
    rt: &crate::runtime::Run,
    task: &Task,
) -> Result<Option<String>, OrbitError> {
    if let Some(hold) = auto_approval_hold(rt.base().approval_hold_tags(), &task.tags) {
        return Ok(Some(format!(
            "its tag `{}` keeps it for a person",
            hold.tag
        )));
    }
    if let Some(hold) = super::stable_tier_breaking_hold(rt.host(), task, &|| {
        get_task_history(rt.stored(), &task.id)
    })? {
        return Ok(Some(hold.detail()));
    }
    if has_open_plugin_decision(rt.stored(), task)? {
        return Ok(Some("a question about it is still open".into()));
    }
    if super::verified_no_diff(rt.stored(), &task.id, task.status, &task.tags)?.is_some() {
        return Ok(Some("the task pilot found that it needs no change".into()));
    }
    if let Some(gap) =
        super::approval_readiness_gap(&task.tags, &task.context_files, task.complexity)
    {
        return Ok(Some(format!("it is not ready to start ({gap})")));
    }
    match classify_reuse(rt, task, true, PromotionPolicy::ResidentHeld)? {
        ExplicitAssessmentReuse::Promote { .. } => {}
        ExplicitAssessmentReuse::Hold { reason, .. } => {
            return Ok(Some(format!("the task pilot holds it ({reason})")));
        }
        ExplicitAssessmentReuse::NotReusable => {
            return Ok(Some("it has no current task pilot result".into()));
        }
    }
    let comments = super::get_task_pilot_comments(rt.stored(), &task.id)?;
    Ok(latest_warning_audit(task.status, &comments)
        .map(|_| "the task pilot has a warning about it".into()))
}

/// Holding pilot findings for a task, resolving assessment artifacts as
/// well as historical inline audits before classifying its latest receipt.
/// An audit that cannot be resolved (missing artifact, digest mismatch,
/// undecodable evidence) is reported as one unavailable finding for this
/// task alone, so list and show readers keep serving every other task.
/// Drain admission still fails closed on the same resolution.
pub fn task_pilot_warning_findings(
    rt: &crate::runtime::Stored,
    task: &orbit_types::task::Task,
    comments: &[TaskComment],
    is_done: &dyn Fn(&str) -> bool,
) -> Vec<DrainHoldFinding> {
    if task.status != TaskStatus::Proposed || super::is_no_diff_task(&task.tags) {
        return Vec::new();
    }
    match resolve_task_pilot_comments(rt, &task.id, comments) {
        Ok(resolved) => {
            let dependencies =
                pilot_dependency_closure(rt, task).unwrap_or_else(|_| task.dependencies());
            task_pilot_warnings(task.status, &resolved, &dependencies, is_done)
        }
        Err(_) => vec![pilot_assessment_unavailable()],
    }
}

/// Advisory warning read for a settled task display. Unreadable evidence
/// belongs to this task's readout, so neighboring rows remain available.
pub(crate) fn observe_task_pilot_warning_findings(
    rt: &crate::runtime::Stored,
    task: &Task,
    comments: &[TaskComment],
) -> Vec<DrainHoldFinding> {
    if task.status != TaskStatus::Proposed || super::is_no_diff_task(&task.tags) {
        return Vec::new();
    }
    let Ok(comments) = observe_task_pilot_comments(rt, &task.id, comments) else {
        return vec![pilot_assessment_unavailable()];
    };
    match observe_held_pilot_warnings(rt, task, &comments) {
        Ok(held) => held.map(|held| held.findings).unwrap_or_default(),
        Err(error) => {
            tracing::warn!(task_id = %task.id, %error, "pilot prerequisites unreadable");
            vec![DrainHoldFinding {
                kind: "pilot_prerequisites_unavailable".into(),
                text: "Pilot prerequisites could not be read.".into(),
            }]
        }
    }
}

/// Holding warnings from resolved receipts and settled prerequisite
/// bundles. Return an evidence failure so Attention can degrade its source.
pub(crate) fn observe_held_pilot_warnings(
    rt: &crate::runtime::Stored,
    task: &Task,
    comments: &[TaskComment],
) -> Result<Option<HeldPilotWarnings>, OrbitError> {
    if super::is_no_diff_task(&task.tags) {
        return Ok(None);
    }
    let Some((operation_id, audit)) = latest_warning_audit(task.status, comments) else {
        return Ok(None);
    };
    let dependencies = observe_pilot_dependency_closure(rt, task)?;
    let store = rt.stores().tasks();
    // The predicate asks about completion only when no graph edge
    // enforces the prerequisite. Capture any failed read at that point.
    let error = Cell::new(None);
    let held = classify_warning_audit(operation_id, &audit, &dependencies, &|id| {
        let observed = || {
            if let Some(found) = store.observe_task(id)? {
                return Ok(found.status == TaskStatus::Done);
            }
            Ok(matches!(
                store.observe_registered_task(id)?,
                RegisteredTaskResolution::Resolved(found) if found.status == TaskStatus::Done
            ))
        };
        observed().unwrap_or_else(|failure| {
            error.set(Some(failure));
            false
        })
    });
    match error.into_inner() {
        Some(error) => Err(error),
        None => Ok(held),
    }
}

fn pilot_assessment_unavailable() -> DrainHoldFinding {
    DrainHoldFinding {
        kind: PILOT_ASSESSMENT_UNAVAILABLE_KIND.into(),
        text: "pilot assessment unavailable: its artifact is missing, unreadable, or does not \
               match its receipt; re-pilot the task to rebuild it"
            .into(),
    }
}

/// Whether the assessment has warning entries to classify, including advisories.
pub(super) fn has_warning_entries(assessment: &Value) -> bool {
    WARNING_FIELDS.iter().any(|field| {
        assessment
            .get(*field)
            .is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty))
    })
}

/// The structured unresolved-footprint hold in an applied assessment.
pub(super) fn footprint_hold(assessment: &Value) -> Option<&Value> {
    footprint_marker(assessment)
}

/// The structured footprint hold marker in an assessment (`hold:
/// "footprint_unresolved"`).
pub(super) fn footprint_marker(assessment: &Value) -> Option<&Value> {
    assessment
        .get("utility_warnings")
        .and_then(Value::as_array)?
        .iter()
        .find(|finding| declares_unresolved_footprint("utility_warnings", finding))
}

/// Whether a finding carries the structured `footprint_unresolved` hold field.
fn declares_unresolved_footprint(field: &str, finding: &Value) -> bool {
    field == "utility_warnings"
        && finding.get("hold").and_then(Value::as_str) == Some(FOOTPRINT_UNRESOLVED)
}

/// Only surface and utility findings may explicitly be advisory. Legacy
/// strings and malformed findings hold by default; prerequisite, conflict,
/// typed hold and deterministic validation findings cannot opt out through
/// this flag.
pub(super) fn finding_holds_promotion(field: &str, finding: &Value) -> bool {
    declares_sandboxed_git_metadata(field, finding)
        || declares_claimed_decision_route(field, finding)
        || declares_unresolved_footprint(field, finding)
        || !(matches!(field, "surface_warnings" | "utility_warnings")
            && finding.get("holds_promotion").and_then(Value::as_bool) == Some(false)
            && finding
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.trim().is_empty()))
}

fn declares_sandboxed_git_metadata(field: &str, finding: &Value) -> bool {
    field == "utility_warnings" && finding["hold"] == SANDBOXED_GIT_METADATA
}

fn declares_claimed_decision_route(field: &str, finding: &Value) -> bool {
    field == "utility_warnings" && finding["hold"] == CLAIMED_DECISION_ROUTE
}

/// Plain or structured finding text, shared with warning normalization.
/// A typed `contract_conflicts` entry carries its text in `evidence`.
pub(super) fn warning_text(finding: &Value) -> Option<&str> {
    finding.as_str().or_else(|| {
        finding
            .get("text")
            .and_then(Value::as_str)
            .or_else(|| finding.get("evidence").and_then(Value::as_str))
    })
}

fn task_id_character(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '-' | '_')
}

/// Whole task ids named in `text`, under any valid task-id prefix.
pub(super) fn named_task_ids(text: &str) -> Vec<String> {
    text.split(|character| !task_id_character(character))
        .filter(|token| is_valid_orb_task_id(token))
        .map(str::to_string)
        .collect()
}

/// Whole task IDs named in one finding's text.
fn finding_task_ids(finding: &Value) -> Vec<String> {
    warning_text(finding)
        .map(named_task_ids)
        .unwrap_or_default()
}

/// Named tasks whose completion promotion checks must read under their locks.
/// Warning IDs do not create dependency edges; only `blocked_by` does that.
pub(super) fn promotion_task_ids(assessment: &Value) -> BTreeSet<String> {
    PREREQUISITE_FIELDS
        .iter()
        .flat_map(|field| {
            assessment[*field]
                .as_array()
                .into_iter()
                .flatten()
                .filter(move |finding| finding_holds_promotion(field, finding))
                .flat_map(finding_task_ids)
        })
        .collect()
}

/// Whether one `blocked_by` finding withholds promotion. A prerequisite
/// already enforced as a dependency edge (or already `done`, as `is_done`
/// reports it through the registered workspaces) holds nothing: the
/// dependency graph gates admission instead. Prose naming no task, a
/// missing task, or an unfinished task that is not a recorded dependency
/// still holds, because no edge enforces it.
pub(super) fn blocked_by_holds_promotion(
    finding: &Value,
    dependencies: &[String],
    is_done: &dyn Fn(&str) -> bool,
) -> bool {
    let ids = finding_task_ids(finding);
    ids.is_empty()
        || ids
            .iter()
            .any(|id| !dependencies.iter().any(|dep| dep == id) && !is_done(id))
}

/// Whether a finding carries the host marker for an undecided consequential
/// decision. The marker keeps the hold when the text names a done or
/// dependency task, the same way [`FOOTPRINT_UNRESOLVED`] does.
fn declares_undecided_consequential(finding: &Value) -> bool {
    finding.get("hold").and_then(Value::as_str) == Some(UNDECIDED_CONSEQUENTIAL_DECISION)
}

/// Whether `field`'s `finding` withholds promotion. Prerequisite, utility and
/// surface findings share the current dependency and completion exemption.
fn holds_promotion(
    field: &str,
    finding: &Value,
    dependencies: &[String],
    is_done: &dyn Fn(&str) -> bool,
) -> bool {
    finding_holds_promotion(field, finding)
        && (!PREREQUISITE_FIELDS.contains(&field)
            || declares_unresolved_footprint(field, finding)
            || declares_undecided_consequential(finding)
            || declares_sandboxed_git_metadata(field, finding)
            || declares_claimed_decision_route(field, finding)
            || blocked_by_holds_promotion(finding, dependencies, is_done))
}

/// Whether `tags` keep a proposal from automatic approval. The drain, its
/// readiness report, the CI sweep, attention, the resident's rights and an
/// act's approver all ask here, so they cannot differ. `no-drain` implies the filer's opt-out;
/// `hold_tags` is the admitted `workflow.approval_hold_tags`.
pub(crate) fn auto_approval_hold(
    hold_tags: &[String],
    tags: &[String],
) -> Option<AutoApprovalHold> {
    let opted_out = [NO_DRAIN_TAG, NO_AUTO_APPROVE_TAG]
        .into_iter()
        .find(|opt_out| tags.iter().any(|tag| tag == opt_out));
    if let Some(tag) = opted_out {
        return Some(AutoApprovalHold {
            classification: tag,
            tag: tag.to_string(),
        });
    }
    configured_hold_tag(hold_tags, tags).map(|tag| AutoApprovalHold {
        classification: APPROVAL_HOLD_TAG,
        tag: tag.to_string(),
    })
}

/// The first of `tags` that `workflow.approval_hold_tags` lists.
pub(crate) fn configured_hold_tag<'a>(hold_tags: &[String], tags: &'a [String]) -> Option<&'a str> {
    tags.iter()
        .find(|tag| is_configured_hold_tag(hold_tags, tag))
        .map(|tag| tag.trim())
}

/// Whether replacing the `stored` tags of a proposal with `requested` takes
/// off one that holds it for a person. Both sides take the persisted task-tag
/// form that the write stores, so an equivalent spelling keeps the hold.
pub(crate) fn drops_auto_approval_hold(
    hold_tags: &[String],
    stored: &[String],
    requested: &[String],
) -> bool {
    let kept = normalize_task_tags(requested.to_vec());
    let stored = normalize_task_tags(stored.to_vec());
    stored
        .iter()
        .any(|tag| is_auto_approval_hold_tag(hold_tags, tag) && !kept.contains(tag))
}

/// Whether `tag` is one a proposal must keep until a person approves it.
fn is_auto_approval_hold_tag(hold_tags: &[String], tag: &str) -> bool {
    matches!(tag, NO_AUTO_APPROVE_TAG | NO_DRAIN_TAG) || is_configured_hold_tag(hold_tags, tag)
}

fn is_configured_hold_tag(hold_tags: &[String], tag: &str) -> bool {
    normalize_instruction_tag(tag).is_some_and(|tag| hold_tags.contains(&tag))
}

/// Read the withholding findings from one validated assessment. A duplicate
/// or already-landed finding without concrete evidence is malformed output,
/// not a clean result.
pub(crate) fn promotion_findings<'a>(
    action: &str,
    task_id: &str,
    assessment: &'a Value,
    dependencies: &[String],
    is_done: &dyn Fn(&str) -> bool,
) -> Result<PromotionFindings<'a>, DispatchError> {
    let duplicate_of = assessment.get("duplicate_of").ok_or_else(|| {
        DispatchError::action_failed(action, format!("task {task_id} is missing duplicate_of"))
    })?;
    let already_landed = assessment.get("already_landed").ok_or_else(|| {
        DispatchError::action_failed(action, format!("task {task_id} is missing already_landed"))
    })?;
    for (field, value) in [
        ("duplicate_of", duplicate_of),
        ("already_landed", already_landed),
    ] {
        if !value.is_null() && !recommendation_has_evidence(value) {
            return Err(DispatchError::action_failed(
                action,
                format!("task {task_id} {field} finding must include concrete evidence"),
            ));
        }
    }
    let warnings = WARNING_FIELDS
        .iter()
        .flat_map(|field| {
            assessment
                .get(*field)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|value| holds_promotion(field, value, dependencies, is_done))
                .map(move |value| json!({ "field": field, "value": value }))
        })
        .collect();
    Ok(PromotionFindings {
        duplicate_of,
        already_landed,
        warnings,
    })
}

/// The warning findings an approval hold can show: one entry per warning-field
/// item, with the original kind and full text.
pub(crate) fn warning_hold_findings(
    assessment: &Value,
    dependencies: &[String],
    is_done: &dyn Fn(&str) -> bool,
) -> Vec<DrainHoldFinding> {
    WARNING_FIELDS
        .iter()
        .flat_map(|field| {
            assessment
                .get(*field)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|value| holds_promotion(field, value, dependencies, is_done))
                .filter_map(|value| {
                    finding_text(value).map(|text| DrainHoldFinding {
                        kind: (*field).to_string(),
                        text: if *field == CONTRACT_CONFLICTS {
                            match value.get("criterion").and_then(Value::as_u64) {
                                Some(criterion) => format!("criterion {criterion}: {text}"),
                                None => text,
                            }
                        } else {
                            text
                        },
                    })
                })
        })
        .collect()
}

/// Full text of a plain or structured warning item. Unrecognized
/// shapes use compact JSON so even a malformed historical finding is named.
fn finding_text(value: &Value) -> Option<String> {
    let raw = warning_text(value)
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| value.to_string());
    let text = raw.trim().to_string();
    (!text.is_empty()).then_some(text)
}

pub(crate) fn recommendation_has_evidence(value: &Value) -> bool {
    match value {
        Value::String(text) => !text.trim().is_empty(),
        Value::Object(fields) => fields
            .get("evidence")
            .is_some_and(recommendation_has_evidence),
        Value::Array(values) => {
            !values.is_empty() && values.iter().all(recommendation_has_evidence)
        }
        _ => false,
    }
}

/// Holding warnings from the task's latest durable pilot verification.
/// Ordinary edits and comments preserve the last findings until re-piloted;
/// a clean verification or leaving proposed clears the readout. No live
/// drain or drain-pass snapshot is needed, and advisory findings are excluded.
/// `comments` must contain resolved pilot audits; runtime readers resolve
/// artifact references before calling this pure classifier.
pub fn task_pilot_warnings(
    status: TaskStatus,
    comments: &[TaskComment],
    dependencies: &[String],
    is_done: &dyn Fn(&str) -> bool,
) -> Vec<DrainHoldFinding> {
    held_pilot_warnings(status, comments, dependencies, is_done)
        .map(|held| held.findings)
        .unwrap_or_default()
}

/// [`task_pilot_warnings`] with the assessment it read: `None` unless the
/// task is `proposed` and its latest pilot receipt holds promotion on at
/// least one warning finding.
pub(crate) fn held_pilot_warnings(
    status: TaskStatus,
    comments: &[TaskComment],
    dependencies: &[String],
    is_done: &dyn Fn(&str) -> bool,
) -> Option<HeldPilotWarnings> {
    let (operation_id, audit) = latest_warning_audit(status, comments)?;
    classify_warning_audit(operation_id, &audit, dependencies, is_done)
}

fn latest_warning_audit(status: TaskStatus, comments: &[TaskComment]) -> Option<(&str, Value)> {
    if status != TaskStatus::Proposed {
        return None;
    }
    let (_, receipt) = super::pilot_receipts(comments).next()?;
    let audit = serde_json::from_str::<Value>(receipt.body).ok()?;
    has_warning_entries(audit.get("assessment")?).then_some((receipt.operation_id, audit))
}

fn classify_warning_audit(
    operation_id: &str,
    audit: &Value,
    dependencies: &[String],
    is_done: &dyn Fn(&str) -> bool,
) -> Option<HeldPilotWarnings> {
    let findings = warning_hold_findings(audit.get("assessment")?, dependencies, is_done);
    (!findings.is_empty()).then(|| HeldPilotWarnings {
        operation_id: operation_id.to_string(),
        pilot_run_id: audit
            .get("pilot_run_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|run_id| !run_id.is_empty())
            .map(str::to_string),
        findings,
    })
}

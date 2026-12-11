//! Backlog holds from applied pilot findings, including assessments made
//! without lifecycle promotion. Native-host decisions follow unchanged findings;
//! other decisions are scoped to the latest assessment.

use orbit_common::OrbitError;
use orbit_common::governance::authorization::governed_tool;
use orbit_common::security::release::sha256_hex;
use orbit_store::contract::{TaskListFilter, TaskRow};
use orbit_types::identity::is_automation_actor;
use orbit_types::task::{
    ArtifactManifestFileV2, DecisionBinding, DecisionGate, DecisionRequest, DecisionRequestState,
    PILOT_ADMISSION_DECIDED_EVENT, PilotAdmissionOperatorRecord, PilotAdmissionVerdict, Task,
    TaskArtifact, TaskComment, TaskDecision, TaskHistoryEntry, TaskOsRequirement, TaskStatus,
    decision_requests_from_history,
};
use orbit_types::tool::McpCapability;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::holds::{
    HOST_OPERATIONAL_HELD, HostOperationalHold, NativeOsHold, OperatorValidationHold,
    OperatorValidationRequirement, PilotAdmissionHold,
};
use crate::OrbitRuntime;
use crate::app::task;
use crate::app::task::TaskRecords;
use crate::app::task::legacy_decision;
use crate::app::task::pilot::feasibility::sandboxed_git_metadata_warning;
use crate::app::task::pilot::promotion::{footprint_marker, warning_text};
use crate::app::task::{TaskUpdateParams, positive_validation_tools};
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Stored;

/// The trusted history events an operator decision on a hold records.
const OPERATOR_VALIDATION_RESOLVED: &str = "operator_validation_resolved";

const HOST_OPERATIONAL_RESOLVED: &str = "host_operational_resolved";

const NATIVE_OS_RESOLVED: &str = "native_os_requirement_resolved";

/// Assessment field in which the pilot classifies each detected operator-only
/// tool mention [ORB-21291]: `invoke` when validating the criterion means
/// running the tool, `subject` when the criterion names it only as what the
/// change edits (its code, description, schema, docs or tests).
pub(crate) const OPERATOR_TOOL_CLASSIFICATIONS: &str = "operator_tool_classifications";

/// One pilot classification of a detected `(criterion, tool)` mention.
#[derive(Deserialize)]
struct OperatorToolClassification {
    criterion: usize,
    tool: String,
    classification: String,
    #[serde(default)]
    reason: Option<String>,
}

/// Owner identities and audit reader for [`explicit_owner_host_claim_hold`].
pub(crate) struct OwnerHostClaimContext<'a> {
    pub(crate) owner_machine_id: Option<&'a str>,
    pub(crate) workspace_owner_machine_id: Option<&'a str>,
    pub(crate) audit:
        &'a dyn Fn(orbit_types::task::CommentReceipt<'_>) -> Result<Value, OrbitError>,
}

pub(crate) fn pilot_admission_hold(
    rt: &Host,
    task_id: &str,
) -> Result<Option<PilotAdmissionHold>, OrbitError> {
    let comments = task::get_task_comments(rt.stored(), task_id)?;
    let task = task::get_task(rt.stored(), task_id)?;
    pilot_admission_hold_in(rt, &task, &comments, &|| {
        task::get_task_history(rt.stored(), task_id)
    })
}

/// [`pilot_admission_hold`] over a task and comments the caller has
/// read, reading history through `history` only when a pilot receipt
/// needs it. Pull admission re-checks the candidate it is about to claim
/// this way, from the bundle its exclusive section already read, rather
/// than reading the store inside that section [ORB-14724].
pub(crate) fn pilot_admission_hold_in(
    rt: &Host,
    task: &Task,
    comments: &[TaskComment],
    history: &dyn Fn() -> Result<Vec<TaskHistoryEntry>, OrbitError>,
) -> Result<Option<PilotAdmissionHold>, OrbitError> {
    pilot_admission_hold_with_audit(rt, task, comments, history, &|receipt| {
        crate::app::task::pilot::task_pilot_audit(rt.stored(), &task.id, receipt)
    })
}

/// The same hold projection with an aggregate's artifact reader, so a
/// decision scan does not reopen the bundle for its pilot receipt.
pub(crate) fn pilot_admission_hold_with_audit(
    rt: &Host,
    task: &Task,
    comments: &[TaskComment],
    history: &dyn Fn() -> Result<Vec<TaskHistoryEntry>, OrbitError>,
    audit: &dyn Fn(orbit_types::task::CommentReceipt<'_>) -> Result<Value, OrbitError>,
) -> Result<Option<PilotAdmissionHold>, OrbitError> {
    // A no-diff task's result lies outside the repository, so its pilot
    // assessment no longer applies and holds nothing, `host_operational`
    // included.
    if crate::app::task::pilot::is_no_diff_task(&task.tags) {
        return Ok(None);
    }
    // [ORB-21238] An operator's `no-pilot` skip bypasses stale assessments
    // and ordinary pilot findings. A current host-operational hold is
    // checked below first because skipping a pilot cannot resolve the
    // owner-side condition it recorded.
    let material = validation_material(task);
    // Atomic pilot application seals an assessment artifact in a
    // task-pilot-authored comment carrying its replay receipt. Read that
    // durable evidence (or a legacy inline audit), not a history summary
    // or an uncommitted agent result. `pilot_receipts` is the only
    // actor-and-receipt filter. The newest receipt settles the read; an
    // undecodable body is an error, not a skip.
    if let Some((comment, receipt)) = crate::app::task::pilot::pilot_receipts(comments).next() {
        let audit = audit(receipt)?;
        let assessment = audit.get("assessment").ok_or_else(|| {
            OrbitError::Execution("pilot receipt is missing its assessment".into())
        })?;
        if crate::app::task::pilot::reuse::pilot_requirements_stale(
            task,
            &audit,
            receipt.operation_id,
            history,
        )? {
            if crate::app::task::pilot::skip::skips_pilot(&task.tags) {
                return Ok(None);
            }
            return Ok(Some(PilotAdmissionHold::StaleAssessment(format!(
                "The task description or acceptance criteria changed after its latest pilot. Dispatch is held until a new assessment completes. {}",
                crate::app::task::pilot::skip::pilot_hold_remedies(task)
            ))));
        }
        let operation_id = receipt.operation_id;
        if assessment["disposition"] == "host_operational"
            || audit
                .get("host_operational_hold")
                .is_some_and(|hold| !hold.is_null())
        {
            // New receipts seal the assessed material. Older receipts have
            // no snapshot: hold conservatively until admission or a trusted
            // operator decision records one. A generic `updated` event
            // cannot distinguish a re-scope from unrelated metadata edits.
            let task_history = history()?;
            let recorded = audit
                .get("host_operational_hold")
                .filter(|hold| !hold.is_null())
                .cloned()
                .or_else(|| {
                    task_history.iter().rev().find_map(|entry| {
                        if let Some((answered, hold, _)) =
                            operator_resolution(entry, HOST_OPERATIONAL_RESOLVED)
                        {
                            return (answered == operation_id).then_some(hold);
                        }
                        if !matches!(entry.by.as_str(), "system" | "task-pilot") {
                            return None;
                        }
                        let (handed_off, hold) =
                            operator_handoff_record(entry, HOST_OPERATIONAL_HELD)?;
                        (handed_off == operation_id).then_some(hold)
                    })
                });
            let hold = match recorded {
                Some(hold) => Some(serde_json::from_value::<HostOperationalHold>(hold).map_err(
                    |error| OrbitError::Execution(format!("decode host operational hold: {error}")),
                )?),
                None => Some(HostOperationalHold::new(
                    task,
                    assessment["evidence"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                )),
            };
            // The Git finding assesses the description and criteria, whose
            // freshness was checked above. Plan and selector edits leave
            // that instruction in place.
            if let Some(hold) = hold
                && (sandboxed_git_metadata_warning(assessment).is_some()
                    || hold.material == host_operational_material(task))
                && !operator_resolved(
                    &task_history,
                    HOST_OPERATIONAL_RESOLVED,
                    operation_id,
                    ("material", &hold.material),
                )
            {
                return Ok(Some(PilotAdmissionHold::HostOperational(hold)));
            }
        }
        if crate::app::task::pilot::skip::skips_pilot(&task.tags) {
            return Ok(None);
        }
        let operator_decision = operator_resolved(
            &history()?,
            OPERATOR_VALIDATION_RESOLVED,
            operation_id,
            ("material", &material),
        );
        let post_deploy =
            crate::app::task::pilot::post_deploy::requirements_from_audit(task, &audit)?;
        let is_candidate_requirement = |requirement: &OperatorValidationRequirement| {
            !post_deploy
                .iter()
                .any(|owed| owed.criterion == requirement.criterion)
        };
        if let Some(hold) = audit
            .get("operator_validation_hold")
            .filter(|hold| !hold.is_null())
        {
            let mut hold: OperatorValidationHold =
                serde_json::from_value(hold.clone()).map_err(|error| {
                    OrbitError::Execution(format!("decode operator validation hold: {error}"))
                })?;
            hold.requirements.retain(is_candidate_requirement);
            if hold.material == material && !hold.requirements.is_empty() && !operator_decision {
                return Ok(Some(PilotAdmissionHold::OperatorValidation(hold)));
            }
        } else if !operator_decision {
            // Older pilot audits have no material snapshot. They remain
            // current only while no document edit follows their receipt.
            let edited = history()?.iter().any(|event| {
                event.at > comment.at && matches!(event.event.as_str(), "updated" | "renamed")
            });
            if !edited {
                let mut registered = rt.allowlist_known_tool_names();
                registered.sort();
                let requirements = invoked_operator_requirements(
                    assessment,
                    operator_validation_requirements(task, &registered),
                )
                .into_iter()
                .filter(is_candidate_requirement)
                .collect::<Vec<_>>();
                if !requirements.is_empty() {
                    return Ok(Some(PilotAdmissionHold::OperatorValidation(
                        OperatorValidationHold::new(task, requirements),
                    )));
                }
            }
        }
        // Ranked after the other findings: it holds only some hosts, so a
        // duplicate or landed finding must not hide behind it.
        let native_os = match audit.get("native_os_hold").filter(|hold| !hold.is_null()) {
            Some(hold) => {
                let hold: NativeOsHold = serde_json::from_value(hold.clone()).map_err(|error| {
                    OrbitError::Execution(format!("decode native OS hold: {error}"))
                })?;
                let tags = TaskOsRequirement::from_tags(&task.tags);
                let current = hold.criteria == criteria_digest(task) && hold.outstanding(&tags);
                (current && !native_os_resolved(&history()?, &hold))
                    .then_some(PilotAdmissionHold::NativeOs(hold))
            }
            None => None,
        };
        if operator_overrode(&history()?, operation_id) {
            return Ok(feasibility_rules_hold(task, &audit).or(native_os));
        }
        for (field, hold) in [
            ("already_landed", PilotAdmissionHold::AlreadyLanded),
            ("duplicate_of", PilotAdmissionHold::Duplicate),
        ] {
            if assessment.get(field).is_some_and(|value| !value.is_null()) {
                return Ok(Some(hold));
            }
        }
        // The host's footprint marker holds like a finding: the task's
        // selectors are not a verified footprint. An advisory warning
        // carries no marker, so it holds nothing here.
        if let Some(finding) = footprint_marker(assessment) {
            return Ok(Some(PilotAdmissionHold::FootprintUnresolved(
                footprint_hold_detail(finding),
            )));
        }
        // A clear latest assessment supersedes any older finding. Unrelated
        // comments and metadata edits do not release an existing hold.
        return Ok(feasibility_rules_hold(task, &audit).or(native_os));
    }
    Ok(None)
}

fn feasibility_rules_hold(task: &Task, audit: &Value) -> Option<PilotAdmissionHold> {
    (matches!(task.status, TaskStatus::Proposed | TaskStatus::Backlog)
        && !crate::app::task::pilot::feasibility::feasibility_rules_current(audit))
    .then(|| {
        PilotAdmissionHold::StaleAssessment(format!(
            "The latest pilot did not assess the current feasibility rules. Dispatch is held until a new assessment completes. {}",
            crate::app::task::pilot::skip::pilot_hold_remedies(task)
        ))
    })
}

/// The current native-host hold in `audit`, ignoring the operator's
/// `no-pilot` skip.
///
/// Resident `promote_held` requires a current pilot free of unresolved
/// holds, while ordinary dispatch honors the `no-pilot` skip for routine
/// findings. The workflow-admission projection above respects that skip,
/// so this keeps native holds for the resident held-approval path only:
/// satisfaction through the matching `os:` tag, a criteria re-scope and
/// trusted resolutions still release the hold, exactly as the projection
/// judges them. Ordinary admission keeps its documented `no-pilot`
/// bypass; only the resident held-approval path calls this.
pub(crate) fn pilot_native_hold_ignoring_pilot_skip(
    _rt: &Base,
    task: &Task,
    audit: &Value,
    history: &dyn Fn() -> Result<Vec<TaskHistoryEntry>, OrbitError>,
) -> Result<Option<PilotAdmissionHold>, OrbitError> {
    let Some(hold) = audit.get("native_os_hold").filter(|hold| !hold.is_null()) else {
        return Ok(None);
    };
    let hold: NativeOsHold = serde_json::from_value(hold.clone())
        .map_err(|error| OrbitError::Execution(format!("decode native OS hold: {error}")))?;
    let tags = TaskOsRequirement::from_tags(&task.tags);
    let current = hold.criteria == criteria_digest(task) && hold.outstanding(&tags);
    if current && !native_os_resolved(&history()?, &hold) {
        return Ok(Some(PilotAdmissionHold::NativeOs(hold)));
    }
    Ok(None)
}

/// [`pilot_admission_hold_in`] with the artifact manifest of a row
/// the caller already read. `None` resolves a receipt through the
/// canonical bundle read.
pub(crate) fn pilot_admission_hold_with(
    rt: &Host,
    task: &Task,
    comments: &[TaskComment],
    history: &dyn Fn() -> Result<Vec<TaskHistoryEntry>, OrbitError>,
    manifest: Option<&[ArtifactManifestFileV2]>,
) -> Result<Option<PilotAdmissionHold>, OrbitError> {
    pilot_admission_hold_with_audit(rt, task, comments, history, &|receipt| {
        crate::app::task::pilot::task_pilot_audit_with(rt.stored(), &task.id, receipt, manifest)
    })
}

/// [`pilot_admission_hold`] from one listed row: the task, its
/// comments, its history and its manifest, with no further bundle read
/// unless a receipt names an artifact.
pub(crate) fn pilot_admission_hold_from_row(
    rt: &Host,
    row: &TaskRow,
) -> Result<Option<PilotAdmissionHold>, OrbitError> {
    let history = &row.history;
    pilot_admission_hold_with(
        rt,
        &row.task,
        &row.comments,
        &|| Ok(history.clone()),
        Some(&row.artifacts),
    )
}

/// Hold a non-owner remote claim when an acceptance criterion explicitly
/// requires execution or measurement on the workspace owner and has neither
/// a recorded machine requirement, a current `post_deploy` typing, an
/// operator resolution of that machine hold, nor a `no-pilot` skip.
pub(crate) fn explicit_owner_host_claim_hold(
    context: &OwnerHostClaimContext<'_>,
    task: &Task,
    comments: &[TaskComment],
    history: &dyn Fn() -> Result<Vec<TaskHistoryEntry>, OrbitError>,
    machine_id: Option<&str>,
) -> Result<Option<String>, OrbitError> {
    if crate::app::task::pilot::skip::skips_pilot(&task.tags) {
        return Ok(None);
    }
    let required = crate::app::task::pilot::explicit_owner_host_criteria(&task.acceptance_criteria);
    if required.is_empty() {
        return Ok(None);
    }
    let is_owner = machine_id.is_some_and(|machine| {
        context.owner_machine_id == Some(machine)
            || context.workspace_owner_machine_id == Some(machine)
    });
    if is_owner {
        return Ok(None);
    }
    let mut covered = Vec::new();
    if let Some((_, receipt)) = crate::app::task::pilot::pilot_receipts(comments).next() {
        let audit = (context.audit)(receipt)?;
        if !crate::app::task::pilot::reuse::pilot_requirements_stale(
            task,
            &audit,
            receipt.operation_id,
            history,
        )? {
            for owed in crate::app::task::pilot::post_deploy::requirements_from_audit(task, &audit)?
            {
                covered.push(owed.criterion);
            }
            if let Some(hold) = audit.get("native_os_hold").filter(|value| !value.is_null()) {
                let hold: NativeOsHold = serde_json::from_value(hold.clone()).map_err(|error| {
                    OrbitError::Execution(format!("decode native OS hold: {error}"))
                })?;
                if hold.criteria == criteria_digest(task) {
                    if native_os_resolved(&history()?, &hold) {
                        return Ok(None);
                    }
                    if let Some(machine) = &hold.machine {
                        covered.extend(machine.criteria.iter().copied());
                    }
                }
            }
        }
    }
    let uncovered = required
        .into_iter()
        .filter(|criterion| !covered.contains(criterion))
        .collect::<Vec<_>>();
    if uncovered.is_empty() {
        return Ok(None);
    }
    let label = crate::app::task::pilot::criteria_label(&uncovered);
    if context.owner_machine_id.is_none() && context.workspace_owner_machine_id.is_none() {
        return Ok(Some(format!(
            "Owner-host requirement: {label} explicitly requires execution or \
             measurement on the workspace owner, and this workspace has no owner machine \
             identity; a follower cannot claim it."
        )));
    }
    Ok(Some(format!(
        "Owner-host requirement: {label} explicitly requires execution or measurement on \
         the workspace owner and has no recorded machine requirement; a follower cannot satisfy \
         it. Re-pilot the task so `required_machine` routes it to the owner."
    )))
}

/// Backfill the typed record for a still-current legacy pilot receipt.
/// New pilot audits already committed this evidence atomically. This is
/// called only by admission, never by read-only readiness projections.
pub(crate) fn record_operator_validation_hold(
    rt: &Host,
    task_id: &str,
    hold: &OperatorValidationHold,
) -> Result<(), OrbitError> {
    record_pilot_operator_handoff(
        rt,
        task_id,
        &PilotAdmissionHold::OperatorValidation(hold.clone()),
    )
}

pub(crate) fn record_host_operational_hold(
    rt: &Host,
    task_id: &str,
    hold: &HostOperationalHold,
) -> Result<(), OrbitError> {
    record_pilot_operator_handoff(
        rt,
        task_id,
        &PilotAdmissionHold::HostOperational(hold.clone()),
    )
}

fn record_pilot_operator_handoff(
    rt: &Host,
    task_id: &str,
    hold: &PilotAdmissionHold,
) -> Result<(), OrbitError> {
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(task_id, &mut || {
            let Some(current) = pilot_admission_hold(rt, task_id)? else {
                return Ok(());
            };
            let comments = task::get_task_comments(rt.stored(), task_id)?;
            let operation_id = crate::app::task::pilot::latest_pilot_operation_id(&comments)
                .ok_or_else(|| {
                    OrbitError::Execution("operator handoff has no pilot receipt".into())
                })?;
            let Some((mut event, header)) = hold.operator_handoff(operation_id) else {
                return Ok(());
            };
            let Some((current_event, _)) = current.operator_handoff(operation_id) else {
                return Ok(());
            };
            if event.event != current_event.event || event.decision != current_event.decision {
                return Ok(());
            }
            if task::get_task_history(rt.stored(), task_id)?
                .iter()
                .any(|entry| records_operator_handoff(entry, &event))
            {
                return Ok(());
            }
            event.by = "system".into();
            let append_comments = vec![TaskComment {
                actor: None,
                at: event.at,
                by: event.by.clone(),
                message: format!("{header}\n{}", event.note.as_deref().unwrap_or_default()),
                operation_id: None,
            }];
            rt.stored().stores().task_records().update(
                task_id,
                crate::app::task::TaskRecordUpdateParams {
                    actor: "system".into(),
                    append_history: vec![event],
                    append_comments,
                    expected_status: Some(vec![TaskStatus::Backlog]),
                    ..Default::default()
                },
            )?;
            Ok(())
        })
}

/// Record operator handoffs for the backlog rows of one admission pass.
///
/// `order` is the listing order (newest `created_at`, then id). A missing
/// row is an in-flight bundle the listing sweep skips. A write still goes
/// through the locked recorder, which re-reads before it appends, so a
/// hold is recorded once. Returns the ids that took that path, whose
/// preloaded rows are stale.
pub(crate) fn record_pilot_handoffs_from_rows(
    rt: &Host,
    rows: &BTreeMap<String, Option<TaskRow>>,
    order: &[String],
) -> Result<Vec<String>, OrbitError> {
    let mut written = Vec::new();
    for id in order {
        let Some(row) = rows.get(id).and_then(Option::as_ref) else {
            continue;
        };
        let Some(hold) = pilot_admission_hold_from_row(rt, row)? else {
            continue;
        };
        let mut wrote = false;
        if matches!(
            hold,
            PilotAdmissionHold::OperatorValidation(_) | PilotAdmissionHold::HostOperational(_)
        ) && !handoff_recorded_in(&row.comments, &row.history, &hold)
        {
            record_pilot_operator_handoff(rt, id, &hold)?;
            wrote = true;
        }
        if hold.is_resolvable()
            && rt.base().decision_channel_enabled()
            && !pilot_decision_request_open(row)
        {
            raise_pilot_decision_request(rt, id)?;
            wrote = true;
        }
        if wrote {
            written.push(id.clone());
        }
    }
    Ok(written)
}

/// One lightweight row per backlog task, with operator handoffs recorded
/// from those rows and any row a write made stale refreshed.
///
/// A drain admission pass does this before its other task-store work, then
/// feeds the rows to the snapshot, so the pass reads each backlog bundle
/// once and a busy task-commit lock still stops the pass at this step.
/// Ids come from the index or from envelopes, not from bundle hydration.
pub(crate) fn load_backlog_handoff_rows(
    rt: &Host,
) -> Result<BTreeMap<String, Option<TaskRow>>, OrbitError> {
    let order = backlog_ids_for_handoff(rt.stored())?;
    let mut rows = BTreeMap::new();
    for id in &order {
        rows.insert(id.clone(), task::get_listed_task_row(rt.stored(), id)?);
    }
    let written = record_pilot_handoffs_from_rows(rt, &rows, &order)?;
    for id in &written {
        rows.insert(id.clone(), task::get_listed_task_row(rt.stored(), id)?);
    }
    Ok(rows)
}

/// The explicit-ship sweep. A drain pass keeps the rows from
/// [`load_backlog_handoff_rows`] instead of listing the backlog twice.
/// Discovery that builds an admission snapshot without those rows records
/// from the snapshot.
pub(crate) fn record_backlog_pilot_operator_handoffs(rt: &Host) -> Result<(), OrbitError> {
    load_backlog_handoff_rows(rt).map(|_| ())
}

/// Raise the one open decision request for `task_id`'s current pilot
/// admission hold, when the decision channel is enabled. A hold whose
/// `operation_id` already has an open request raises nothing; an
/// answered request for that operation does not suppress a fresh
/// request, because one assessment can persist successive holds and
/// answering one only resolves the hold admission then reported. A
/// newer assessment raises a fresh request and the earlier one then
/// reads as superseded. A hold no answer resolves (a stale assessment,
/// which needs a new pilot) raises nothing. Disabled, nothing is written.
pub(crate) fn raise_pilot_decision_request(rt: &Host, task_id: &str) -> Result<(), OrbitError> {
    if !rt.base().decision_channel_enabled() {
        return Ok(());
    }
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(task_id, &mut || {
            let Some(hold) =
                pilot_admission_hold(rt, task_id)?.filter(PilotAdmissionHold::is_resolvable)
            else {
                return Ok(());
            };
            let comments = task::get_task_comments(rt.stored(), task_id)?;
            let Some(operation_id) = crate::app::task::pilot::latest_pilot_operation_id(&comments)
            else {
                return Ok(());
            };
            let history = task::get_task_history(rt.stored(), task_id)?;
            let binding = DecisionBinding::PilotOperation {
                operation_id: operation_id.to_string(),
            };
            if decision_requests_from_history(
                &task::get_task(rt.stored(), task_id)?,
                &history,
                Some(operation_id),
                chrono::Utc::now(),
            )
            .iter()
            .any(|request| {
                request.binding == binding && request.state == DecisionRequestState::Open
            }) {
                return Ok(());
            }
            let now = chrono::Utc::now();
            let request = DecisionRequest::new(
                task_id.to_string(),
                DecisionGate::PilotAdmission,
                hold.decision_request_answers(),
                binding,
                "task_pilot".to_string(),
                now,
            )
            .with_category(&rt.base().workspace_id()?);
            rt.stored().stores().task_records().update(
                task_id,
                crate::app::task::TaskRecordUpdateParams {
                    actor: "task-pilot".into(),
                    append_history: vec![request.history_entry("task-pilot")],
                    ..Default::default()
                },
            )?;
            Ok(())
        })?;
    Ok(())
}

/// Whether the task currently carries a pilot-admission hold that an
/// evidenced operator `clear` or `approve-anyway` decision can resolve.
/// [`record_pilot_admission_as_human`] checks this before writing,
/// so a task with no matching hold is refused without a comment.
pub fn has_resolvable_pilot_admission_hold(rt: &Host, task_id: &str) -> Result<bool, OrbitError> {
    Ok(pilot_admission_hold(rt, task_id)?.is_some_and(|hold| hold.is_resolvable()))
}

/// Record an operator's pilot-admission decision as a trusted human write
/// under `actor_label`. A task with no resolvable hold is refused and
/// nothing is written. The comment is the record's canonical rendering.
pub fn record_pilot_admission_as_human(
    rt: &OrbitRuntime,
    task_id: &str,
    record: &PilotAdmissionOperatorRecord,
    actor_label: String,
) -> Result<Task, OrbitError> {
    if !has_resolvable_pilot_admission_hold(rt.host(), task_id)? {
        return Err(OrbitError::InvalidInput(format!(
            "task {task_id} has no pilot admission hold to record a decision for"
        )));
    }
    let params = TaskUpdateParams {
        comment: Some(record.comment()),
        ..TaskUpdateParams::default()
    };
    task::update_task_as_human(rt, task_id, params, actor_label)
}

/// Only the trusted human update path calls this. Agent-authored comment
/// text cannot mint a resolution event or satisfy an operator handoff.
/// Each typed hold records its own resolution event; one decision
/// resolves the hold admission currently reports. An `approve-anyway` or
/// `clear` of a duplicate or already-landed finding is recorded as
/// [`PILOT_ADMISSION_DECIDED_EVENT`]. Every event carries the decision as
/// [`TaskDecision::PilotAdmission`], which is what admission reads.
pub(crate) fn pilot_hold_resolution(
    rt: &Host,
    task: &Task,
    params: &crate::app::task::TaskUpdateParams,
    actor: &str,
) -> Result<Option<TaskHistoryEntry>, OrbitError> {
    let stated = params.comment.as_deref().and_then(stated_verdict);
    let (event, hold) = match pilot_admission_hold(rt, &task.id)? {
        Some(PilotAdmissionHold::OperatorValidation(hold)) => {
            (OPERATOR_VALIDATION_RESOLVED, Some(json!(hold)))
        }
        Some(PilotAdmissionHold::NativeOs(hold)) => (NATIVE_OS_RESOLVED, Some(json!(hold))),
        Some(PilotAdmissionHold::HostOperational(hold)) => {
            (HOST_OPERATIONAL_RESOLVED, Some(json!(hold)))
        }
        Some(
            PilotAdmissionHold::Duplicate
            | PilotAdmissionHold::AlreadyLanded
            | PilotAdmissionHold::FootprintUnresolved(_),
        ) if stated.is_some_and(|(verdict, _)| verdict.overrides_findings()) => {
            (PILOT_ADMISSION_DECIDED_EVENT, None)
        }
        _ => return Ok(None),
    };
    let rescoped = hold.is_some()
        && params
            .acceptance_criteria
            .as_ref()
            .is_some_and(|criteria| criteria != &task.acceptance_criteria);
    if !rescoped && stated.is_none() {
        return Ok(None);
    }
    // A typed hold's decision needs evidence; a duplicate or landed
    // override never has.
    if hold.is_some() && matches!(stated, Some((_, false))) {
        return Err(OrbitError::InvalidInput(
            "a task-pilot admission decision requires evidence after its first line".into(),
        ));
    }
    if let (Some((PilotAdmissionVerdict::Evaluated, _)), Some(message)) =
        (stated, params.comment.as_deref())
    {
        let evidence = message
            .split_once('\n')
            .map_or("", |(_, evidence)| evidence);
        let references_artifact = |artifacts: &[TaskArtifact]| {
            artifacts.iter().any(|artifact| {
                !artifact.path.trim().is_empty()
                    && !artifact.content.is_empty()
                    && evidence.contains(&artifact.path)
            })
        };
        if !references_artifact(&params.upsert_artifacts)
            && !references_artifact(&task::get_task_artifacts(rt.stored(), &task.id)?)
        {
            return Err(OrbitError::InvalidInput(
                "evaluated task-pilot admission decisions must reference a non-empty attached evaluation artifact"
                    .into(),
            ));
        }
    }
    let comments = task::get_task_comments(rt.stored(), &task.id)?;
    let operation_id =
        crate::app::task::pilot::latest_pilot_operation_id(&comments).ok_or_else(|| {
            OrbitError::Execution("task-pilot admission decision has no pilot receipt".into())
        })?;
    let verdict = match stated {
        Some((verdict, _)) if !rescoped => verdict,
        _ => PilotAdmissionVerdict::Rescope,
    };
    let header = params
        .comment
        .as_deref()
        .and_then(|message| message.lines().next())
        .map(str::trim);
    Ok(Some(
        TaskHistoryEntry::new(chrono::Utc::now(), actor, event)
            // For people, and for a binary that predates the typed decision.
            .with_note(Some(
                json!({
                    "operation_id": operation_id,
                    "decision": if rescoped { "rescope" } else { header.unwrap_or_default() },
                    "hold": hold, "evidence": params.comment,
                })
                .to_string(),
            ))
            .with_decision(Some(TaskDecision::PilotAdmission {
                operation_id: operation_id.to_string(),
                verdict,
                hold,
            })),
    ))
}

/// Whether a task-pilot assessment has been applied to the task: it
/// carries a task-pilot receipt comment [ORB-15191]. A backlog task the
/// pilot assessed and still left without selectors is one it declined to
/// prepare, so admission stops waiting for it.
pub(crate) fn task_pilot_assessed(rt: &Stored, task_id: &str) -> Result<bool, OrbitError> {
    let comments = task::get_task_comments(rt, task_id)?;
    Ok(crate::app::task::pilot::pilot_receipts(&comments)
        .next()
        .is_some())
}

/// Typed operator requirements derived directly from positive mentions of registered tools
/// that are governed operations reserved for non-agent capabilities.
pub(crate) fn operator_validation_requirements(
    task: &Task,
    registered: &[String],
) -> Vec<OperatorValidationRequirement> {
    positive_validation_tools(task, registered)
        .into_iter()
        .filter(|(_, tool)| {
            governed_tool(tool)
                .is_some_and(|operation| !operation.allowed.contains(&McpCapability::Agent))
        })
        .map(|(criterion, tool)| OperatorValidationRequirement {
            criterion,
            tool: tool.into(),
        })
        .collect()
}

/// Whether `assessment` classifies `requirement` as the change's subject.
///
/// Fails safe: a missing field, no reasoned `subject` entry, a `subject`
/// without a reason, or any well-formed `invoke` (or unknown) classification
/// for the same mention keeps the requirement, so the task holds as before.
/// A malformed entry is skipped: it cannot keep a requirement that a
/// well-formed, reasoned `subject` entry for the same mention drops.
fn classified_as_subject(assessment: &Value, requirement: &OperatorValidationRequirement) -> bool {
    let Some(entries) = assessment
        .get(OPERATOR_TOOL_CLASSIFICATIONS)
        .and_then(Value::as_array)
    else {
        return false;
    };
    let mut subject = false;
    for entry in entries {
        let Ok(entry) = OperatorToolClassification::deserialize(entry) else {
            continue;
        };
        if entry.criterion != requirement.criterion || entry.tool != requirement.tool {
            continue;
        }
        let reasoned = entry
            .reason
            .as_deref()
            .is_some_and(|reason| !reason.trim().is_empty());
        if entry.classification == "subject" && reasoned {
            subject = true;
        } else {
            return false;
        }
    }
    subject
}

/// The detected operator requirements the pilot did not classify as the
/// change's subject: only those hold admission as an operator handoff.
pub(crate) fn invoked_operator_requirements(
    assessment: &Value,
    requirements: Vec<OperatorValidationRequirement>,
) -> Vec<OperatorValidationRequirement> {
    requirements
        .into_iter()
        .filter(|requirement| !classified_as_subject(assessment, requirement))
        .collect()
}

/// Status, priority, attribution, comments and execution evidence are not
/// assessed validation material; editing them must not release a hold.
pub(in crate::app::task::pilot) fn validation_material(task: &Task) -> String {
    sha256_hex(
        json!({
            "title": task.title, "description": task.description,
            "acceptance_criteria": task.acceptance_criteria, "plan": task.plan,
            "context_files": task.context_files, "complexity": task.complexity,
            "tags": task.tags, "required_tools": task.required_tools,
            "relations": task.relations,
        })
        .to_string()
        .as_bytes(),
    )
}

/// The `no-pilot` tag changes pilot policy, not the owner-side work a
/// `host_operational` finding requires, so it cannot rescope that hold.
pub(in crate::app::task::pilot) fn host_operational_material(task: &Task) -> String {
    let mut assessed = task.clone();
    assessed.tags.retain(|tag| tag != "no-pilot");
    validation_material(&assessed)
}

/// What a [`NativeOsHold`] assessed: editing any acceptance criterion is a
/// re-scope that releases it.
pub(in crate::app::task::pilot) fn criteria_digest(task: &Task) -> String {
    sha256_hex(json!(task.acceptance_criteria).to_string().as_bytes())
}

/// Whether `history` holds a trusted operator resolution `event` of the hold
/// that `operation_id`'s receipt persisted, while `scope` (a field of that
/// hold and its current value) still matches.
fn operator_resolved(
    history: &[TaskHistoryEntry],
    event: &str,
    operation_id: &str,
    (field, current): (&str, &str),
) -> bool {
    history
        .iter()
        .filter_map(|entry| trusted_operator_resolution(entry, event))
        .any(|(answered, hold)| answered == operation_id && hold[field] == current)
}

/// Native-host decisions answer the finding, independently of its pilot pass.
fn native_os_resolved(history: &[TaskHistoryEntry], hold: &NativeOsHold) -> bool {
    history
        .iter()
        .filter_map(|entry| trusted_operator_resolution(entry, NATIVE_OS_RESOLVED))
        .filter_map(|(_, hold)| serde_json::from_value::<NativeOsHold>(hold).ok())
        .any(|resolved| hold.same_finding(&resolved))
}

/// An operator's resolution `event` that decided its hold: the pilot receipt
/// it answers and the hold it resolved.
fn trusted_operator_resolution(entry: &TaskHistoryEntry, event: &str) -> Option<(String, Value)> {
    let (operation_id, hold, decided) = operator_resolution(entry, event)?;
    decided.then_some((operation_id, hold))
}

/// An operator's resolution `event`, decided or a rescope: the pilot receipt
/// it answers, the hold it recorded, and whether it decided that hold.
fn operator_resolution(entry: &TaskHistoryEntry, event: &str) -> Option<(String, Value, bool)> {
    if entry.event != event || entry.by.trim().is_empty() || is_automation_actor(&entry.by) {
        return None;
    }
    match &entry.decision {
        Some(TaskDecision::PilotAdmission {
            operation_id,
            verdict,
            hold,
        }) => Some((
            operation_id.clone(),
            hold.clone().unwrap_or_default(),
            *verdict != PilotAdmissionVerdict::Rescope,
        )),
        _ => None,
    }
}

/// The pilot receipt and hold an operator handoff `event` entry records: its
/// typed decision, or the JSON note of an entry an older binary wrote.
fn operator_handoff_record(entry: &TaskHistoryEntry, event: &str) -> Option<(String, Value)> {
    if entry.event != event {
        return None;
    }
    match &entry.decision {
        Some(TaskDecision::PilotOperatorHandoff { operation_id, hold }) => {
            Some((operation_id.clone(), hold.clone()))
        }
        Some(_) => None,
        None => legacy_decision::pilot_operator_handoff_note(entry),
    }
}

/// Whether `entry` already records the operator handoff `handoff` would
/// append: the same event, pilot receipt and hold.
fn records_operator_handoff(entry: &TaskHistoryEntry, handoff: &TaskHistoryEntry) -> bool {
    let Some(TaskDecision::PilotOperatorHandoff { operation_id, hold }) = &handoff.decision else {
        return false;
    };
    operator_handoff_record(entry, &handoff.event).is_some_and(|(recorded, recorded_hold)| {
        recorded == *operation_id && recorded_hold == *hold
    })
}

/// Whether `hold`'s operator handoff is already in `history`. A hold with no
/// handoff event counts as recorded. Missing the receipt counts as not, so
/// the locked write still runs and reports that.
fn handoff_recorded_in(
    comments: &[TaskComment],
    history: &[TaskHistoryEntry],
    hold: &PilotAdmissionHold,
) -> bool {
    let Some(operation_id) = crate::app::task::pilot::latest_pilot_operation_id(comments) else {
        return false;
    };
    let Some((event, _)) = hold.operator_handoff(operation_id) else {
        return true;
    };
    history
        .iter()
        .any(|entry| records_operator_handoff(entry, &event))
}

/// Whether `row` already has an open decision request for its latest pilot
/// receipt. No receipt is not open: the locked raise then reports it.
fn pilot_decision_request_open(row: &TaskRow) -> bool {
    let Some(operation_id) = crate::app::task::pilot::latest_pilot_operation_id(&row.comments)
    else {
        return false;
    };
    let binding = DecisionBinding::PilotOperation {
        operation_id: operation_id.to_string(),
    };
    decision_requests_from_history(
        &row.task,
        &row.history,
        Some(operation_id),
        chrono::Utc::now(),
    )
    .iter()
    .any(|request| request.binding == binding && request.state == DecisionRequestState::Open)
}

/// Backlog ids in listing order, from the index when it can answer and
/// otherwise from envelopes. Neither reads a task bundle.
fn backlog_ids_for_handoff(runtime: &Stored) -> Result<Vec<String>, OrbitError> {
    let filter = TaskListFilter {
        statuses: Some(vec![TaskStatus::Backlog]),
        ..Default::default()
    };
    if let Some(keys) = task::task_candidate_keys(runtime, &filter, usize::MAX)? {
        let mut items = keys.items;
        items.sort_by(|left, right| {
            right
                .created_at
                .cmp(&left.created_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        return Ok(items.into_iter().map(|key| key.id).collect());
    }
    let mut tasks = task::list_task_metadata(runtime)?;
    tasks.retain(|task| task.status == TaskStatus::Backlog);
    tasks.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(tasks.into_iter().map(|task| task.id).collect())
}

/// Whether an operator's `approve-anyway` or `clear` answers the pilot
/// receipt `operation_id`, releasing its duplicate and already-landed findings.
fn operator_overrode(history: &[TaskHistoryEntry], operation_id: &str) -> bool {
    history.iter().any(|entry| {
        !entry.by.trim().is_empty()
            && !is_automation_actor(&entry.by)
            && matches!(
                &entry.decision,
                Some(TaskDecision::PilotAdmission { operation_id: answered, verdict, .. })
                    if answered == operation_id && verdict.overrides_findings()
            )
    })
}

/// What an operator reads for a footprint hold: the finding's own text, then
/// the ways to release it.
fn footprint_hold_detail(finding: &Value) -> String {
    let text =
        warning_text(finding).unwrap_or("The pilot could not establish the task's lock footprint.");
    format!(
        "{text} Dispatch is held until a new assessment establishes a bounded footprint, or an operator records `task-pilot-admission: approve-anyway` or `task-pilot-admission: clear` as a comment's first line. A later assessment supersedes that decision."
    )
}

/// The verdict an operator's decision comment states on its first line, and
/// whether evidence follows it.
fn stated_verdict(message: &str) -> Option<(PilotAdmissionVerdict, bool)> {
    let mut lines = message.lines();
    let verdict = PilotAdmissionVerdict::from_header(lines.next().unwrap_or_default())?;
    Some((verdict, lines.any(|line| !line.trim().is_empty())))
}

//! Operator handoffs and decision requests a held backlog task records, and the
//! history that resolves them.

use orbit_common::OrbitError;
use orbit_common::governance::authorization::governed_tool;
use orbit_common::security::release::sha256_hex;
use orbit_store::contract::{TaskListFilter, TaskRow};
use orbit_types::identity::{RecordActorKind, is_automation_actor};
use orbit_types::task::{
    DecisionBinding, DecisionGate, DecisionRequest, DecisionRequestState,
    PILOT_ADMISSION_DECIDED_EVENT, PilotAdmissionOperatorRecord, PilotAdmissionVerdict,
    TAGS_CHANGED_EVENT, Task, TaskArtifact, TaskComment, TaskDecision, TaskHistoryEntry,
    TaskStatus, decision_requests_from_history, is_human_attributed_task_actor,
};
use orbit_types::tool::McpCapability;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::hold::{
    HOST_OPERATIONAL_RESOLVED, OPERATOR_VALIDATION_RESOLVED, OperatorToolClassification,
    STABLE_TIER_BREAKING_RESOLVED, has_stable_tier_breaking_tag, pilot_admission_hold,
    pilot_admission_hold_from_row,
};
use crate::app::task;
use crate::app::task::TaskRecords;
use crate::app::task::legacy_decision;
use crate::app::task::pilot::admission::holds::{
    HostOperationalHold, NativeOsHold, OperatorValidationHold, OperatorValidationRequirement,
    PilotAdmissionHold, StableTierBreakingHold,
};
use crate::app::task::{TaskUpdateParams, positive_validation_tools};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

const NATIVE_OS_RESOLVED: &str = "native_os_requirement_resolved";

/// Assessment field in which the pilot classifies each detected operator-only
/// tool mention [ORB-21291]: `invoke` when validating the criterion means
/// running the tool, `subject` when the criterion names it only as what the
/// change edits (its code, description, schema, docs or tests).
pub(crate) const OPERATOR_TOOL_CLASSIFICATIONS: &str = "operator_tool_classifications";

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
    rt: &Run,
    task_id: &str,
    record: &PilotAdmissionOperatorRecord,
    actor_label: String,
) -> Result<Task, OrbitError> {
    if !is_human_attributed_task_actor(&actor_label) {
        return Err(OrbitError::PolicyDenied(format!(
            "pilot admission decisions require a human operator actor; `{}` is not permitted",
            actor_label.trim()
        )));
    }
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
    let (event, hold, allow_rescope, require_pilot_receipt) =
        match pilot_admission_hold(rt, &task.id)? {
            Some(PilotAdmissionHold::StableTierBreaking(hold))
                if stated.is_some_and(|(verdict, _)| verdict.overrides_findings()) =>
            {
                if !is_human_attributed_task_actor(actor) {
                    return Ok(None);
                }
                (
                    STABLE_TIER_BREAKING_RESOLVED,
                    Some(json!(hold)),
                    false,
                    false,
                )
            }
            Some(PilotAdmissionHold::OperatorValidation(hold)) => {
                (OPERATOR_VALIDATION_RESOLVED, Some(json!(hold)), true, true)
            }
            Some(PilotAdmissionHold::NativeOs(hold)) => {
                (NATIVE_OS_RESOLVED, Some(json!(hold)), true, true)
            }
            Some(PilotAdmissionHold::HostOperational(hold)) => {
                (HOST_OPERATIONAL_RESOLVED, Some(json!(hold)), true, true)
            }
            Some(
                PilotAdmissionHold::Duplicate
                | PilotAdmissionHold::AlreadyLanded
                | PilotAdmissionHold::FootprintUnresolved(_),
            ) if stated.is_some_and(|(verdict, _)| verdict.overrides_findings()) => {
                (PILOT_ADMISSION_DECIDED_EVENT, None, false, true)
            }
            _ => return Ok(None),
        };
    let rescoped = allow_rescope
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
    let operation_id = match crate::app::task::pilot::latest_pilot_operation_id(&comments) {
        Some(operation_id) => operation_id.to_string(),
        None if !require_pilot_receipt => String::new(),
        None => {
            return Err(OrbitError::Execution(
                "task-pilot admission decision has no pilot receipt".into(),
            ));
        }
    };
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
                operation_id,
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
pub(super) fn operator_resolved(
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
pub(super) fn native_os_resolved(history: &[TaskHistoryEntry], hold: &NativeOsHold) -> bool {
    history
        .iter()
        .filter_map(|entry| trusted_operator_resolution(entry, NATIVE_OS_RESOLVED))
        .filter_map(|(_, hold)| serde_json::from_value::<NativeOsHold>(hold).ok())
        .any(|resolved| hold.same_finding(&resolved))
}

/// Whether `history` carries a standing human-attributed typed sign-off for a
/// `stable-tier-breaking` hold. Re-adding the `stable-tier-breaking` tag after
/// it was absent requires a fresh sign-off; text edits and newer pilot runs do
/// not supersede it.
pub(super) fn stable_tier_breaking_resolved(history: &[TaskHistoryEntry]) -> bool {
    let mut signed_off = false;
    for entry in history {
        if entry.event == TAGS_CHANGED_EVENT
            && let Some(TaskDecision::TagsChanged(changed)) = &entry.decision
            && !has_stable_tier_breaking_tag(&changed.previous)
            && has_stable_tier_breaking_tag(&changed.tags)
        {
            signed_off = false;
            continue;
        }
        if entry.event != STABLE_TIER_BREAKING_RESOLVED
            || !is_human_attributed_task_actor(&entry.by)
            || entry
                .actor
                .as_deref()
                .is_some_and(|actor| actor.actor_kind != RecordActorKind::Human)
        {
            continue;
        }
        if matches!(
            &entry.decision,
            Some(TaskDecision::PilotAdmission { verdict, hold, .. })
                if verdict.overrides_findings()
                    && hold
                        .as_ref()
                        .and_then(|value| {
                            serde_json::from_value::<StableTierBreakingHold>(value.clone()).ok()
                        })
                        .is_some()
        ) {
            signed_off = true;
        }
    }
    signed_off
}

/// An operator's resolution `event` that decided its hold: the pilot receipt
/// it answers and the hold it resolved.
fn trusted_operator_resolution(entry: &TaskHistoryEntry, event: &str) -> Option<(String, Value)> {
    let (operation_id, hold, decided) = operator_resolution(entry, event)?;
    decided.then_some((operation_id, hold))
}

/// An operator's resolution `event`, decided or a rescope: the pilot receipt
/// it answers, the hold it recorded, and whether it decided that hold.
pub(super) fn operator_resolution(
    entry: &TaskHistoryEntry,
    event: &str,
) -> Option<(String, Value, bool)> {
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
pub(super) fn operator_handoff_record(
    entry: &TaskHistoryEntry,
    event: &str,
) -> Option<(String, Value)> {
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

/// The verdict an operator's decision comment states on its first line, and
/// whether evidence follows it.
fn stated_verdict(message: &str) -> Option<(PilotAdmissionVerdict, bool)> {
    let mut lines = message.lines();
    let verdict = PilotAdmissionVerdict::from_header(lines.next().unwrap_or_default())?;
    Some((verdict, lines.any(|line| !line.trim().is_empty())))
}

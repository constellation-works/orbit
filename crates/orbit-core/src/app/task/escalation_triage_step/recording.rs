//! List and record pilot-warning triage decisions.

use chrono::{SecondsFormat, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{
    DecisionAction, DecisionAnswer, DecisionBinding, DecisionGate, DecisionOption, DecisionRequest,
    Task, TaskComment, TaskHistoryEntry, TaskStatus, decision_option_answers,
};
use serde_json::{Value, json};

use super::candidacy::pilot_warning_candidacy_of;
use super::{
    PILOT_WARNING_TRIAGED_EVENT, PilotWarningCandidacy, PilotWarningDecision,
    PilotWarningTriageRequest,
};
use crate::app::task;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::TaskListFilter;
use crate::app::task::TaskRecordUpdateParams as StoreTaskUpdateParams;
use crate::app::task::TaskRecords;
use crate::app::task::pilot::HeldPilotWarnings;
use crate::runtime::Stored;

/// The lane's candidate list as JSON: every `proposed` task whose latest
/// assessment holds on warnings, with the holding findings quoted, and
/// the held ones it excludes with why.
pub fn pilot_warning_candidates_json(rt: &Stored) -> Result<Value, OrbitError> {
    let mut envelopes = task::task_candidates(
        rt,
        &TaskListFilter {
            statuses: Some(vec![TaskStatus::Proposed]),
            ..Default::default()
        },
        usize::MAX,
    )?
    .items;
    envelopes.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then(left.id.cmp(&right.id))
    });
    let mut qualifying = Vec::new();
    let mut excluded = Vec::new();
    for envelope in envelopes {
        let task = task::get_task(rt, &envelope.id)?;
        match pilot_warning_candidacy_of(rt, &task)? {
            PilotWarningCandidacy::Qualifies(held) => qualifying.push(json!({
                "task_id": task.id,
                "title": task.title,
                "operation_id": held.operation_id,
                "pilot_run_id": held.pilot_run_id,
                "findings": held.findings,
            })),
            PilotWarningCandidacy::NotHeld => {}
            other => excluded.push(json!({
                "task_id": task.id,
                "why": other.as_str(),
                "detail": other.detail(),
            })),
        }
    }
    Ok(json!({
        "subject": "pilot_warning",
        "qualifying": qualifying,
        "excluded": excluded,
    }))
}

/// Record the lane's decision on `request.task_id`'s held assessment,
/// under the task write lock: one comment, at most one decision request and
/// one `PILOT_WARNING_TRIAGED_EVENT` marker, nothing else. Refused unless
/// the held assessment awaits triage: no marker names it and no operator
/// has decided it.
pub fn record_pilot_warning_triage(
    host: &crate::runtime::Host,
    request: &PilotWarningTriageRequest,
) -> Result<Value, OrbitError> {
    let rt = host.stored();
    let (disposition, outcome, summary, answers, recommended, human_action) =
        match &request.decision {
            PilotWarningDecision::Propose {
                summary,
                options,
                recommended,
            } => {
                let summary = triage_text(summary, "summary")?;
                let answers = decision_option_answers(options, *recommended)
                    .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
                (
                    "decision",
                    "proposed",
                    summary,
                    answers,
                    Some(recommended.to_string()),
                    None,
                )
            }
            PilotWarningDecision::Report {
                human_action,
                summary,
            } => {
                let human_action = triage_text(human_action, "reason")?;
                let summary = match summary {
                    Some(summary) => triage_text(summary, "summary")?,
                    None => human_action.clone(),
                };
                (
                    "human_only",
                    "reported",
                    summary,
                    vec![DecisionAnswer {
                        risk_tier: Default::default(),
                        id: "done".to_string(),
                        label: "Done — approve into backlog".to_string(),
                        consequence: "Confirms the action was taken; the task is approved \
                                      into the backlog."
                            .to_string(),
                        option: Some(DecisionOption {
                            summary: "Done — approve into backlog".to_string(),
                            rewrite: None,
                            action: Some(DecisionAction::Requeue),
                        }),
                        acts: Vec::new(),
                    }],
                    Some("done".to_string()),
                    Some(human_action),
                )
            }
        };
    rt.ensure_coordination_task_write_permitted()?;
    let id = request.task_id.as_str();
    let mut answer = None;
    rt.stores().tasks().with_task_write_lock(id, &mut || {
        let task = task::get_task(rt, id)?;
        let held = match pilot_warning_candidacy_of(rt, &task)? {
            PilotWarningCandidacy::Qualifies(held) => held,
            other => {
                return Err(OrbitError::InvalidInput(format!(
                    "{id} has no pilot warning hold awaiting triage: {}; nothing was recorded",
                    other.detail()
                )));
            }
        };
        let plugin_request_open = task::has_open_plugin_decision(rt, &task)?;
        let outcome = if plugin_request_open && disposition == "decision" {
            "decision_pending"
        } else {
            outcome
        };
        let mut approval = None;
        let decision = if plugin_request_open {
            None
        } else {
            let mut decision = DecisionRequest::new(
                task.id.clone(),
                DecisionGate::ProposedApproval,
                answers.clone(),
                DecisionBinding::for_task(&task, None),
                "pilot_warning_triage".to_string(),
                Utc::now(),
            )
            .with_summary(summary.clone(), recommended.clone())
            .with_category(&rt.base().workspace_id()?);
            if let Some(action) = &human_action {
                decision = decision.with_human_action(action.clone());
            }
            approval = task::warning_approval::offer(host, &task, &held, &mut decision)?;
            Some(decision)
        };
        let mut comment = format!(
            "pilot_warning_triage disposition={disposition} outcome={outcome} by={}\n\
             summary: {summary}",
            request.requested_by
        );
        if let Some(decision) = &decision {
            comment.push_str(&format!("\ndecision: {}", decision.id));
        } else {
            comment.push_str(
                "\nNo pilot decision request was opened because a plugin decision is already open on this task.",
            );
        }
        write_pilot_warning_triage(
            rt,
            &task,
            &held,
            disposition,
            outcome,
            &comment,
            (decision, approval),
        )?;
        answer = Some(json!({
            "task_id": id,
            "subject": "pilot_warning",
            "operation_id": held.operation_id,
            "disposition": disposition,
            "outcome": outcome,
            "status": task.status,
            "comment": comment,
        }));
        Ok(())
    })?;
    answer.ok_or_else(|| OrbitError::Execution("pilot warning triage recorded nothing".into()))
}

fn write_pilot_warning_triage(
    rt: &Stored,
    task: &Task,
    held: &HeldPilotWarnings,
    disposition: &str,
    outcome: &str,
    comment: &str,
    (decision, approval): (
        Option<DecisionRequest>,
        Option<task::warning_approval::Binding>,
    ),
) -> Result<(), OrbitError> {
    let now = Utc::now();
    let marker = TaskHistoryEntry::new(now, SYSTEM_ACTOR_LABEL, PILOT_WARNING_TRIAGED_EVENT)
        .with_note(Some(
            json!({
                "operation_id": held.operation_id,
                "pilot_run_id": held.pilot_run_id,
                "warning_approval": approval,
                "disposition": disposition,
                "outcome": outcome,
                "at": now.to_rfc3339_opts(SecondsFormat::Secs, true),
            })
            .to_string(),
        ));
    let append_comments = vec![TaskComment {
        actor: None,
        at: now,
        by: SYSTEM_ACTOR_LABEL.to_string(),
        message: comment.to_string(),
        operation_id: None,
    }];
    let mut append_history = vec![marker.clone()];
    if let Some(decision) = decision {
        append_history.push(decision.history_entry(SYSTEM_ACTOR_LABEL));
    }
    rt.stores().task_records().update(
        &task.id,
        StoreTaskUpdateParams {
            actor: SYSTEM_ACTOR_LABEL.to_string(),
            append_history,
            append_comments,
            expected_status: Some(vec![TaskStatus::Proposed]),
            ..Default::default()
        },
    )?;
    Ok(())
}

/// `value` trimmed and redacted, refused when that leaves nothing.
fn triage_text(value: &str, field: &str) -> Result<String, OrbitError> {
    let value = orbit_common::security::redaction::redact_all(value.trim());
    if value.is_empty() {
        Err(OrbitError::InvalidInput(format!(
            "pilot warning triage needs a non-empty `{field}`"
        )))
    } else {
        Ok(value)
    }
}

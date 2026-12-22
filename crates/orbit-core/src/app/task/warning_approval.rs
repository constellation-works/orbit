//! A human can accept one reviewed footprint finding. Only a system triage
//! marker written alongside that request authorizes the exception.

use orbit_common::security::release::sha256_hex;
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::{
    DecisionAction, DecisionGate, DecisionRequest, PilotAdmissionOperatorRecord,
    PilotAdmissionVerdict, ReadinessGap, ReadinessStage, Task, TaskHistoryEntry, TaskStatus,
    readiness_gaps,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::app::task;
use crate::app::task::pilot::{self, HeldPilotWarnings, PilotAdmissionHold};
use crate::runtime::{Host, Stored};

#[derive(Serialize, Deserialize)]
pub(super) struct Binding {
    request_id: String,
    operation_id: String,
    audit_digest: String,
    finding: String,
    answers: Vec<String>,
}

impl Binding {
    pub(super) fn resolve(
        &self,
        rt: &Host,
        request: &DecisionRequest,
        actor: &str,
        evidence: &str,
    ) -> Result<(String, TaskHistoryEntry), OrbitError> {
        let task = task::get_task(rt.stored(), &request.task_id)?;
        let comments = pilot::get_task_pilot_comments(rt.stored(), &task.id)?;
        let dependencies = pilot::pilot_dependency_closure(rt.stored(), &task)?;
        let held = pilot::held_pilot_warnings(task.status, &comments, &dependencies, &|id| {
            task::warning_prerequisite_is_done(rt.stored(), id)
        })
        .ok_or_else(|| refused("warning no longer holds"))?;
        if self.operation_id != held.operation_id
            || self.audit_digest != reviewed(&held, &comments)?
            || self.finding != held.findings[0].text
        {
            return Err(refused("the reviewed assessment changed"));
        }
        self.preview(rt, &task, actor, evidence)
    }

    // Project the actual operator receipt without persisting anything. Native
    // OS and stale feasibility holds can surface only after this override.
    fn preview(
        &self,
        rt: &Host,
        task: &Task,
        actor: &str,
        evidence: &str,
    ) -> Result<(String, TaskHistoryEntry), OrbitError> {
        if task.status != TaskStatus::Proposed
            || !matches!(
                pilot::pilot_admission_hold(rt, &task.id)?,
                Some(PilotAdmissionHold::FootprintUnresolved(_))
            )
        {
            return Err(refused("the footprint hold changed"));
        }
        ensure_prepared(rt, task)?;
        let evidence = format!(
            "{evidence}\nRequest {} accepts footprint_unresolved on assessment {}: {}",
            self.request_id, self.operation_id, self.finding
        );
        let comment = PilotAdmissionOperatorRecord::from_verdict(
            PilotAdmissionVerdict::ApproveAnyway,
            &evidence,
        )
        .map_err(|_| refused("invalid operator evidence"))?
        .comment();
        let resolution = pilot::pilot_hold_resolution(
            rt,
            task,
            &task::TaskUpdateParams {
                comment: Some(comment.clone()),
                ..Default::default()
            },
            actor,
        )?
        .ok_or_else(|| refused("no matching admission resolution"))?;
        let comments = task::get_task_comments(rt.stored(), &task.id)?;
        let mut history = task::get_task_history(rt.stored(), &task.id)?;
        history.push(resolution.clone());
        if let Some(hold) =
            pilot::pilot_admission_hold_in(rt, task, &comments, &|| Ok(history.clone()))?
        {
            return Err(refused(&format!(
                "another admission hold remains: {}",
                hold_reason(&hold)
            )));
        }
        Ok((comment, resolution))
    }
}

fn refused(reason: &str) -> OrbitError {
    OrbitError::decision_refused(
        DecisionRefusalCode::AnswerNotApplicable,
        format!("Cannot approve this pilot warning ({reason}). Fix the blocker or re-pilot."),
    )
}

fn reviewed(
    held: &HeldPilotWarnings,
    comments: &[orbit_types::task::TaskComment],
) -> Result<String, OrbitError> {
    let (_, receipt) = pilot::pilot_receipts(comments)
        .next()
        .ok_or_else(|| refused("missing pilot receipt"))?;
    let audit: Value =
        serde_json::from_str(receipt.body).map_err(|_| refused("invalid pilot receipt"))?;
    let mut markers = audit["assessment"]["utility_warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["hold"] == pilot::FOOTPRINT_UNRESOLVED);
    let Some(marker) = markers.next() else {
        return Err(refused("missing footprint finding"));
    };
    if markers.next().is_some()
        || held.findings.len() != 1
        || held.findings[0].kind != "utility_warnings"
        || marker["text"].as_str().map(str::trim) != Some(held.findings[0].text.as_str())
        || receipt.operation_id != held.operation_id
    {
        return Err(refused(
            "expected one matching unresolved footprint and no other holding findings",
        ));
    }
    Ok(sha256_hex(receipt.body.as_bytes()))
}

pub(super) fn offer(
    rt: &Host,
    task: &Task,
    held: &HeldPilotWarnings,
    request: &mut DecisionRequest,
) -> Result<Option<Binding>, OrbitError> {
    let mut answers = Vec::new();
    let hold = pilot::pilot_admission_hold(rt, &task.id)?;
    for answer in &request.answers {
        let Some(option) = &answer.option else {
            continue;
        };
        if !matches!(
            option.action,
            Some(
                DecisionAction::Requeue
                    | DecisionAction::ChangeCrew { .. }
                    | DecisionAction::Split { .. }
            )
        ) {
            continue;
        }
        match &hold {
            None => return Ok(None),
            Some(PilotAdmissionHold::FootprintUnresolved(_)) => {}
            Some(hold) => {
                return Err(refused(&format!(
                    "independent pilot hold: {}",
                    hold_reason(hold)
                )));
            }
        }
        if option.rewrite.is_some() || option.action != Some(DecisionAction::Requeue) {
            return Err(refused(
                "use a plain approval or submit the changes for re-pilot",
            ));
        }
        answers.push(answer.id.clone());
    }
    if answers.is_empty() {
        return Ok(None);
    }
    let comments = pilot::get_task_pilot_comments(rt.stored(), &task.id)?;
    let audit_digest = reviewed(held, &comments)?;
    let binding = Binding {
        request_id: request.id.clone(),
        operation_id: held.operation_id.clone(),
        audit_digest,
        finding: held.findings[0].text.clone(),
        answers,
    };
    binding.preview(
        rt,
        task,
        "human",
        "Checking whether this approval can be offered.",
    )?;
    for answer in &mut request.answers {
        if binding.answers.contains(&answer.id) {
            answer.consequence.push_str(&format!(
                " Your approval accepts this unresolved footprint and moves the task to backlog. \
                 Dependencies and other holds remain. Finding: {}",
                binding.finding
            ));
        }
    }
    Ok(Some(binding))
}

pub(super) fn binding(
    rt: &Stored,
    request: &DecisionRequest,
    answer_id: &str,
) -> Result<Option<Binding>, OrbitError> {
    if request.gate != DecisionGate::ProposedApproval
        || request.raised_by != "pilot_warning_triage"
        || !request
            .answer(answer_id)
            .and_then(|a| a.option.as_ref())
            .is_some_and(|o| o.action == Some(DecisionAction::Requeue) && o.rewrite.is_none())
    {
        return Ok(None);
    }
    for entry in task::get_task_history(rt, &request.task_id)? {
        if entry.by != task::SYSTEM_ACTOR_LABEL || entry.event != task::PILOT_WARNING_TRIAGED_EVENT
        {
            continue;
        }
        let Some(marker) = entry
            .note
            .as_deref()
            .and_then(|note| serde_json::from_str::<Value>(note).ok())
        else {
            continue;
        };
        if marker["warning_approval"]["request_id"] != request.id {
            continue;
        }
        let binding: Binding = serde_json::from_value(marker["warning_approval"].clone())
            .map_err(|_| refused("invalid warning binding"))?;
        if binding.answers.iter().any(|id| id == answer_id)
            && marker["operation_id"] == binding.operation_id
        {
            return Ok(Some(binding));
        }
        return Err(refused("approval does not match the reviewed finding"));
    }
    Ok(None)
}

fn ensure_prepared(rt: &Host, task: &Task) -> Result<(), OrbitError> {
    if pilot::verified_no_diff(rt.stored(), &task.id, task.status, &task.tags)?.is_some() {
        return Err(refused("the pilot verified that no change is needed"));
    }
    if let Some(gap) = readiness_gaps(
        ReadinessStage::Proposed,
        &task.tags,
        &task.context_files,
        task.complexity,
        orbit_types::task::TaskPilotState::Enabled,
    )
    .into_iter()
    .find(ReadinessGap::is_blocking)
    {
        return Err(refused(&format!("{} — {}", gap.code.as_str(), gap.fix)));
    }
    Ok(())
}

fn hold_reason(hold: &PilotAdmissionHold) -> &str {
    match hold {
        PilotAdmissionHold::StableTierBreaking(_) => {
            "stable-tier breaking change requires owner sign-off"
        }
        PilotAdmissionHold::StaleAssessment(detail)
        | PilotAdmissionHold::FootprintUnresolved(detail) => detail,
        PilotAdmissionHold::Duplicate => "potential duplicate",
        PilotAdmissionHold::AlreadyLanded => "work already landed",
        PilotAdmissionHold::OperatorValidation(_) => "operator validation required",
        PilotAdmissionHold::HostOperational(_) => "owner host action required",
        PilotAdmissionHold::NativeOs(_) => "native OS validation required",
    }
}

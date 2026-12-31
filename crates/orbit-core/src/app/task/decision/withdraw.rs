//! Owner maintenance for acts that lost their task to a terminal transition.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::governance::task::{TASK_OPERATIONS, TaskVerb, task_id_alias_str};
use orbit_types::task::{
    DecisionAct, DecisionActBinding, DecisionGate, DecisionRequest, DecisionRequestState,
    DesktopMutationReceipt, Task, TaskStatus, decision_requests_from_history,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use super::act::checked_write_call;
use super::listing::list_open_agent_decision_requests;
use super::raise::can_archive_act_request_holder;
use crate::app::task::{self, SYSTEM_ACTOR_LABEL, TaskRecordUpdateParams, TaskRecords};
use crate::runtime::Run;

pub(crate) fn withdraw_finished_task_acts(rt: &Run, deadline: Instant) -> Result<(), OrbitError> {
    if rt.base().role().is_replica() {
        return Ok(());
    }
    rt.stored().ensure_coordination_task_write_permitted()?;
    for request in list_open_agent_decision_requests(rt)?.requests {
        if Instant::now() >= deadline {
            break;
        }
        if request.gate == DecisionGate::ActRequest
            && let Err(error) = withdraw_request(rt, &request)
        {
            tracing::debug!(request_id = %request.id, %error, "act request withdrawal deferred");
        }
    }
    Ok(())
}

fn withdraw_request(rt: &Run, candidate: &DecisionRequest) -> Result<(), OrbitError> {
    let stored = rt.stored();
    let targets: BTreeMap<_, _> = candidate
        .answers
        .iter()
        .flat_map(|answer| &answer.acts)
        .flat_map(DecisionAct::bindings)
        .filter_map(|binding| match binding {
            DecisionActBinding::TaskRevision { task_id, .. } => Some(task_id.clone()),
            DecisionActBinding::Setting { .. } => None,
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|id| task::observe_task(stored, &id).map(|target| (id, target)))
        .collect::<Result<_, _>>()?;
    let mut reasons = BTreeSet::new();
    for answer in candidate
        .answers
        .iter()
        .filter(|answer| !answer.acts.is_empty())
    {
        let mut reason = None;
        for act in &answer.acts {
            if let Some(refusal) = closed_task_refusal(rt, act, &targets)? {
                reason = Some(refusal);
                break;
            }
        }
        let Some(reason) = reason else {
            return Ok(());
        };
        reasons.insert(reason);
    }
    if reasons.is_empty() {
        return Ok(());
    }

    // The holder lock is also the answer's commit boundary. Prove that the
    // target observations still hold without taking another task's lock.
    let ids = targets.keys().cloned().collect();
    #[cfg(feature = "test-support")]
    super::answer_checkpoint::notify_withdrawal();
    stored
        .stores()
        .tasks()
        .with_unclaimed_task_write_lock(&candidate.task_id, &mut || {
            let holder = task::get_task(stored, &candidate.task_id)?;
            let history = task::get_task_history(stored, &candidate.task_id)?;
            let now = Utc::now();
            let mut requests = decision_requests_from_history(&holder, &history, None, now);
            let Some(request) = requests.iter_mut().find(|request| {
                request.id == candidate.id
                    && request.state == DecisionRequestState::Open
                    && request.answers == candidate.answers
            }) else {
                return Ok(());
            };
            let current = stored
                .stores()
                .tasks()
                .observe_task_envelopes_for_ids(&ids)?;
            if current.len() != targets.len()
                || current.iter().any(|envelope| {
                    targets.get(envelope.id.as_str()).is_none_or(|observed| {
                        observed.status != envelope.status
                            || observed.updated_at != envelope.updated_at
                    })
                })
            {
                return Ok(());
            }
            let reason = reasons.iter().cloned().collect::<Vec<_>>().join("; ");
            let events = request.supersession_events(now, SYSTEM_ACTOR_LABEL, reason);
            request.state = DecisionRequestState::Superseded;
            stored.stores().task_records().update(
                &holder.id,
                TaskRecordUpdateParams {
                    actor: SYSTEM_ACTOR_LABEL.to_string(),
                    status: can_archive_act_request_holder(&holder, &requests)
                        .then_some(TaskStatus::Archived),
                    append_history: Vec::from(events),
                    ..Default::default()
                },
            )?;
            Ok(())
        })
}

/// Inspect the call's lifecycle requirement. Dispatch dry runs only check
/// policy and input presence, and a moved binding by itself says nothing
/// about whether the underlying write is still useful on a finished task.
fn closed_task_refusal(
    rt: &Run,
    act: &DecisionAct,
    targets: &BTreeMap<String, Task>,
) -> Result<Option<String>, OrbitError> {
    let DecisionAct::Orbit(act) = act else {
        return Ok(None);
    };
    let Ok((operation, call)) = checked_write_call(rt.host(), &act.tool, &act.input) else {
        return Ok(None);
    };
    let Some(id) = task_id_alias_str(&call) else {
        return Ok(None);
    };
    let Some((target, raised_status)) = act.bindings.iter().find_map(|binding| match binding {
        DecisionActBinding::TaskRevision {
            task_id, status, ..
        } if task_id == id => targets.get(id).map(|target| (target, *status)),
        _ => None,
    }) else {
        return Ok(None);
    };
    let status = target.status;
    if !status.is_terminal() || status == raised_status {
        return Ok(None);
    }
    let verb = TASK_OPERATIONS
        .iter()
        .find(|spec| spec.tool_name == operation)
        .map(|spec| spec.verb);
    let refused = match verb {
        Some(TaskVerb::Update) => {
            // Completing an already-done task leaves no lifecycle move to
            // approve. An explicit reconsideration can still move a rejection.
            let requested = call["status"]
                .as_str()
                .and_then(|status| status.trim().parse::<TaskStatus>().ok());
            let resulting_status = requested.unwrap_or(status);
            call["repilot"].as_bool() == Some(true)
                || requested.is_some_and(|requested| {
                    requested == status
                        || (!task::task_status_transition_allowed(status, requested)
                            && (status != TaskStatus::Rejected
                                || rt.host().human_crew(target.crew.as_deref()).is_none()))
                })
                || (has_delivery_link(&call)
                    && !task::LINKABLE_STATUSES.contains(&resulting_status))
                || (call.get("verdict").is_some_and(|value| !value.is_null())
                    && !has_applied_desktop_receipt(rt, id, &call)?)
        }
        Some(TaskVerb::ResumeDelivery) => {
            // An existing operator reservation can replay even on a finished task.
            let Some(run_id) = call["run_id"].as_str() else {
                return Ok(None);
            };
            let key =
                orbit_types::workflow::SourceRepairAdmission::operator_resume_key(run_id.trim());
            let history = task::get_task_history(rt.stored(), id)?;
            orbit_types::workflow::source_repair_authorizations(&history)
                .map_err(|error| {
                    OrbitError::Execution(format!("unreadable repair reservation: {error}"))
                })?
                .iter()
                .all(|record| record.request_key != key)
        }
        Some(TaskVerb::Requeue) => {
            status != TaskStatus::Rejected || call["discard_candidate"].as_bool() != Some(true)
        }
        Some(TaskVerb::Delete) => {
            status != TaskStatus::Rejected && call["force"].as_bool() != Some(true)
        }
        Some(TaskVerb::Repilot | TaskVerb::Reject) => true,
        Some(TaskVerb::ReconcileReview) => call["action"].as_str() == Some("submit"),
        _ => false,
    };
    Ok(refused.then(|| format!("task {id} moved from {raised_status} to {status}")))
}

fn has_delivery_link(call: &Value) -> bool {
    ["delivery_pr", "delivery_head"]
        .into_iter()
        .any(|field| call.get(field).is_some_and(|value| !value.is_null()))
}

fn has_applied_desktop_receipt(rt: &Run, id: &str, call: &Value) -> Result<bool, OrbitError> {
    let Some(request_id) = call["request_id"].as_str() else {
        return Ok(false);
    };
    let history = task::get_task_history(rt.stored(), id)?;
    for entry in history
        .iter()
        .filter(|entry| entry.event == "desktop_mutation")
    {
        if DesktopMutationReceipt::from_entry(entry, request_id)
            .map_err(|error| OrbitError::Execution(format!("unreadable desktop receipt: {error}")))?
            .is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

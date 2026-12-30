use orbit_common::{DecisionRefusalCode, NotFoundKind, OrbitError};
use orbit_types::task::{DecisionGate, DecisionRequest, DecisionRequestState};
use serde_json::{Value, json};

use super::json::decision_request_json;
use super::scan::{DecisionScan, ScanPopulation, ScannedDecisions, scan_decision_projections};
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::decision::act::{attach_act_cards, operator_session};
use crate::app::task::decision::admissibility::{
    check_waiting_recommendation, decision_resume_check_json,
};
#[cfg(feature = "test-support")]
use crate::app::task::decision::answering::answer_checkpoint::notify;
use crate::app::task::decision::query::{
    PilotEvidencePolicy, get_task_decision_requests, get_task_decision_requests_for_scan,
};
use crate::app::tool_call::ToolInvocationPort;
use crate::runtime::Run;

/// One request as `orbit.decision` action `show` and the dashboard serve it,
/// refused as not found when no task in the workspace carries it.
/// `task_hint` names the task a caller saw it on (the dashboard's board
/// row); it is verified on that task's local records, and a hint naming a
/// task that does not carry the request falls back to the owner lookup.
/// Only the owner's requests have their answer eligibility derived. When
/// that evidence cannot be read (a forge outage), the request is served
/// from local records with its stored answers and `derived_answers: {state:
/// "unavailable", reason}`, so the prompt and the answers that need no such
/// evidence stay available.
pub fn decision_request_shown(
    rt: &Run,
    request_id: &str,
    task_hint: Option<&str>,
) -> Result<Value, OrbitError> {
    let (owner, local) = find_decision_request(rt, request_id, task_hint, false)?
        .ok_or_else(|| decision_request_not_found(request_id))?;
    match get_task_decision_requests(rt, &owner) {
        Ok(requests) => requests
            .into_iter()
            .find(|request| request.id == request_id)
            .map(|mut request| {
                #[cfg(feature = "test-support")]
                notify();
                let mut resume_check = None;
                if request.state == DecisionRequestState::Open
                    && request.gate == DecisionGate::BlockTriage
                    && let Ok(task) = task::observe_task(rt.stored(), &owner)
                    && let Ok(history) = task::get_task_history(rt.stored(), &owner)
                {
                    check_waiting_recommendation(rt, &task, &history, &mut request);
                    resume_check = decision_resume_check_json(rt, &task, &history, &request);
                }
                let mut value = decision_request_json(&request);
                if let Some(resume_check) = resume_check {
                    value["resume_check"] = resume_check;
                }
                attach_act_cards(
                    rt,
                    &TaskJob(rt),
                    &request,
                    &mut value,
                    &|act| {
                        let session = operator_session(rt.base());
                        rt.dry_run_tool(&act.tool, &act.input, session)
                    },
                    // From local records; `None` when they cannot be read.
                    &|digest| {
                        let scan = DecisionScan {
                            include_closed: true,
                            tolerate_unreadable: true,
                            population: ScanPopulation::Registered,
                            derive: false,
                        };
                        scan_decision_projections(rt, &[DecisionGate::ActRequest], None, scan)
                            .ok()
                            .map(|scanned| approvals_of_act(&scanned, digest))
                    },
                );
                value
            })
            .ok_or_else(|| decision_request_not_found(request_id)),
        Err(
            error @ OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            },
        ) => Err(error),
        Err(error) => {
            tracing::warn!(
                %error,
                request_id,
                task_id = %owner,
                "decision answer evidence unavailable"
            );
            let mut value = decision_request_json(&local);
            value["derived_answers"] = json!({
                "state": "unavailable",
                "reason": error.to_string(),
            });
            Ok(value)
        }
    }
}

fn decision_request_not_found(request_id: &str) -> OrbitError {
    OrbitError::decision_refused(
        DecisionRefusalCode::RequestNotFound,
        format!(
            "no decision request `{request_id}` in this workspace; see {}",
            "`orbit decision list --all` or `orbit.decision` with action `list` and `include_closed: true` for valid request IDs"
        ),
    )
}

/// How many of the scanned act requests were approved with an act of
/// `digest`.
fn approvals_of_act(scanned: &ScannedDecisions, digest: &str) -> usize {
    scanned
        .requests
        .iter()
        .filter(|scanned| {
            let request = &scanned.request;
            request
                .resolution
                .as_ref()
                .and_then(|resolution| request.answer(&resolution.answer_id))
                .is_some_and(|answer| answer.acts.iter().any(|act| act.digest() == digest))
        })
        .count()
}

/// One decision request by id, with its effective state, or `None`
/// when no task in the workspace carries it.
pub fn get_decision_request(
    rt: &Run,
    request_id: &str,
) -> Result<Option<DecisionRequest>, OrbitError> {
    Ok(find_decision_request(rt, request_id, None, true)?.map(|(_, request)| request))
}

/// The task that carries `request_id` and the request as read there.
/// Candidates are `task_hint`, then the owner index, each verified on its
/// own requests; otherwise a local scan of the workspace finds the owner.
/// IDs are opaque hashes: older bundles or a lost opportunistic index write
/// need discovery once; later lookups read the owner. Discovery reads local
/// records only. With `derive`, the request is read with the answers its
/// owner's candidate, review and forge evidence makes eligible; without it,
/// no remote read runs.
pub(crate) fn find_decision_request(
    rt: &Run,
    request_id: &str,
    task_hint: Option<&str>,
    derive: bool,
) -> Result<Option<(String, DecisionRequest)>, OrbitError> {
    let read = |task_id: &str| {
        let requests = if derive {
            get_task_decision_requests(rt, task_id)
        } else {
            get_task_decision_requests_for_scan(rt, task_id, false, PilotEvidencePolicy::Strict)
                .map(|(projected, _)| projected.requests)
        };
        match requests {
            Ok(requests) => Ok(requests
                .into_iter()
                .find(|request| request.id == request_id)),
            Err(OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }) => Ok(None),
            Err(error) => Err(error),
        }
    };
    let indexed = if rt.stored().task().held_by_owner() || !rt.stored().task().reads_visible() {
        None
    } else {
        rt.stored()
            .stores()
            .tasks()
            .decision_request_task_id(request_id)
            .unwrap_or_else(|error| {
                tracing::debug!(%error, "decision request owner unavailable");
                None
            })
    };
    for task_id in task_hint.map(str::to_string).into_iter().chain(indexed) {
        if let Some(request) = read(&task_id)? {
            return Ok(Some((task_id, request)));
        }
    }
    let scan = DecisionScan {
        include_closed: true,
        tolerate_unreadable: false,
        population: ScanPopulation::Registered,
        derive: false,
    };
    let Some(scanned) = scan_decision_projections(rt, &[], None, scan)?
        .requests
        .into_iter()
        .find(|scanned| scanned.request.id == request_id)
    else {
        return Ok(None);
    };
    let owner = scanned.request.task_id.clone();
    if !derive {
        return Ok(Some((owner, scanned.request)));
    }
    Ok(read(&owner)?.map(|request| (owner, request)))
}

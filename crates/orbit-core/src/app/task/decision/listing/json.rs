use orbit_common::OrbitError;
use orbit_types::task::{ActCouncilState, DecisionRequest, DecisionRequestState};
use serde_json::{Value, json};

use super::scan::unreadable_pilot_evidence_warning;
use crate::app::task::decision::query::{
    PilotEvidencePolicy, get_task_decision_requests, read_task_decision_requests,
};
use crate::app::task::decision::wording::{shown_answer, shown_human_action};
use crate::runtime::Run;

/// The board's `open_decisions`: each open request as a
/// [`board_decision_json`] summary. `requests` is the local fold of the
/// already-loaded records, which derives no answer eligibility, so a board
/// read never runs remote Git or a forge client.
pub(crate) fn open_decision_summaries_json(requests: &[DecisionRequest]) -> Value {
    Value::Array(
        requests
            .iter()
            .filter(|request| request.state == DecisionRequestState::Open)
            .map(board_decision_json)
            .collect(),
    )
}

/// The task's open decision requests in the compact show form: id,
/// gate, answer ids and expiry per request.
pub fn open_decisions_json(rt: &Run, task_id: &str) -> Result<Value, OrbitError> {
    Ok(open_decisions_compact_json(&get_task_decision_requests(
        rt, task_id,
    )?))
}

/// [`open_decisions_json`] for one row of a task listing: unreadable pilot
/// evidence makes the value `null` (unknown) and adds the decision listing's
/// warning for the task, so the other rows are still served.
pub(crate) fn listed_open_decisions_json(
    rt: &Run,
    task_id: &str,
    warnings: &mut Vec<String>,
) -> Result<Value, OrbitError> {
    let projected =
        read_task_decision_requests(rt, task_id, PilotEvidencePolicy::IsolateUnreadable)?;
    if let Some(cause) = projected.unreadable_pilot_evidence {
        warnings.push(unreadable_pilot_evidence_warning(task_id, &cause));
        return Ok(Value::Null);
    }
    Ok(open_decisions_compact_json(&projected.requests))
}

/// [`open_decisions_json`] over requests the caller already read.
pub(crate) fn open_decisions_compact_json(requests: &[DecisionRequest]) -> Value {
    Value::Array(
        requests
            .iter()
            .filter(|request| request.state == DecisionRequestState::Open)
            .map(open_decision_json)
            .collect(),
    )
}

/// Attach projected `open_decisions` and, when unreadable pilot evidence
/// prevented checking a pending pilot-admission request, `open_decisions_error`.
///
/// Requests that do not depend on pilot evidence stay visible in
/// `open_decisions`. When none are open and pilot evidence was unreadable,
/// `open_decisions` is explicitly `null` (unknown) rather than omitted so
/// callers can distinguish "unknown" from "no open decisions".
pub(crate) fn insert_projected_open_decisions(
    object: &mut serde_json::Map<String, Value>,
    open: Value,
    unreadable_pilot_evidence: Option<String>,
) {
    let has_open = open.as_array().is_some_and(|items| !items.is_empty());
    match (has_open, unreadable_pilot_evidence) {
        (true, None) => {
            object.insert("open_decisions".into(), open);
            object.remove("open_decisions_error");
        }
        (true, Some(error)) => {
            object.insert("open_decisions".into(), open);
            object.insert("open_decisions_error".into(), Value::String(error));
        }
        (false, Some(error)) => {
            object.insert("open_decisions".into(), Value::Null);
            object.insert("open_decisions_error".into(), Value::String(error));
        }
        (false, None) => {
            object.remove("open_decisions");
            object.remove("open_decisions_error");
        }
    }
}

/// JSON for one request as the decision surfaces serve it: the stored
/// record with its effective (derived) state. While it is open, each answer
/// carries `undo`, and `recommendation` names the recommended answer with its
/// source; `recommended` alone does not say that Orbit checked it. An answered plugin request
/// also carries its derived `apply_state`, with the plugin's `apply_code`
/// and `apply_summary` once the apply step recorded them. An act council's
/// ballots are sealed until the request closes: while it is open the panel
/// shows `votes_cast` in their place, and the tally only once a council
/// that is not in shadow has handed the request to the operator.
pub(crate) fn decision_request_json(request: &DecisionRequest) -> Value {
    let mut value = serde_json::to_value(request).unwrap_or_else(|_| {
        json!({
            "id": request.id,
            "task_id": request.task_id,
            "gate": request.gate.as_str(),
            "risk_tier": request.risk_tier,
            "category": request.category,
            "state": request.state.as_str(),
        })
    });
    if request.state == DecisionRequestState::Open {
        value["recommendation"] = json!(request.marks.recommendation);
        for (index, answer) in request.answers.iter().enumerate() {
            if let Some(shown) = value.pointer_mut(&format!("/answers/{index}")) {
                let (label, consequence) = shown_answer(request, answer);
                shown["label"] = json!(label);
                shown["consequence"] = json!(consequence);
                shown["undo"] = json!(request.marks.undo.get(&answer.id));
            }
        }
        if let Some(action) = shown_human_action(request) {
            value["human_action"] = json!(action);
        }
    }
    if let (Some(apply), Some(fields)) = (request.apply(), value.as_object_mut()) {
        fields.insert("apply_state".into(), json!(apply.state.as_str()));
        if let Some(code) = &apply.code {
            fields.insert("apply_code".into(), json!(code));
        }
        if let Some(summary) = &apply.summary {
            fields.insert("apply_summary".into(), json!(summary));
        }
    }
    if request.state == DecisionRequestState::Open
        && let Some(council) = &request.act_council
        && let Some(panel) = value
            .pointer_mut("/act_council/panel")
            .and_then(Value::as_object_mut)
    {
        panel.remove("ballots");
        if council.shadow || council.state != ActCouncilState::ToOperator {
            panel.remove("tally");
        }
        panel.insert("votes_cast".into(), json!(council.panel.ballots.len()));
    }
    value
}

/// The board's summary of one open request: its identity, gate, binding,
/// prompt, human action and expiry, with `options_state: "deferred"` in
/// place of answers. The answers, their eligibility and the risk tier they
/// set come from the request's own read (`GET /api/decisions/{id}`).
pub(crate) fn board_decision_json(request: &DecisionRequest) -> Value {
    let mut entry = json!({
        "id": request.id,
        "gate": request.gate.as_str(),
        "binding": request.binding,
        "category": request.category,
        "expires_at": request.expires_at.to_rfc3339(),
        "options_state": "deferred",
    });
    if let Some(summary) = &request.summary {
        entry["summary"] = json!(summary);
    }
    if !request.wait_history.is_empty() {
        entry["wait_history"] = json!(request.wait_history);
    }
    if let Some(act) = request.act {
        entry["act"] = json!(act);
    }
    if let Some(action) = shown_human_action(request) {
        entry["human_action"] = json!(action);
    }
    if let Some(topic) = &request.topic {
        entry["topic"] = json!(topic);
    }
    entry
}

/// The compact `open_decisions[]` entry `orbit.task.show` carries: the
/// request id, its gate, the answer ids a surface may offer, expiry, and the
/// decision card: the short `summary`, the `human_action` of a request only a
/// person outside Orbit can resolve, the `operator_detail` behind both, and
/// `options` (each answer's id, label,
/// consequence, `undo` mark and whether it is the `recommended` one, with
/// `recommendation` naming the source) so a surface renders
/// one button per option without a second read.
pub(crate) fn open_decision_json(request: &DecisionRequest) -> Value {
    let recommended = request.recommended.as_deref();
    let mut entry = json!({
        "id": request.id,
        "gate": request.gate.as_str(),
        "binding": request.binding,
        "risk_tier": request.risk_tier,
        "category": request.category,
        "answers": request
            .answers
            .iter()
            .map(|answer| answer.id.clone())
            .collect::<Vec<_>>(),
        "options": request
            .answers
            .iter()
            .map(|answer| {
                let (label, consequence) = shown_answer(request, answer);
                json!({
                    "id": answer.id,
                    "label": label,
                    "consequence": consequence,
                    "risk_tier": answer.risk_tier,
                    "recommended": recommended == Some(answer.id.as_str()),
                    "undo": request.marks.undo.get(&answer.id),
                })
            })
            .collect::<Vec<_>>(),
        "recommendation": request.marks.recommendation,
        "expires_at": request.expires_at.to_rfc3339(),
    });
    if let Some(summary) = &request.summary {
        entry["summary"] = json!(summary);
    }
    if !request.wait_history.is_empty() {
        entry["wait_history"] = json!(request.wait_history);
    }
    if let Some(act) = request.act {
        entry["act"] = json!(act);
    }
    if let Some(action) = shown_human_action(request) {
        entry["human_action"] = json!(action);
    }
    if let Some(detail) = &request.operator_detail {
        entry["operator_detail"] = json!(detail);
    }
    if let Some(topic) = &request.topic {
        entry["topic"] = json!(topic);
    }
    if let Some(call) = &request.consensus_call {
        entry["consensus_call"] = json!(call);
    }
    if let Some(decision) = &request.consensus_decision {
        entry["consensus_decision"] = json!(decision);
    }

    entry
}

//! The request an answer is admitted against.
//!
//! A stored answer is judged on local records alone. An answer derived from
//! candidate, review or forge evidence (`accept-findings`, `land`) is
//! evaluated from fresh owner evidence before the task's write lock is
//! taken, so no remote read runs under it. Under the lock the request is
//! folded again from local records, and the derived answer is admitted only
//! while the local inputs it was judged on are unchanged.

use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::{DecisionAnswer, DecisionRequest, DecisionRequestState};

use crate::app::task;
use crate::app::task::decision::query::{
    DecisionInputs, LocalDecisions, local_task_decision_requests,
};
use crate::runtime::Run;

/// A derived answer judged eligible from fresh owner evidence, with the
/// local inputs that judgement read.
pub(in crate::app::task) struct DerivedAnswer {
    pub(in crate::app::task) inputs: DecisionInputs,
    pub(in crate::app::task) answer: DecisionAnswer,
    pub(in crate::app::task) request: DecisionRequest,
}

/// With no lock held: when `answer_id` is not one of the open request's
/// stored answers, evaluate the owner's current evidence (remote reads
/// allowed) and return the answer when it is eligible now. A stored answer,
/// a closed request or an ineligible answer returns `None`; the admission
/// under the lock then judges it on local records.
pub(super) fn evaluate_derived_answer(
    rt: &Run,
    task_id: &str,
    request_id: &str,
    answer_id: &str,
) -> Result<Option<DerivedAnswer>, OrbitError> {
    let LocalDecisions { requests, inputs } = local_task_decision_requests(rt, task_id)?;
    let Some(local) = requests
        .into_iter()
        .find(|request| request.id == request_id)
    else {
        return Ok(None);
    };
    if local.state != DecisionRequestState::Open || local.allows(answer_id) {
        return Ok(None);
    }
    let Some(request) = task::get_task_decision_requests(rt, task_id)?
        .into_iter()
        .find(|request| request.id == request_id && request.state == DecisionRequestState::Open)
    else {
        return Ok(None);
    };
    let Some(answer) = request
        .answers
        .iter()
        .find(|answer| answer.id == answer_id)
        .cloned()
    else {
        return Ok(None);
    };
    Ok(Some(DerivedAnswer {
        inputs,
        answer,
        request,
    }))
}

/// Under the task's write lock, over `local` read there: the request, with
/// `derived` added when it is the chosen answer and the inputs it was judged
/// on are unchanged. `None` when the task no longer carries the request.
/// A changed input refuses the answer; nothing is written.
pub(in crate::app::task) fn admit_derived_answer(
    local: LocalDecisions,
    task_id: &str,
    request_id: &str,
    answer_id: &str,
    derived: Option<&DerivedAnswer>,
) -> Result<Option<DecisionRequest>, OrbitError> {
    let LocalDecisions { requests, inputs } = local;
    let Some(request) = requests
        .into_iter()
        .find(|request| request.id == request_id)
    else {
        return Ok(None);
    };
    let Some(derived) = derived.filter(|derived| {
        derived.answer.id == answer_id
            && request.state == DecisionRequestState::Open
            && !request.allows(answer_id)
    }) else {
        return Ok(Some(request));
    };
    if inputs != derived.inputs {
        return Err(inputs_changed(request_id, task_id, answer_id));
    }
    Ok(Some(with_derived_answer(
        request,
        &derived.answer,
        &derived.request,
    )))
}

/// `local` offering `answer` as `derived` offered it, at the risk tier
/// `derived` reads with it.
pub(in crate::app::task) fn with_derived_answer(
    mut local: DecisionRequest,
    answer: &DecisionAnswer,
    derived: &DecisionRequest,
) -> DecisionRequest {
    if !local.allows(&answer.id) {
        local.answers.push(answer.clone());
    }
    local.risk_tier = local.risk_tier.max(derived.risk_tier);
    local
}

/// The refusal when the local evidence an unlocked preflight was judged on
/// changed before it could apply under the task's write lock.
pub(super) fn inputs_changed(request_id: &str, task_id: &str, answer_id: &str) -> OrbitError {
    OrbitError::decision_refused(
        DecisionRefusalCode::AnswerNotApplicable,
        format!(
            "task {task_id} changed after `{answer_id}` was judged eligible for decision request `{request_id}`; refresh the decision and answer again; nothing was applied"
        ),
    )
}

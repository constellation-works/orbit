//! An act request's approval, in the plugin request's two phases.
//!
//! Under the holder's write lock the approver is checked, every binding is
//! read again, and the answer is recorded with one `pending` row for each
//! act; the decision is then final. With the lock released each act's tool
//! is called once, in order, through the audited tool dispatch, and the
//! rows are recorded as `decision_applied`. A `script` act, always the
//! option's last, starts one run instead; its row stays `pending` with the
//! run's id until the run records the outcome ([`record_act_row`]). The
//! holder completes only when every act applied. Nothing retries an act.
//!
//! The answer flow (`record`) owns the two writes that need the whole
//! runtime, the holder's update and the tool call, and passes the call in.

use orbit_common::governance::authorization::{CallerCapabilities, CallerEnvelope};
use orbit_common::security::redaction::redact_sensitive_env_text;
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::{
    ACT_ALLOW_ACTOR, ACT_COUNCIL_ACTOR, DECISION_APPLIED_EVENT, DecisionAct, DecisionActApply,
    DecisionActRow, DecisionActState, DecisionApplied, DecisionGate, DecisionRequest,
    DecisionRequestState, TaskHistoryEntry, TaskStatus, TaskWriteSurface,
};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use std::cell::Cell;

use super::{DecisionAnswerEffects, decision_comment};
use crate::app::task;
use crate::app::task::ActFailure;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::TaskRecordUpdateParams;
use crate::app::task::TaskRecords;
use crate::app::task::TaskUpdateParams;
use crate::app::task::decision::act::moved_bindings;
use crate::app::task::decision::admissibility::unmakeable_acts;
use crate::app::task::decision::backlog_return::refused_backlog_returns;
use crate::app::task::decision::{ActAllows, ActCouncils};
use crate::runtime::Run;
use crate::runtime::{Base, Stored};

/// One approved option's acts, admitted under the holder's lock and called
/// once that lock is released.
pub(super) struct ActApplyCall {
    pub(super) task_id: String,
    request_id: String,
    acts: Vec<DecisionAct>,
    /// The `pending` rows the answer records.
    pub(super) record: DecisionActApply,
    /// The approver, who completes the holder when every act applied.
    pub(super) approver: String,
}

/// What calling one act came to.
pub(super) enum ActCalled {
    /// The call applied.
    Applied,
    /// A `script` act's run started; the run records the act's outcome.
    Started {
        /// The run the approval started.
        run_id: String,
    },
}

thread_local! {
    /// Set while a dashboard answer runs for a session that holds the
    /// operator capability; read only by [`ensure_operator_approver`].
    static OPERATOR_DASHBOARD_PRESS: Cell<bool> = const { Cell::new(false) };
}

/// Restores the press flag when its scope ends, unwinding included.
struct OperatorPressGuard(bool);

impl Drop for OperatorPressGuard {
    fn drop(&mut self) {
        OPERATOR_DASHBOARD_PRESS.with(|slot| slot.set(self.0));
    }
}

/// What an act answer's admission reads before the holder's write lock is
/// taken, because it asks the remote and the forge: each backlog return the
/// task's delivery now refuses and, for a person's press, each call this host
/// can no longer make as approved. Empty when the request is not open (the
/// admission under the lock refuses it as it reads there), when it is not an
/// act request, or when its approver or answer is refused (the admission
/// reports that first), so no caller reaches the forge or the held run for it.
///
/// A task that changes between this read and the lock moves the act's task
/// binding, which the admission re-reads; the call itself re-checks the
/// delivery under its own lock.
pub(super) fn preflight_acts(
    rt: &Run,
    request: &DecisionRequest,
    answer_id: &str,
    actor_label: &str,
) -> Result<Vec<String>, OrbitError> {
    if request.state != DecisionRequestState::Open || request.gate != DecisionGate::ActRequest {
        return Ok(Vec::new());
    }
    let pressed = !matches!(actor_label, ACT_COUNCIL_ACTOR | ACT_ALLOW_ACTOR);
    if pressed && ensure_operator_approver(rt.base(), request).is_err() {
        return Ok(Vec::new());
    }
    let Some(answer) = request.answer(answer_id) else {
        return Ok(Vec::new());
    };
    let mut refusals = refused_backlog_returns(rt, &answer.acts)?;
    // An answer is final once recorded, so a person's press whose calls can no
    // longer be made is refused before that. Council and pre-approved answers
    // are admitted by their own entries, and a failed call fails its row.
    if pressed && moved_bindings(rt.stored(), &answer.acts)?.is_empty() {
        refusals.extend(unmakeable_acts(rt, &answer.acts));
    }
    Ok(refusals)
}

/// Phase 1, under the holder's write lock. Refuses an approver who is not
/// the operator, and refuses `request_superseded` when anything an act binds
/// has moved since the raise or `act_refusals` (from
/// [`preflight_acts`]) names a call that
/// would be refused; either refusal writes nothing. Reads local records only. Returns the
/// holder's update for the caller to write, and what phase 2 will call. An
/// option with no acts completes the holder at once, as an agent request's
/// does.
pub(super) fn admit_act_answer(
    rt: &Run,
    request: &DecisionRequest,
    answer_id: &str,
    note: Option<&str>,
    actor_label: &str,
    via: &str,
    act_refusals: Vec<String>,
) -> Result<(TaskUpdateParams, DecisionAnswerEffects), OrbitError> {
    // A council's approval was admitted against the host's table, and a
    // pre-approved line against its entry, by their own entries, the only
    // callers that write as `act:council` or `act:allow`; every other
    // approver must be the operator.
    if !matches!(actor_label, ACT_COUNCIL_ACTOR | ACT_ALLOW_ACTOR) {
        ensure_operator_approver(rt.base(), request)?;
    }
    let Some(answer) = request.answer(answer_id) else {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::AnswerNotAllowed,
            format!(
                "`{answer_id}` is not an answer of decision request `{}`; nothing was applied",
                request.id
            ),
        ));
    };
    let mut moved = moved_bindings(rt.stored(), &answer.acts)?;
    // A backlog return the task's delivery refuses now was read again, ahead
    // of this lock, since no binding records what held it at the raise.
    moved.extend(act_refusals);
    if !moved.is_empty() {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::RequestSuperseded,
            format!(
                "decision request `{}` was approved for what its acts read when it was raised, and that changed: {}. Nothing was applied; raise the acts again",
                request.id,
                moved.join("; ")
            ),
        ));
    }
    let mut consequence = format!("Consequence: {}", answer.consequence);
    for (index, act) in answer.acts.iter().enumerate() {
        consequence.push_str(&format!(
            "\nAct {}: `{}` ({})",
            index + 1,
            act.target(),
            act.digest()
        ));
    }
    let comment = decision_comment(request, answer_id, &answer.label, via, note, &consequence);
    let update = TaskUpdateParams {
        comment: Some(comment),
        status: answer.acts.is_empty().then_some(TaskStatus::Done),
        ..Default::default()
    };
    if answer.acts.is_empty() {
        return Ok((update, DecisionAnswerEffects::default()));
    }
    let effects = DecisionAnswerEffects {
        act_apply: Some(ActApplyCall {
            task_id: request.task_id.clone(),
            request_id: request.id.clone(),
            acts: answer.acts.clone(),
            record: DecisionActApply {
                writer_pid: Some(std::process::id()),
                rows: answer.acts.iter().map(DecisionActRow::pending).collect(),
            },
            approver: actor_label.to_string(),
        }),
        ..Default::default()
    };
    Ok((update, effects))
}

/// Run `answer` as a dashboard press whose session the server started with
/// the operator capability. Core decides `operator_session` from the
/// `Core`'s own caller, never from the request, so a dashboard without the
/// operator session cannot approve an act.
pub(crate) fn as_dashboard_press<T>(operator_session: bool, answer: impl FnOnce() -> T) -> T {
    let previous = OPERATOR_DASHBOARD_PRESS.with(|slot| slot.replace(operator_session));
    let _guard = OperatorPressGuard(previous);
    answer()
}

/// Only the operator approves an act: a person on the command line, whom the
/// process envelope identifies, or a press on a dashboard whose session holds
/// the operator capability. An agent session is refused, and so is any other
/// surface or a dashboard without that session.
fn ensure_operator_approver(rt: &Base, request: &DecisionRequest) -> Result<(), OrbitError> {
    let refused = |why: &str| {
        OrbitError::decision_refused(
            DecisionRefusalCode::CallerNotAllowed,
            format!(
                "decision request `{}` carries acts, which only the operator approves: {why}. Nothing was applied",
                request.id
            ),
        )
    };
    let surface = task::current_task_write_provenance().and_then(|write| write.surface);
    if surface == Some(TaskWriteSurface::Web) {
        if OPERATOR_DASHBOARD_PRESS.with(Cell::get) {
            return Ok(());
        }
        return Err(refused(
            "this dashboard has no operator session; press it on a dashboard started with `orbit web serve --operator`, or answer it with `orbit decision answer` from the operator's terminal",
        ));
    }
    if surface != Some(TaskWriteSurface::Cli) {
        return Err(refused(
            "answer it from the operator's terminal with `orbit decision answer`, or press it on the operator's dashboard",
        ));
    }
    let process = CallerEnvelope::from_process_env(rt.env(), &ToolSessionContext::default());
    if process.agent_declared {
        return Err(refused("an agent session never approves an act"));
    }
    if !CallerCapabilities::resolve(&process)
        .grants()
        .contains(&McpCapability::Operator)
    {
        return Err(refused("this caller is not identified as the operator"));
    }
    Ok(())
}

/// Phase 2, with the holder's lock released: call each act once, in
/// order, through `invoke`, stopping at the first that does not apply, then
/// append the rows as `decision_applied`. A `script` act, always the last,
/// leaves its row `pending` with the run it started, which records the
/// outcome when it ends. The answer stands however it ends. Returns whether
/// the rows were recorded.
pub(super) fn run_act_apply(
    rt: &Stored,
    call: ActApplyCall,
    invoke: &mut dyn FnMut(&DecisionAct) -> Result<ActCalled, ActFailure>,
) -> bool {
    let ActApplyCall {
        task_id,
        request_id,
        acts,
        record,
        approver: _,
    } = call;
    let mut rows = record.rows;
    let mut stopped = false;
    for (act, row) in acts.iter().zip(rows.iter_mut()) {
        if stopped {
            row.state = DecisionActState::NotRun;
            continue;
        }
        match invoke(act) {
            Ok(ActCalled::Applied) => {
                row.state = DecisionActState::Applied;
                row.finished_at = Some(chrono::Utc::now());
            }
            Ok(ActCalled::Started { run_id }) => row.run_id = Some(run_id),
            Err(failure) => {
                tracing::warn!(
                    request = %request_id,
                    act = %act.target(),
                    "an approved act was refused; later acts are not run"
                );
                row.state = DecisionActState::Failed;
                row.finished_at = Some(chrono::Utc::now());
                row.code = Some(failure.code);
                row.message = Some(redact_sensitive_env_text(&failure.message));
                stopped = true;
            }
        }
    }
    let applied = DecisionApplied::of_act_rows(request_id.clone(), chrono::Utc::now(), rows);
    if let Err(error) = append_applied(rt, &task_id, &applied) {
        tracing::warn!(
            request = %request_id,
            "could not record the outcome of the approved acts: {error}"
        );
        return false;
    }
    true
}

/// Record `row`, one act's settled row, on the approved act request
/// `request` held by `task_id`: the run a `script` act started records its
/// outcome here when it ends. The other rows are written `pending`, so they
/// settle nothing. The caller then completes the holder with
/// [`complete_when_every_act_applied`].
pub(crate) fn record_act_row(
    rt: &Stored,
    task_id: &str,
    request: &DecisionRequest,
    row: DecisionActRow,
) -> Result<(), OrbitError> {
    let request_id = request.id.as_str();
    let acts = request
        .resolution
        .as_ref()
        .and_then(|resolution| request.answer(&resolution.answer_id))
        .map(|answer| answer.acts.clone())
        .unwrap_or_default();
    if !acts.iter().any(|act| act.digest() == row.digest) {
        return Err(OrbitError::Execution(format!(
            "the approved answer of decision request `{request_id}` has no act {}",
            row.digest
        )));
    }
    let rows = acts
        .iter()
        .map(|act| {
            if act.digest() == row.digest {
                row.clone()
            } else {
                DecisionActRow::pending(act)
            }
        })
        .collect();
    let applied = DecisionApplied::of_act_rows(request_id.to_string(), chrono::Utc::now(), rows);
    append_applied(rt, task_id, &applied)
}

/// Complete the task holding `request_id`, as its approver, once every act
/// of the approved option applied. Whichever write settles the last act
/// does it: the approval, or the run of its `script` act.
pub(crate) fn complete_when_every_act_applied(rt: &Run, task_id: &str, request_id: &str) {
    let request = match task::get_task_decision_requests(rt, task_id) {
        Ok(requests) => requests
            .into_iter()
            .find(|request| request.id == request_id),
        Err(error) => {
            tracing::warn!(request = %request_id, "could not read the approved acts: {error}");
            return;
        }
    };
    let Some(resolution) = request.and_then(|request| request.resolution) else {
        return;
    };
    if !resolution
        .act_apply
        .as_ref()
        .is_some_and(DecisionActApply::all_applied)
    {
        return;
    }
    if task::get_task(rt.stored(), task_id).is_ok_and(|task| task.status == TaskStatus::Done) {
        return;
    }
    let done = TaskUpdateParams {
        status: Some(TaskStatus::Done),
        ..Default::default()
    };
    let completed = match resolution.answered_by.as_str() {
        ACT_COUNCIL_ACTOR => ActCouncils(rt).write_holder(task_id, done),
        ACT_ALLOW_ACTOR => ActAllows(rt).write_holder(task_id, done),
        _ => task::update_task_as_human(rt, task_id, done, resolution.answered_by),
    };
    if let Err(error) = completed {
        tracing::warn!(
            request = %request_id,
            task = %task_id,
            "every approved act applied, but the task holding the request could not be completed: {error}"
        );
    }
}

/// Append `applied` to the holder's history under its write lock.
fn append_applied(rt: &Stored, task_id: &str, applied: &DecisionApplied) -> Result<(), OrbitError> {
    let entry = TaskHistoryEntry::new(
        applied.finished_at,
        SYSTEM_ACTOR_LABEL,
        DECISION_APPLIED_EVENT,
    )
    .with_note(serde_json::to_string(applied).ok())
    .with_operation_id(Some(applied.request_id.clone()));
    rt.stores().tasks().with_task_write_lock(task_id, &mut || {
        rt.stores().task_records().update(
            task_id,
            TaskRecordUpdateParams {
                actor: SYSTEM_ACTOR_LABEL.to_string(),
                append_history: vec![entry.clone()],
                ..Default::default()
            },
        )?;
        Ok(())
    })
}

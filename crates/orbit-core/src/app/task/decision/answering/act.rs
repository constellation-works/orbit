//! An act request's approval, in the plugin request's two phases.
//!
//! Under the holder's write lock the approver is checked, every binding is
//! read again, and the answer is recorded with one `pending` row for each
//! act; the decision is then final. With the lock released each act's tool
//! is called once, in order, through the audited tool dispatch, and the
//! rows are recorded as `decision_applied`. The holder completes only when
//! every act applied. Nothing retries an act.
//!
//! The answer flow (`record`) owns the two writes that need the whole
//! runtime, the holder's update and the tool call, and passes the call in.

use orbit_common::governance::authorization::{CallerCapabilities, CallerEnvelope};
use orbit_common::security::redaction::redact_sensitive_env_text;
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::{
    DECISION_APPLIED_EVENT, DecisionAct, DecisionActApply, DecisionActRow, DecisionActState,
    DecisionApplied, DecisionApplyOutcome, DecisionRequest, OrbitAct, TaskHistoryEntry, TaskStatus,
    TaskWriteSurface,
};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use std::cell::Cell;

use super::{DecisionAnswerEffects, decision_comment};
use crate::app::task;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::TaskRecordUpdateParams;
use crate::app::task::TaskRecords;
use crate::app::task::TaskUpdateParams;
use crate::app::task::decision::act::moved_bindings;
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
    approver: String,
}

/// How phase 2 ended.
pub(super) enum ActApplyEnd {
    /// Every act applied and the rows are recorded: this approver completes
    /// the holder.
    Applied {
        /// The approver's writer label.
        approver: String,
    },
    /// An act was refused and the rows are recorded: the holder stays open.
    Stopped,
    /// The rows could not be recorded, so they cannot say whether they ran.
    Unrecorded,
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

/// Phase 1, under the holder's write lock. Refuses an approver who is not
/// the operator, and refuses `request_superseded` when anything an act binds
/// has moved since the raise; either refusal writes nothing. Returns the
/// holder's update for the caller to write, and what phase 2 will call. An
/// option with no acts completes the holder at once, as an agent request's
/// does.
pub(super) fn admit_act_answer(
    rt: &Stored,
    request: &DecisionRequest,
    answer_id: &str,
    note: Option<&str>,
    actor_label: &str,
    via: &str,
) -> Result<(TaskUpdateParams, DecisionAnswerEffects), OrbitError> {
    ensure_operator_approver(rt.base(), request)?;
    let Some(answer) = request.answer(answer_id) else {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::AnswerNotAllowed,
            format!(
                "`{answer_id}` is not an answer of decision request `{}`; nothing was applied",
                request.id
            ),
        ));
    };
    let moved = moved_bindings(rt, &answer.acts)?;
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
            act.tool(),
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

/// Phase 2, with the holder's lock released: call each act's tool once, in
/// order, through `invoke`, stopping at the first that does not apply, then
/// append the rows as `decision_applied`. The answer stands however it ends.
pub(super) fn run_act_apply(
    rt: &Stored,
    call: ActApplyCall,
    invoke: &mut dyn FnMut(&OrbitAct) -> Result<(), OrbitError>,
) -> ActApplyEnd {
    let ActApplyCall {
        task_id,
        request_id,
        acts,
        record,
        approver,
    } = call;
    let mut rows = record.rows;
    let mut stopped = false;
    for (act, row) in acts.iter().zip(rows.iter_mut()) {
        if stopped {
            row.state = DecisionActState::NotRun;
            continue;
        }
        let DecisionAct::Orbit(orbit) = act;
        let result = invoke(orbit);
        row.finished_at = Some(chrono::Utc::now());
        match result {
            Ok(()) => row.state = DecisionActState::Applied,
            Err(error) => {
                tracing::warn!(
                    request = %request_id,
                    tool = %orbit.tool,
                    "an approved act was refused by its tool; later acts are not run"
                );
                row.state = DecisionActState::Failed;
                row.code = Some(error.wire_code().to_string());
                row.message = Some(redact_sensitive_env_text(&error.to_string()));
                stopped = true;
            }
        }
    }
    let every_act_applied = !stopped;
    let finished_at = chrono::Utc::now();
    let failed = rows
        .iter()
        .find(|row| row.state == DecisionActState::Failed);
    let applied = DecisionApplied {
        request_id: request_id.clone(),
        outcome: if every_act_applied {
            DecisionApplyOutcome::Applied
        } else {
            DecisionApplyOutcome::Failed
        },
        code: failed.and_then(|row| row.code.clone()),
        summary: Some(act_summary(&rows)),
        finished_at,
        acts: rows,
    };
    let entry = TaskHistoryEntry::new(finished_at, SYSTEM_ACTOR_LABEL, DECISION_APPLIED_EVENT)
        .with_note(serde_json::to_string(&applied).ok())
        .with_operation_id(Some(request_id.clone()));
    let written = rt.stores().tasks().with_task_write_lock(&task_id, &mut || {
        rt.stores().task_records().update(
            &task_id,
            TaskRecordUpdateParams {
                actor: SYSTEM_ACTOR_LABEL.to_string(),
                append_history: vec![entry.clone()],
                ..Default::default()
            },
        )?;
        Ok(())
    });
    if let Err(error) = written {
        tracing::warn!(
            request = %request_id,
            "could not record the outcome of the approved acts: {error}"
        );
        return ActApplyEnd::Unrecorded;
    }
    if every_act_applied {
        ActApplyEnd::Applied { approver }
    } else {
        ActApplyEnd::Stopped
    }
}

/// One line saying how the acts ended, for readers that show an apply
/// outcome as a sentence.
fn act_summary(rows: &[DecisionActRow]) -> String {
    let applied = rows
        .iter()
        .filter(|row| row.state == DecisionActState::Applied)
        .count();
    match rows
        .iter()
        .position(|row| row.state == DecisionActState::Failed)
    {
        None => format!("{applied} of {} acts applied", rows.len()),
        Some(index) => format!(
            "{applied} of {} acts applied; act {} (`{}`) was refused and the acts after it were not run",
            rows.len(),
            index + 1,
            rows[index].tool
        ),
    }
}

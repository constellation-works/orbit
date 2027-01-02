//! The `task.mutation` row a session's task write is owed.

use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::TaskWriteSurface;
use orbit_types::telemetry::AuditEventStatus;
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use super::{DashboardAction, DashboardWrite, Outcome};
use crate::app::exec::SessionAudit;
use crate::app::task;
use crate::app::task::{TaskMutationAudit, audit_status_for_task_mutation_error};

thread_local! {
    static ACTIVE_TARGET_SLOT: RefCell<Option<Rc<RefCell<Option<String>>>>> =
        const { RefCell::new(None) };
}

/// Restores the enclosing command's target slot when its audit scope finishes
/// or unwinds.
struct TargetScope {
    slot: Rc<RefCell<Option<String>>>,
    previous: Option<Rc<RefCell<Option<String>>>>,
}

impl TargetScope {
    fn enter() -> Self {
        let slot = Rc::new(RefCell::new(None));
        let previous = ACTIVE_TARGET_SLOT.with(|active| active.replace(Some(Rc::clone(&slot))));
        Self { slot, previous }
    }

    fn finish(self) -> Option<String> {
        self.slot.borrow_mut().take()
    }
}

impl Drop for TargetScope {
    fn drop(&mut self) {
        let previous = self.previous.take();
        ACTIVE_TARGET_SLOT.with(|active| {
            *active.borrow_mut() = previous;
        });
    }
}

/// Record the target task id located during the active session write so a
/// failed or denied write still attributes its `task.mutation` row to it.
pub(super) fn note_target_id(task_id: &str) {
    ACTIVE_TARGET_SLOT.with(|active| {
        if let Some(slot) = active.borrow().as_ref() {
            *slot.borrow_mut() = Some(task_id.to_string());
        }
    });
}

/// The writer of `write`'s mutation row: its verb, target, caller and detail,
/// with the role given or the one resolved for the model. A write that named
/// no target is recorded against the record it wrote or located before failing.
pub(super) fn writer(write: &DashboardWrite) -> SessionAudit<Outcome> {
    let verb = write.verb;
    let named_target = write.target_id.clone();
    let caller = write.caller.clone();
    let role = write.role.clone();
    let model = write.model.clone();
    let mut detail = write.detail.clone();
    let answer = match &write.action {
        DashboardAction::AnswerDecision { answer, .. } => Some(answer.clone()),
        _ => None,
    };
    let target_scope = TargetScope::enter();
    let started = Instant::now();
    Box::new(move |core, result| {
        let located_target = target_scope.finish();
        let runtime = match core.stored() {
            Ok(stored) => stored,
            Err(error) => {
                tracing::error!(%error,"task mutation audit store unavailable");
                return;
            }
        };
        let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
        let role = role.unwrap_or_else(|| {
            task::resolve_task_mutation_audit_role(runtime.base(), None, model.as_deref())
        });
        let (target_id, status, error_message) = match result {
            Ok(outcome) => (
                written_id(outcome).or(named_target).or(located_target),
                AuditEventStatus::Success,
                None,
            ),
            Err(error) => (
                named_target.or(located_target),
                audit_status_for_task_mutation_error(error),
                Some(match &answer {
                    Some(answer) => without_unknown_answer(error, answer, &mut detail),
                    None => error.to_string(),
                }),
            ),
        };
        task::record_task_mutation_audit(
            runtime,
            TaskMutationAudit {
                verb,
                target_id: target_id.as_deref(),
                role: &role,
                surface: TaskWriteSurface::Web,
                caller: caller.as_deref(),
                status,
                duration_ms,
                error_message,
                detail,
                session_context: None,
            },
        );
    })
}

/// The error text of a refused answer. Text that is no answer of a request is
/// the sender's own words, so neither it nor the row's detail keeps it.
fn without_unknown_answer(error: &OrbitError, answer: &str, detail: &mut Value) -> String {
    let message = error.to_string();
    let unknown = matches!(
        error,
        OrbitError::DecisionRefused {
            code: DecisionRefusalCode::AnswerNotAllowed | DecisionRefusalCode::RequestNotFound,
            ..
        }
    );
    if !unknown {
        return message;
    }
    if let Some(detail) = detail.as_object_mut() {
        detail.shift_remove("answer");
    }
    message.replace(&format!("`{answer}`"), "the sent text")
}

/// The record `outcome` wrote, when the command could not name it.
fn written_id(outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Screened(write) => Some(write.written.task.id.clone()),
        Outcome::Created(id) => Some(id.clone()),
        Outcome::DecisionRequest(request) => Some(request.task_id.clone()),
        _ => None,
    }
}

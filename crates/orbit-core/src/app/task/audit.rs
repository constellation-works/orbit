//! The `task.mutation` row a session's task write is owed.

use orbit_common::observability::trace::TraceContext;
use orbit_types::task::{DecisionRequest, TaskWriteSurface};
use orbit_types::telemetry::AuditEventStatus;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use super::{DashboardAction, DashboardWrite, Outcome};
use crate::app::exec::{SessionAudit, UNKNOWN_NAME, withhold_quoted};
use crate::app::task;
use crate::app::task::{TaskMutationAudit, audit_status_for_task_mutation_error};

thread_local! {
    static ACTIVE_TARGET_SLOT: RefCell<Option<Rc<RefCell<Located>>>> =
        const { RefCell::new(None) };
}

/// What the active session write's press was found to be about.
#[derive(Default)]
struct Located {
    target_id: Option<String>,
    /// The request the sent decision ID names.
    decision_id: Option<String>,
    /// The sent answer is a choice of the request it names.
    registered_answer: bool,
    /// The sent tool is the one the pressed next step calls.
    matched_tool: bool,
}

/// Restores the enclosing command's target slot when its audit scope finishes
/// or unwinds.
struct TargetScope {
    slot: Rc<RefCell<Located>>,
    previous: Option<Rc<RefCell<Located>>>,
}

impl TargetScope {
    fn enter() -> Self {
        let slot = Rc::new(RefCell::new(Located::default()));
        let previous = ACTIVE_TARGET_SLOT.with(|active| active.replace(Some(Rc::clone(&slot))));
        Self { slot, previous }
    }

    fn finish(self) -> Located {
        std::mem::take(&mut self.slot.borrow_mut())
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

/// Record the request found for the active press: its ID and its task, so a failed or
/// denied write still names it on the request line and its `task.mutation`
/// row, and whether `answer` is one of its choices, so the row may keep the
/// text.
pub(super) fn note_decision(request: &DecisionRequest, answer: &str) {
    if let Some(trace) = TraceContext::current() {
        trace.note_task(&request.task_id);
    }
    ACTIVE_TARGET_SLOT.with(|active| {
        if let Some(slot) = active.borrow().as_ref() {
            let mut located = slot.borrow_mut();
            located.target_id = Some(request.task_id.clone());
            located.decision_id = Some(request.id.clone());
            located.registered_answer |= request.allows(answer);
        }
    });
}

/// Record that the looked-up step calls the tool that the press named, so the
/// row may keep the name.
pub(super) fn note_next_step_tool() {
    ACTIVE_TARGET_SLOT.with(|active| {
        if let Some(slot) = active.borrow().as_ref() {
            slot.borrow_mut().matched_tool = true;
        }
    });
}

/// What a row records of a next-step press: the step when it is one of
/// Orbit's, and `tool` only when the caller has matched it to that step. Any
/// other text is the sender's own words, recorded as `unknown`.
pub(super) fn next_step_detail(step: &str, tool: Option<&str>) -> Value {
    json!({
        "step": task::next_step_name(step).unwrap_or(UNKNOWN_NAME),
        "tool": tool.unwrap_or(UNKNOWN_NAME),
    })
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
    let sent_request = match &write.action {
        DashboardAction::AnswerDecision { id, .. } => Some(id.clone()),
        DashboardAction::AnswerListed { entry, .. } => Some(entry.request.clone()),
        _ => None,
    };
    let next_step = match &write.action {
        DashboardAction::RunNextStep { step, tool, .. } => Some((step.clone(), tool.clone())),
        _ => None,
    };
    let target_scope = TargetScope::enter();
    let started = Instant::now();
    Box::new(move |core, result| {
        let Located {
            target_id: located_target,
            decision_id,
            registered_answer,
            matched_tool,
        } = target_scope.finish();
        // Any other text is the sender's own words, so neither the row's
        // detail nor its error keeps it.
        if registered_answer && let (Some(answer), Some(detail)) = (&answer, detail.as_object_mut())
        {
            detail.insert("answer".to_string(), Value::String(answer.clone()));
        }
        if sent_request.is_some()
            && let Some(detail) = detail.as_object_mut()
        {
            let found = decision_id.as_deref().unwrap_or(UNKNOWN_NAME);
            detail.insert("decision_id".to_string(), json!(found));
        }
        if let Some((step, tool)) = &next_step {
            detail = next_step_detail(step, matched_tool.then_some(tool));
        }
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
                Some({
                    let unmatched_answer = answer.as_ref().filter(|_| !registered_answer);
                    let unmatched_request = sent_request.as_ref().filter(|_| decision_id.is_none());
                    [unmatched_answer, unmatched_request]
                        .into_iter()
                        .flatten()
                        .fold(error.to_string(), |text, sent| withhold_quoted(&text, sent))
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

/// The record `outcome` wrote, when the command could not name it.
fn written_id(outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Screened(write) => Some(write.written.task.id.clone()),
        Outcome::Created(id) => Some(id.clone()),
        Outcome::DecisionRequest(request) => Some(request.task_id.clone()),
        _ => None,
    }
}

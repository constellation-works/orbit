use super::*;
use crate::app::port::TaskNotice;
use crate::app::task;
use crate::app::task::TaskNoticePort;
use crate::app::task::what_landed::{admit_done, observe_for_done};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::context::ActorKind;
use crate::runtime::stored::friction::store_for;

/// What an approval or a decision-answered rejection runs on other records
/// once its task lock is released.
#[must_use = "a transition's deferred effects must run after the caller's task lock"]
pub(crate) struct DeferredApprovalEffects {
    /// The status the written transition left.
    previous: TaskStatus,
    task: Task,
    note: Option<String>,
}

impl DeferredApprovalEffects {
    /// The pull-request closure a rejection of `task` from `previous` owes
    /// once its caller releases the task lock.
    pub(crate) fn after_rejection(previous: TaskStatus, task: Task, reason: String) -> Self {
        Self {
            previous,
            task,
            note: Some(reason),
        }
    }
}

/// The caller-supplied parts of an approval, shared by the locked and
/// deferred-effects bodies.
struct ApprovalRequest {
    note: Option<String>,
    decision: Option<TaskDecision>,
    comment: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    history: Vec<orbit_types::task::TaskHistoryEntry>,
    guard_run_ownership: bool,
    guard_open_decision: bool,
    /// The approval comes from a surface whose caller is not a proven
    /// operator, so it cannot close a human crew's task.
    unproven_caller: bool,
    /// Whether approving a task in review must show a landing, and the reason
    /// the caller gave why it lands nothing.
    landing_question: Option<Option<String>>,
}

/// Move a task to backlog through the approval body when its current
/// state is proposed, otherwise through the ordinary governed update.
/// The outer lock keeps the dispatch decision and the selected transition
/// body on one task snapshot.
pub(crate) fn transition_task_to_backlog_with_identity(
    rt: &Run,
    id: &str,
    note: Option<String>,
    comment: Option<String>,
    agent: Option<String>,
    model: Option<String>,
) -> Result<Task, OrbitError> {
    task::with_task_write_locked(rt.stored(), id, || {
        let task = task::get_task(rt.stored(), id)?;
        if task.status == TaskStatus::Proposed {
            ensure_status_change_not_run_owned(
                rt.stored(),
                id,
                RunOwnershipRecovery::WaitOrAskOperator,
            )?;
            approve_task_with_identity(rt, id, note, comment, agent, model)
        } else {
            if note.is_some() {
                return Err(OrbitError::InvalidInput(
                    "`note` on a backlog transition is only valid when approving a proposed task"
                        .to_string(),
                ));
            }
            task::update_task_with_owner(
                rt,
                id,
                TaskUpdateParams {
                    comment,
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
                task::TaskUpdateIdentity {
                    agent,
                    model,
                    operator: false,
                },
                None,
                None,
            )
            .map(|applied| applied.task)
        }
    })
}

/// Trusted approval. Drain promotion calls this while its own run still
/// lists the task, so this path does not apply the operator ownership
/// guard. Operator surfaces use the guarded approval path.
#[cfg(feature = "test-support")]
pub fn approve_task(
    rt: &Run,
    id: &str,
    note: Option<String>,
    comment: Option<String>,
) -> Result<Task, OrbitError> {
    approve_task_with_identity(rt, id, note, comment, None, None)
}

pub fn approve_task_with_identity(
    rt: &Run,
    id: &str,
    note: Option<String>,
    comment: Option<String>,
    agent: Option<String>,
    model: Option<String>,
) -> Result<Task, OrbitError> {
    approve_task_locked(
        rt,
        id,
        ApprovalRequest {
            note,
            decision: None,
            comment,
            agent,
            model,
            history: Vec::new(),
            guard_run_ownership: false,
            guard_open_decision: false,
            unproven_caller: false,
            landing_question: None,
        },
    )
}

/// Trusted approval of `approve_task` that also records
/// `decision` on the approval's history event, for an automated approver
/// whose approval later readers attribute (a drain's
/// [`TaskDecision::DrainApproved`]).
pub(crate) fn approve_task_with_decision(
    rt: &Run,
    id: &str,
    note: Option<String>,
    decision: Option<TaskDecision>,
) -> Result<Task, OrbitError> {
    approve_task_locked(
        rt,
        id,
        ApprovalRequest {
            note,
            decision,
            comment: None,
            agent: None,
            model: None,
            history: Vec::new(),
            guard_run_ownership: false,
            guard_open_decision: false,
            unproven_caller: false,
            landing_question: None,
        },
    )
}

/// Operator approval (`orbit task update --approve` and the dashboard).
///
/// The ownership check runs under the task lock, before any comment or
/// history write. A non-terminal local run whose `input.task_ids` lists
/// the task refuses both `proposed → backlog` and `review → done`.
pub(crate) fn approve_task_guarding_run_ownership(
    rt: &Run,
    id: &str,
    note: Option<String>,
    comment: Option<String>,
    lands_nothing: Option<String>,
    identity: task::TaskUpdateIdentity,
) -> Result<Task, OrbitError> {
    let unproven_caller = !identity.is_operator();
    approve_task_locked(
        rt,
        id,
        ApprovalRequest {
            note,
            decision: None,
            comment,
            agent: identity.agent,
            model: identity.model,
            history: Vec::new(),
            guard_run_ownership: true,
            guard_open_decision: false,
            unproven_caller,
            landing_question: Some(lands_nothing),
        },
    )
}

/// Dashboard approval refuses to supersede a current revision-bound decision.
pub(crate) fn approve_task_for_dashboard(
    rt: &Run,
    id: &str,
    note: Option<String>,
    comment: Option<String>,
    lands_nothing: Option<String>,
    identity: task::TaskUpdateIdentity,
) -> Result<Task, OrbitError> {
    let unproven_caller = !identity.is_operator();
    approve_task_locked(
        rt,
        id,
        ApprovalRequest {
            note,
            decision: None,
            comment,
            agent: identity.agent,
            model: identity.model,
            history: Vec::new(),
            guard_run_ownership: true,
            guard_open_decision: true,
            unproven_caller,
            landing_question: Some(lands_nothing),
        },
    )
}

/// Refuse approval while a decision bound to the current task revision is open.
pub(crate) fn guard_open_approval_decision(rt: &Run, task: &Task) -> Result<(), OrbitError> {
    use orbit_types::task::{DecisionBinding, DecisionRequestState};
    if matches!(task.status, TaskStatus::Proposed | TaskStatus::Review)
        && let Some(request) = task::task_decision_requests_in(
            rt,
            task,
            &task::get_task_history(rt.stored(), &task.id)?,
            &task::get_task_comments(rt.stored(), &task.id)?,
            chrono::Utc::now(),
        )?
        .into_iter()
        .find(|request| {
            request.state == DecisionRequestState::Open
                && matches!(request.binding, DecisionBinding::TaskRevision { .. })
        })
    {
        return Err(OrbitError::InvalidInput(format!(
            "Answer decision request `{}` before approving this task",
            request.id
        )));
    }
    Ok(())
}

fn approve_task_locked(rt: &Run, id: &str, request: ApprovalRequest) -> Result<Task, OrbitError> {
    let (result, effects) = approve_task_deferring_effects(rt, id, request)?;
    run_deferred_approval_effects(rt, effects);
    Ok(result)
}

/// The operator approval of [`approve_task_guarding_run_ownership`]
/// without its effects on other records, for a caller that holds this
/// task's lock across the approval and must run them only after it
/// releases that lock (a decision answer). Cascading resolution touches
/// other tasks and frictions, so it never runs under this task's lock.
pub(crate) fn approve_task_guarded_deferring_effects(
    rt: &Run,
    id: &str,
    note: Option<String>,
    comment: Option<String>,
) -> Result<(Task, DeferredApprovalEffects), OrbitError> {
    approve_with_history(rt, id, note, comment, Vec::new())
}

/// Append the operator's admission and answer receipts with the proposal transition.
pub(crate) fn approve_with_history(
    rt: &Run,
    id: &str,
    note: Option<String>,
    comment: Option<String>,
    history: Vec<orbit_types::task::TaskHistoryEntry>,
) -> Result<(Task, DeferredApprovalEffects), OrbitError> {
    approve_task_deferring_effects(
        rt,
        id,
        ApprovalRequest {
            note,
            decision: None,
            comment,
            agent: None,
            model: None,
            history,
            guard_run_ownership: true,
            guard_open_decision: false,
            unproven_caller: false,
            landing_question: None,
        },
    )
}

/// Run the effects a transition deferred until its caller released the
/// task lock: resolves bookkeeping and PR closure for a review approval,
/// PR closure for a rejection.
pub(crate) fn run_deferred_approval_effects(rt: &Run, effects: DeferredApprovalEffects) {
    let DeferredApprovalEffects {
        previous,
        task,
        note,
    } = effects;
    match task.status {
        TaskStatus::Done => {
            task::record_resolves_side_effects(rt, previous, &task);
            task::close_task_prs_after_transition(rt.host(), previous, &task, note.as_deref());
        }
        TaskStatus::Rejected => {
            TaskNotice(rt.stored()).close_resident_status_line_for_ended_mandate(task.id.as_str());
            task::close_task_prs_after_transition(rt.host(), previous, &task, note.as_deref());
        }
        _ => {}
    }
}

fn approve_task_deferring_effects(
    rt: &Run,
    id: &str,
    request: ApprovalRequest,
) -> Result<(Task, DeferredApprovalEffects), OrbitError> {
    let ApprovalRequest {
        note,
        decision,
        comment,
        agent,
        model,
        history,
        guard_run_ownership,
        guard_open_decision,
        unproven_caller,
        landing_question,
    } = request;
    rt.stored().ensure_coordination_task_write_permitted()?;
    // The forge is read before the task lock.
    let landing = match landing_question {
        Some(_) => observe_for_done(rt, id, Some(TaskStatus::Done))?,
        None => None,
    };
    let note = note.map(|value| redact_all(&value));
    refuse_resident_comment_in_transition(comment.as_deref())?;
    let comment = comment.map(|value| redact_all(&value));
    let (canonical_agent, canonical_model) = rt
        .base()
        .try_canonical_agent_model_identity(agent.as_deref(), model.as_deref())?;
    let actor = rt.base().actor().clone();
    let effective_label = effective_actor_label(
        &actor.label,
        canonical_agent.as_deref(),
        canonical_model.as_deref(),
    )?;
    let append_comments = build_task_comments(comment, effective_label.as_str())?;
    let writer = task::task_field_writer(
        agent.is_none() && model.is_none() && actor.kind == ActorKind::Human,
        unproven_caller,
        canonical_agent.as_deref(),
        canonical_model.as_deref(),
        &actor.label,
    );
    let result = task::with_task_write_locked(rt.stored(), id, || {
        let task = task::get_task(rt.stored(), id)?;
        #[cfg(test)]
        super::reject::apply_transition_read_hook(rt.stored(), id)?;
        if guard_open_decision {
            guard_open_approval_decision(rt, &task)?;
        }
        if guard_run_ownership && matches!(task.status, TaskStatus::Proposed | TaskStatus::Review) {
            let recovery = run_ownership_recovery_for_identity(
                rt.base().actor().kind,
                canonical_agent.as_deref(),
                canonical_model.as_deref(),
                actor.label.as_str(),
            );
            ensure_status_change_not_run_owned(rt.stored(), id, recovery)?;
        }
        let mut history = history.clone();
        if let Some(reason) = &landing_question {
            let target = match task.status {
                TaskStatus::Review => TaskStatus::Done,
                _ => TaskStatus::Backlog,
            };
            history.extend(admit_done(
                &task,
                Some(target),
                landing.as_ref(),
                reason.as_deref(),
                &effective_label,
            )?);
        }
        let implemented_by =
            implementation_label(&task, effective_label.as_str(), canonical_model.as_deref());
        if task.status == TaskStatus::Review {
            if unproven_caller && let Some(human) = rt.host().human_crew(task.crew.as_deref()) {
                return Err(task::update::human_crew_close_refusal(id, &human.name));
            }
            super::ensure_completion_gates(rt.stored(), &task)?;
            super::ensure_completion_run_stopped(rt, &task, None, None)?;
        }
        if task.status == TaskStatus::Proposed {
            task::update::refuse_unauthorized_stable_tier_breaking_release(
                rt.host(),
                &task,
                TaskStatus::Backlog,
                writer,
            )?;
        }

        match task.status {
            TaskStatus::Proposed => rt.stored().stores().task_records().update(
                id,
                StoreTaskUpdateParams {
                    actor: effective_label.clone(),
                    status_event: Some(PROPOSAL_APPROVED_EVENT.to_string()),
                    status_note: note.clone(),
                    status_decision: decision.clone(),
                    append_history: history,
                    append_comments: append_comments.clone(),
                    expected_status: Some(vec![task.status]),
                    ..StoreTaskUpdateParams::from(TaskUpdateParams {
                        status: Some(TaskStatus::Backlog),
                        ..Default::default()
                    })
                },
            ),
            TaskStatus::Review => rt.stored().stores().task_records().update(
                id,
                StoreTaskUpdateParams {
                    actor: effective_label.clone(),
                    implemented_by: implemented_by.clone().map(Some),
                    status_event: Some("review_approved".to_string()),
                    status_note: note.clone(),
                    append_history: history,
                    append_comments: append_comments.clone(),
                    expected_status: Some(vec![task.status]),
                    answers_reopening: writer == task::TaskFieldWriter::Operator,
                    ..StoreTaskUpdateParams::from(TaskUpdateParams {
                        status: Some(TaskStatus::Done),
                        ..Default::default()
                    })
                },
            ),
            other => Err(OrbitError::InvalidInput(format!(
                "task '{id}' is in status '{other}'; approve requires 'proposed' or 'review'"
            ))),
        }
    })?;
    let effects = DeferredApprovalEffects {
        // Approval to done only ever leaves `review`; an approval to
        // backlog has no deferred effects.
        previous: TaskStatus::Review,
        task: result.clone(),
        note,
    };
    Ok((result, effects))
}

/// Refuse a done transition whose unqualified `resolves` target lives in
/// another workspace on this host (ORB-11078).
///
/// Same-workspace targets and IDs that cannot be shown to belong
/// elsewhere stay on the existing auto-resolve / dangling path.
pub(crate) fn ensure_resolves_are_workspace_local(
    rt: &Stored,
    task: &Task,
) -> Result<(), OrbitError> {
    let Ok(frictions) = store_for(rt) else {
        return Ok(());
    };
    let workspace_id = rt.base().workspace_id()?;
    ensure_resolves_targets_are_workspace_local(&frictions, &workspace_id, task)
}

/// Rejects an unqualified `resolves` friction ID that is missing locally
/// but present in another workspace on this host.
fn ensure_resolves_targets_are_workspace_local(
    frictions: &WorkspaceFrictions,
    workspace_id: &str,
    task: &Task,
) -> Result<(), OrbitError> {
    for relation in &task.relations {
        if relation.relation_type != TaskRelationType::Resolves {
            continue;
        }
        let target = relation.target.as_str();
        if !is_valid_friction_id(target) {
            continue;
        }
        if frictions.show(target)?.is_some() {
            continue;
        }
        let found_in = frictions.foreign_owners_of(target)?;
        if !found_in.is_empty() {
            return Err(OrbitError::friction_not_local(
                target,
                task.id.clone(),
                workspace_id,
                found_in,
            ));
        }
    }
    Ok(())
}

use orbit_common::OrbitError;
use orbit_common::governance::authorization::{
    CallerCapabilities, CallerEnvelope, DESKTOP_TASK_EDIT, authorize,
};
use orbit_common::security::redaction::redact_all;
use orbit_common::security::release::sha256_hex;
use orbit_store::contract::{AtomicTaskMutationOutcome, DesktopTaskMutationParams};
use orbit_types::desktop::*;
use orbit_types::task::{
    DesktopMutationReceipt, REVIEW_VERDICT_RECORDED_EVENT, RecordedReviewVerdict, Task,
    TaskDecision, TaskHistoryEntry, TaskStatus,
};
use orbit_types::tool::ToolSessionContext;

use super::authorization::{desktop_completion_allowed, desktop_status_allowed};
use super::review::{desktop_observe_pr_head, desktop_validate_verdict};
use super::snapshot::desktop_task_snapshot;
use super::validation::{bounded_text, criteria, invalid};
use crate::app::port::TaskResident;
use crate::app::task;
use crate::app::task::TaskFieldWriter;
use crate::app::task::TaskRecords;
use crate::app::task::current_task_write_provenance;
use crate::app::task::pilot::pilot_requirement_edit_history;
use crate::app::task::{
    SYSTEM_ACTOR_LABEL, TaskResidentPort, TaskUpdateParams, effective_actor_label,
    pending_resolves_history,
};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

/// Task history event recording that the PR closure of a desktop request's
/// terminal transition ran. Its note is `desktop_request=<id>`.
const DESKTOP_PR_CLOSURE_EVENT: &str = "desktop_pr_closure";

#[cfg(test)]
thread_local! {
    pub(super) static FAIL_SIDE_EFFECT_READ: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

pub fn desktop_task_write(
    rt: &Run,
    mut request: DesktopTaskRequest,
    agent: Option<String>,
    model: Option<String>,
    session: &ToolSessionContext,
) -> Result<DesktopTaskWriteResult, OrbitError> {
    if matches!(&request.operation, DesktopTaskOperation::Create { .. }) {
        let (task_id, replayed) =
            task::create_desktop_proposed_task(rt, request, agent, model, session)?;
        let mut result = desktop_write_result(rt, &task_id, replayed, None, session)?;
        let created = task::get_task(rt.stored(), &task_id).map_err(|error| {
            OrbitError::DesktopWriteAccepted {
                task_id: task_id.clone(),
                reason: error.to_string(),
            }
        })?;
        result
            .warnings
            .extend(task::unlinked_friction_warning(&created));
        return Ok(result);
    }
    rt.stored().ensure_coordination_task_write_permitted()?;
    task::validate_request_id(&request.request_id)?;
    if matches!(&request.operation, DesktopTaskOperation::Edit { .. }) {
        authorize(
            &DESKTOP_TASK_EDIT,
            &CallerCapabilities::resolve(&CallerEnvelope::mcp_session(session)),
        )
        .map_err(|denial| OrbitError::CapabilityDenied(denial.to_string()))?;
    }
    // Preserve the refusal until after receipt lookup: older versions committed
    // sanitized resident comments and retries must still match their digest.
    let mut resident_redaction_error = None;
    // Redact before digesting and durably writing; retries bind to the safe persisted payload.
    match &mut request.operation {
        DesktopTaskOperation::Create { .. } => unreachable!(),
        DesktopTaskOperation::Edit { fields, .. } => sanitize(fields),
        DesktopTaskOperation::Comment { comment, .. } => {
            resident_redaction_error = TaskResident(rt)
                .refuse_resident_comment_needing_redaction(comment.as_str())
                .err();
            *comment = redact_all(comment);
        }
        DesktopTaskOperation::Review { verdict, .. } => {
            verdict.rationale = redact_all(&verdict.rationale);
            for e in &mut verdict.evidence {
                *e = redact_all(e);
            }
            for c in &mut verdict.criteria {
                c.criterion = redact_all(&c.criterion);
                for e in &mut c.evidence {
                    *e = redact_all(e);
                }
            }
        }
    }
    let payload = serde_json::to_vec(&request).map_err(|e| invalid(&e.to_string()))?;
    if payload.len() > 262_144 {
        return Err(invalid("desktop request exceeds 256 KiB"));
    }
    let digest = sha256_hex(&payload);
    let (agent, model) = rt
        .base()
        .try_canonical_agent_model_identity(agent.as_deref(), model.as_deref())?;
    let actor =
        effective_actor_label(&rt.base().actor().label, agent.as_deref(), model.as_deref())?;
    let (id, expected_revision) = match &request.operation {
        DesktopTaskOperation::Edit {
            id,
            expected_revision,
            ..
        }
        | DesktopTaskOperation::Comment {
            id,
            expected_revision,
            ..
        }
        | DesktopTaskOperation::Review {
            id,
            expected_revision,
            ..
        } => (id.clone(), expected_revision.clone()),
        DesktopTaskOperation::Create { .. } => unreachable!(),
    };
    // Slow PR observation precedes the bundle lock; the locked revision guards the linkage.
    for entry in task::get_task_history(rt.stored(), &id)?
        .iter()
        .filter(|h| h.event == "desktop_mutation")
    {
        if let Some(receipt) = DesktopMutationReceipt::from_entry(entry, &request.request_id)
            .map_err(|e| invalid(&e.to_string()))?
        {
            if receipt.payload_digest != digest {
                return Err(invalid("request identity reused with a different payload"));
            }
            return desktop_write_result(rt, &id, true, Some(&request.request_id), session);
        }
    }
    let pull_request = if let DesktopTaskOperation::Review {
        verdict, complete, ..
    } = &request.operation
    {
        desktop_observe_pr_head(rt, &task::get_task(rt.stored(), &id)?, verdict, *complete)?
    } else {
        None
    };
    let head = pull_request.as_ref().map(|pr| pr.head.clone());
    // A claim refuses the write, except a security verdict it admits.
    let claimed = match (&request.operation, pull_request.as_ref()) {
        (
            DesktopTaskOperation::Review {
                verdict,
                complete: false,
                ..
            },
            Some(pull_request),
        ) if verdict.security_review => match pull_request.url.as_deref() {
            Some(url) => task::claimed_review(
                rt,
                &task::get_task(rt.stored(), &id)?,
                url,
                &pull_request.head,
            )?,
            None => None,
        },
        _ => None,
    };
    // What landed is read before the lock too.
    let landing = match &request.operation {
        DesktopTaskOperation::Review { complete: true, .. } => {
            Some(task::task_landing(rt, &task::get_task(rt.stored(), &id)?)?)
        }
        _ => None,
    };
    let mut outcome = None;
    let mut write = || {
            for entry in task::get_task_history(rt.stored(), &id)?
                .iter()
                .filter(|h| h.event == "desktop_mutation")
            {
                if let Some(receipt) =
                    DesktopMutationReceipt::from_entry(entry, &request.request_id)
                        .map_err(|e| invalid(&e.to_string()))?
                {
                    if receipt.payload_digest != digest {
                        return Err(invalid("request identity reused with a different payload"));
                    }
                    outcome = Some(AtomicTaskMutationOutcome::AlreadyApplied);
                    return Ok(());
                }
            }
            if let Some(error) = resident_redaction_error.take() {
                return Err(error);
            }
            if rt.stored().stores().tasks().desktop_task_revision(&id)? != expected_revision {
                return Err(OrbitError::TaskRevisionConflict {
                    task_id: id.clone(),
                });
            }
            let task = task::get_task(rt.stored(), &id)?;
            let mut fields = DesktopTaskFields::default();
            let mut crew_source = None;
            let mut comment = None;
            let mut status = None;
            let mut append_history = Vec::new();
            match &request.operation {
                DesktopTaskOperation::Edit { fields: f, .. } => {
                    if matches!(task.status, TaskStatus::Done | TaskStatus::Archived) {
                        return Err(invalid("terminal tasks cannot be edited through desktop"));
                    }
                    if let Some(target) = f.status {
                        desktop_status_allowed(rt, &task, target, session)?;
                        if task.status == TaskStatus::Proposed
                            && target == TaskStatus::Backlog
                            && (f.title.is_some()
                                || f.description.is_some()
                                || f.acceptance_criteria.is_some()
                                || f.priority.is_some()
                                || f.crew.is_some())
                        {
                            return Err(invalid(
                                "proposal approval cannot be combined with field edits",
                            ));
                        }
                        status = Some(target);
                    }
                    if let Some(v) = &f.title {
                        bounded_text(v, true)?;
                    }
                    if let Some(v) = &f.description {
                        bounded_text(v, false)?;
                    }
                    if let Some(v) = &f.acceptance_criteria {
                        criteria(v)?;
                    }
                    // Desktop edits carry no operator-decision grant, so they
                    // are held to an agent's field rules [ORB-16872].
                    let validated = task::validate_and_normalize_task_field_edits(
                        rt,
                        &id,
                        &task,
                        TaskUpdateParams {
                            title: f.title.clone(),
                            description: f.description.clone(),
                            acceptance_criteria: f.acceptance_criteria.clone(),
                            priority: f.priority,
                            crew: f.crew.clone().map(Some),
                            ..Default::default()
                        },
                        TaskFieldWriter::Agent,
                    )?;
                    crew_source = validated.crew_source;
                    let v = validated.params;
                    if let Some(edit) =
                        pilot_requirement_edit_history(rt.stored(), &task, &v, &actor)?
                    {
                        append_history.push(edit);
                    }
                    fields = DesktopTaskFields {
                        status: None,
                        title: v.title,
                        description: v.description,
                        acceptance_criteria: v.acceptance_criteria,
                        priority: v.priority,
                        crew: v.crew.map(|crew| crew.unwrap_or_default()),
                    };
                }
                DesktopTaskOperation::Comment { comment: c, .. } => {
                    bounded_text(c, true)?;
                    // Desktop writes carry no operator-decision grant, so the
                    // resident human-writer exemption never applies here.
                    TaskResident(rt).admit_locked_resident_comment(
                        &task,
                        Some(c.as_str()),
                        false,
                    )?;
                    comment = Some(c.clone());
                }
                DesktopTaskOperation::Review {
                    verdict, complete, ..
                } => {
                    desktop_validate_verdict(rt.stored(), &task, verdict, pull_request.as_ref())?;
                    if *complete {
                        if verdict.decision != DesktopReviewDecision::Accept {
                            return Err(invalid("changes requested cannot complete a task"));
                        }
                        desktop_completion_allowed(rt, &task, session)?;
                        if verdict.expected_head != head {
                            return Err(invalid("reviewed PR head changed or cannot be verified"));
                        }
                        if let Some(reason) = pull_request
                            .as_ref()
                            .and_then(|pr| pr.completion_refusal.as_deref())
                        {
                            return Err(invalid(reason));
                        }
                        if let Some(landing) = &landing {
                            task::refuse_unlanded(
                                &id,
                                landing,
                                "record the verdict without `complete`",
                            )?;
                        }
                        status = Some(TaskStatus::Done);
                        // Committed with the receipt, so a replay retries
                        // targets the first call never reached.
                        append_history = pending_resolves_history(&task);
                    }
                    // The audit names where the reviewed run executed and
                    // which pull request the verdict observed.
                    let mut audit = format!(
                        "desktop_review_verdict={}\nreviewed_revision={}\nrequest_id={}",
                        serde_json::to_string(verdict).map_err(|e| invalid(&e.to_string()))?,
                        expected_revision,
                        request.request_id
                    );
                    if let Some(location) = &task.job_run_machine {
                        audit.push_str(&format!("\nexecution_machine={}", location.machine_id));
                    }
                    if let Some(url) = pull_request.as_ref().and_then(|pr| pr.url.as_deref()) {
                        audit.push_str(&format!("\npull_request={url}"));
                    }
                    comment = Some(audit);
                    if let Some((head, url)) = pull_request
                        .as_ref()
                        .and_then(|pr| Some((pr.head.clone(), pr.url.clone()?)))
                    {
                        let recorded = RecordedReviewVerdict {
                            decision: verdict.decision,
                            head,
                            pull_request: url,
                            reviewer: actor.clone(),
                            security_review: verdict.security_review,
                        };
                        let mut entry = TaskHistoryEntry::new(
                            chrono::Utc::now(),
                            actor.clone(),
                            REVIEW_VERDICT_RECORDED_EVENT,
                        );
                        if let Some(admitted) = &claimed {
                            entry.actor =
                                current_task_write_provenance().and_then(|p| p.actor.map(|a| *a));
                            task::check_claimed_review(
                                rt.stored(),
                                &task,
                                &entry,
                                &actor,
                                admitted,
                            )?;
                            entry.actor = None;
                        }
                        append_history.push(
                            entry.with_decision(Some(TaskDecision::ReviewVerdict(recorded))),
                        );
                    }
                }
                DesktopTaskOperation::Create { .. } => unreachable!(),
            }
            let tasks = rt.stored().stores().tasks();
            let apply = if claimed.is_some() {
                TaskV2Store::apply_claimed_desktop_review
            } else {
                TaskV2Store::apply_desktop_task_mutation
            };
            outcome = Some(apply(
                &tasks,
                &id,
                &DesktopTaskMutationParams {
                    actor: actor.clone(),
                    request_id: request.request_id.clone(),
                    payload_digest: digest.clone(),
                    expected_revision: expected_revision.clone(),
                    fields,
                    crew_source,
                    comment,
                    status,
                    append_history,
                    write_provenance: current_task_write_provenance(),
                },
            )?);
            Ok(())
    };
    let tasks = rt.stored().stores().tasks();
    if claimed.is_some() {
        tasks.with_task_handed_off_review_lock(&id, &mut write)?;
    } else {
        tasks.with_task_write_lock(&id, &mut write)?;
    }
    if outcome == Some(AtomicTaskMutationOutcome::Stale) {
        return Err(OrbitError::TaskRevisionConflict {
            task_id: id.clone(),
        });
    }
    desktop_write_result(
        rt,
        &id,
        outcome == Some(AtomicTaskMutationOutcome::AlreadyApplied),
        Some(&request.request_id),
        session,
    )
}

/// The post-commit side effects and snapshot of a desktop write. The
/// first call and every replay of `request_id` run the same steps, each
/// finishing only what the task's history records as unfinished, so a
/// replay completes what a failed first call left behind.
pub(in crate::app::task) fn desktop_write_result(
    rt: &Run,
    id: &str,
    replayed: bool,
    request_id: Option<&str>,
    session: &ToolSessionContext,
) -> Result<DesktopTaskWriteResult, OrbitError> {
    let refresh = || {
        let task = desktop_side_effect_task(rt.stored(), id)?;
        rt.stored().stores().task_records().index_task(&task);
        if let Some(request_id) = request_id {
            desktop_close_transition_prs(rt.host(), request_id, &task);
        }
        // A completion committed its targets as pending with its
        // receipt; any other write only retries earlier failures.
        task::record_resolves_side_effects(rt, task.status, &task);
        Ok(DesktopTaskWriteResult {
            snapshot: desktop_task_snapshot(rt, id, session)?,
            replayed,
            warnings: Vec::new(),
        })
    };
    refresh().map_err(|error: OrbitError| OrbitError::DesktopWriteAccepted {
        task_id: id.into(),
        reason: error.to_string(),
    })
}

fn desktop_side_effect_task(rt: &Stored, id: &str) -> Result<Task, OrbitError> {
    #[cfg(test)]
    if FAIL_SIDE_EFFECT_READ.with(|fail| fail.replace(false)) {
        return Err(OrbitError::Execution(
            "injected post-lock task read failure".to_string(),
        ));
    }
    task::get_task(rt, id)
}

/// Close the PRs of the terminal transition `request_id` committed,
/// unless a [`DESKTOP_PR_CLOSURE_EVENT`] records that the pass already
/// ran. A later status decision wins over the request's transition.
fn desktop_close_transition_prs(rt: &Host, request_id: &str, task: &Task) {
    let history = match task::get_task_history(rt.stored(), &task.id) {
        Ok(history) => history,
        Err(error) => {
            tracing::warn!(
                task_id = %task.id,
                %error,
                "reading the desktop receipt for PR closure failed"
            );
            return;
        }
    };
    let transition = history
        .iter()
        .filter(|h| h.event == "desktop_mutation")
        .find_map(
            |h| match DesktopMutationReceipt::from_entry(h, request_id) {
                Ok(Some(receipt)) => Some(Ok((h, receipt))),
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            },
        );
    let (entry, receipt) = match transition {
        Some(Ok(transition)) => transition,
        Some(Err(error)) => {
            tracing::warn!(
                task_id = %task.id,
                %error,
                "reading the desktop receipt for PR closure failed"
            );
            return;
        }
        None => return,
    };
    let Some((previous, committed)) = entry.from_status.zip(entry.to_status) else {
        return;
    };
    if !committed.is_terminal() || task.status != committed {
        return;
    }
    for entry in history
        .iter()
        .filter(|h| h.event == DESKTOP_PR_CLOSURE_EVENT)
    {
        match DesktopMutationReceipt::from_entry(entry, request_id) {
            Ok(None) => {}
            Ok(Some(_)) => return,
            Err(error) => {
                tracing::warn!(
                    task_id = %task.id,
                    %error,
                    "reading the desktop PR closure marker failed"
                );
                return;
            }
        }
    }
    if !task::close_task_prs_after_transition(rt, previous, task, None) {
        return;
    }
    let entry = TaskHistoryEntry::new(
        chrono::Utc::now(),
        SYSTEM_ACTOR_LABEL,
        DESKTOP_PR_CLOSURE_EVENT,
    )
    .with_note(Some(format!("desktop_request={request_id}")))
    .with_decision(Some(TaskDecision::DesktopMutation(receipt)));
    if let Err(error) = task::append_system_history(rt.stored(), &task.id, vec![entry]) {
        tracing::warn!(
            task_id = %task.id,
            %error,
            "recording the desktop PR closure on the task failed"
        );
    }
}

fn sanitize(fields: &mut DesktopTaskFields) {
    fields.title = fields.title.as_ref().map(|v| redact_all(v));
    fields.description = fields.description.as_ref().map(|v| redact_all(v));
    if let Some(v) = &mut fields.acceptance_criteria {
        for c in v {
            *c = redact_all(c);
        }
    }
}

use orbit_common::OrbitError;
use orbit_engine::TaskAutomationUpdate;
use orbit_types::record::OrbitEvent;
use orbit_types::task::{
    GITHUB_PR_EXTERNAL_REF_SYSTEM, Task, TaskStatus, push_external_ref_if_missing,
};
use orbit_types::workflow::ReviewGateHistoryEvent;
use orbit_types::workflow::handoff::FindingInvalidReport;

use crate::app::review::evidence::resume_evidence_hold;
use crate::app::run::ensure_run_not_terminal;
use crate::app::task;
use crate::app::task::TaskRecordUpdateParams as StoreTaskUpdateParams;
use crate::app::task::TaskRecords;
use crate::app::task::{
    AnalyzedFinding, FindingEvidence, InvalidFinding, SYSTEM_ACTOR_LABEL, TaskAttributionInput,
    TaskUpdateParams, VerdictConfidence, VerdictSource, VerdictWrite, assemble_task_attribution,
};
use crate::app::task::{
    ensure_completion_gates, ensure_task_has_execution_plan, in_progress_transition_requires_plan,
};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::context::trusted_write_identity;

/// Apply an automation update while holding the task write lock across the
/// whole read-modify-write.
///
/// ORB-11623: delivery automation previously read the task, derived
/// attribution and a replacement `external_refs` vector, then wrote through
/// `task_records().update` with no lock and `expected_status: None`. The
/// store locks each write, not the read that decided it, so an operator
/// transition or another ref writer in that gap was overwritten. The lock
/// is re-entrant per thread, so the store's own per-write locking still
/// holds underneath.
pub(super) fn apply_locked_task_automation_update(
    runtime: &Run,
    task_id: &str,
    update: TaskAutomationUpdate,
    bound_run_id: Option<&str>,
) -> Result<(), OrbitError> {
    // The landing a done transition names: its status note, else the PR this
    // update records (a batch merge passes only the merged PR's ref).
    let landing_note = update.status_note.clone().or_else(|| {
        update
            .external_refs
            .iter()
            .find(|reference| reference.system == GITHUB_PR_EXTERNAL_REF_SYSTEM)
            .map(|reference| format!("pull request #{}", reference.id))
    });
    let holds_evidence = update
        .status_event
        .as_deref()
        .and_then(ReviewGateHistoryEvent::from_event)
        == Some(ReviewGateHistoryEvent::AwaitingEvidence);
    let mut update = Some(update);
    let mut updated: Option<(Task, TaskStatus)> = None;
    runtime
        .stored()
        .stores()
        .tasks()
        .with_task_write_lock(task_id, &mut || {
            let update = update.take().ok_or_else(|| {
                OrbitError::Execution(
                    "task automation update body was invoked more than once".to_string(),
                )
            })?;
            updated = Some(apply_task_automation_update_under_lock(
                runtime.stored(),
                task_id,
                update,
                bound_run_id,
            )?);
            if holds_evidence {
                resume_evidence_hold(runtime, task_id)?;
            }
            Ok(())
        })?;
    let (task, previous_status) = updated.ok_or_else(|| {
        OrbitError::Execution(
            "task automation update body did not run under the task lock".to_string(),
        )
    })?;
    task::record_resolves_side_effects(runtime, previous_status, &task);
    task::close_task_prs_after_transition(
        runtime.host(),
        previous_status,
        &task,
        landing_note.as_deref(),
    );
    Ok(())
}

/// Returns the written task and the status it replaced.
fn apply_task_automation_update_under_lock(
    runtime: &Stored,
    task_id: &str,
    update: TaskAutomationUpdate,
    bound_run_id: Option<&str>,
) -> Result<(Task, TaskStatus), OrbitError> {
    if let Some(run_id) = bound_run_id {
        ensure_run_not_terminal(runtime.stores().jobs(), run_id)?;
    }
    let existing_task = task::get_task(runtime, task_id)?;
    if update
        .expected_status
        .is_some_and(|expected| expected != existing_task.status)
    {
        return Err(OrbitError::CapabilityDenied(
            "task status changed after the automation decision; refusing a stale transition".into(),
        ));
    }
    if update.status == Some(TaskStatus::InProgress)
        && in_progress_transition_requires_plan(existing_task.status)
    {
        ensure_task_has_execution_plan(task_id, existing_task.plan.as_str())?;
    }
    if update.status == Some(TaskStatus::Done) && existing_task.status != TaskStatus::Done {
        ensure_completion_gates(runtime, &existing_task)?;
    }
    let (agent, model) = trusted_write_identity(update.agent.as_deref(), update.model.as_deref());
    let runtime_model_identity = super::host::actor_model_identity(runtime.base());
    let attribution = assemble_task_attribution(
        &existing_task,
        TaskAttributionInput {
            default_actor_label: SYSTEM_ACTOR_LABEL,
            actor_override: Some(SYSTEM_ACTOR_LABEL),
            agent: agent.as_deref(),
            model: model.as_deref(),
            runtime_model_identity: runtime_model_identity.as_deref(),
            plan_changed: update.plan.is_some(),
            target_status: update.status,
            explicit_planned_by: None,
            explicit_implemented_by: update.implemented_by.clone().map(Some).as_ref(),
        },
    )?;
    runtime.base().with_mutation(|| {
        let external_refs = if update.external_refs.is_empty() {
            None
        } else {
            // Merge against the latest locked state. `external_refs` is a
            // wholesale replacement in the store, so a re-entrant writer that
            // landed a ref after the decision snapshot would otherwise be lost.
            let mut refs = task::get_task(runtime, task_id)?.external_refs;
            for external_ref in update.external_refs.clone() {
                push_external_ref_if_missing(&mut refs, external_ref);
            }
            Some(refs)
        };
        let task = runtime.stores().task_records().update(
            task_id,
            StoreTaskUpdateParams {
                job_run_machine: update
                    .job_run_id
                    .as_ref()
                    .map(|run_id| {
                        runtime
                            .stores()
                            .jobs()
                            .get_job_run(run_id)
                            .map(|run| run.and_then(|run| run.executed_on))
                    })
                    .transpose()?,
                actor: attribution.actor.clone(),
                planned_by: attribution.planned_by.clone(),
                implemented_by: attribution.implemented_by.clone(),
                external_refs,
                status_event: update.status_event.clone(),
                status_note: update
                    .status_note
                    .as_deref()
                    .map(orbit_common::security::redaction::redact_all),
                status_decision: update.status_decision.clone(),
                append_history: update.append_history.clone(),
                append_comments: update.append_comments.clone(),
                expected_status: Some(vec![existing_task.status]),
                ..StoreTaskUpdateParams::from(TaskUpdateParams {
                    plan: update.plan.clone(),
                    execution_summary: update.execution_summary.clone(),
                    status: update.status,
                    job_run_id: update.job_run_id.clone().map(Some),
                    context_files: update.context_files.clone(),
                    upsert_artifacts: update.upsert_artifacts.clone(),
                    ..Default::default()
                })
            },
        )?;
        Ok((
            (task.clone(), existing_task.status),
            OrbitEvent::TaskUpdated {
                id: task_id.to_string(),
            },
        ))
    })
}

pub(super) fn apply_task_automation_update(
    runtime: &Run,
    task_id: &str,
    update: TaskAutomationUpdate,
    bound_run_id: Option<&str>,
) -> Result<(), OrbitError> {
    if let Some(run_id) = bound_run_id {
        ensure_run_not_terminal(runtime.stored().stores().jobs(), run_id)?;
    }
    if let Some(owner) = runtime.claim_owner() {
        if task_id != owner.binding().task_id {
            return Err(OrbitError::PolicyDenied(
                "worker task binding mismatch".into(),
            ));
        }
        if update
            .job_run_id
            .as_ref()
            .is_some_and(|run| run != &owner.binding().bound_run_id)
        {
            return Err(OrbitError::PolicyDenied(
                "worker run binding mismatch".into(),
            ));
        }
        let comment = (!update.append_comments.is_empty()).then(|| {
            update
                .append_comments
                .iter()
                .map(|comment| comment.message.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        });
        let candidate_resume = match (update.status_event.as_deref(), update.status_decision) {
            (
                Some(orbit_types::task::CANDIDATE_RESUME_EVENT),
                Some(orbit_types::task::TaskDecision::CandidateResume(mut resume)),
            ) => {
                let binding = owner.binding();
                if resume
                    .run_id
                    .as_deref()
                    .is_some_and(|run| run != binding.bound_run_id)
                {
                    return Err(OrbitError::PolicyDenied(
                        "worker run binding mismatch".into(),
                    ));
                }
                resume.run_id = Some(binding.bound_run_id.clone());
                resume.claim_id = Some(binding.claim_id.clone());
                resume.machine_id = Some(binding.execution.machine_id.clone());
                Some(Box::new(resume))
            }
            _ => None,
        };
        // Only these single, typed host events cross the claim boundary.
        // Never forward arbitrary history entries from a worker.
        let pr_event = match update.append_history.as_slice() {
            [entry]
                if matches!(
                    entry.decision,
                    Some(
                        orbit_types::task::TaskDecision::PrEvidenceFollowup(_)
                            | orbit_types::task::TaskDecision::PrSectionGap(_)
                    )
                ) =>
            {
                Some(entry)
            }
            _ => None,
        };
        let worker_update = orbit_store::contract::ClaimWorkerUpdate {
            status: update.status,
            plan: update.plan,
            context_files: update.context_files,
            external_refs: update.external_refs,
            pr_history: pr_event
                .and_then(|entry| entry.decision.clone())
                .map(Box::new),
            expected_status: pr_event.and(update.expected_status),
            status_note: update
                .status_note
                .as_deref()
                .or_else(|| pr_event.and_then(|entry| entry.note.as_deref()))
                .map(orbit_common::security::redaction::redact_all),
            candidate_resume,
            evidence: orbit_store::contract::ClaimEvidence {
                summary: update.execution_summary,
                comment,
                ..Default::default()
            },
        };
        // The owner rejects artifacts inside `_worker_update`; send them
        // through the separately fenced artifact adapter so transport errors
        // surface to callers (such as `persist_uncommitted_diff_artifact`).
        if !update.upsert_artifacts.is_empty() {
            owner.call(
                "orbit.task.artifact.put",
                serde_json::json!({
                    "id": task_id,
                    "artifacts": update.upsert_artifacts,
                }),
                Default::default(),
            )?;
            if worker_update == orbit_store::contract::ClaimWorkerUpdate::default() {
                return Ok(());
            }
        }
        owner.host_call(
            "orbit.task.update",
            serde_json::json!({
                "id": task_id,
                "_worker_update": worker_update,
            }),
        )?;
        return Ok(());
    }
    apply_locked_task_automation_update(runtime, task_id, update, bound_run_id)
}

/// Record an implementer's verified `finding-invalid.json` report as the
/// REJECTED finding verdict
/// [`reject_invalid_finding`](crate::app::task::reject_invalid_finding) writes,
/// attributed to the run and its resolved crew. A claimed leaf cannot write
/// the owner's task, and a verdict that did not record refuses the commit.
pub(super) fn reject_invalid_finding(
    runtime: &Run,
    report: &FindingInvalidReport,
    base_branch: &str,
) -> Result<(), OrbitError> {
    if runtime.base().role().is_worker() {
        return Err(OrbitError::PolicyDenied(
            "a claimed run cannot reject the owner's review finding".to_string(),
        ));
    }
    let crew =
        super::claims::get_job_run(runtime, &report.run_id)?.and_then(|run| run.resolved_crew);
    let finding = InvalidFinding {
        source: VerdictSource::Implementer,
        analyzed: AnalyzedFinding {
            fingerprint: &report.finding_fingerprint,
            status: TaskStatus::InProgress,
            // A task in progress admits no other route's verdict.
            history_boundary: None,
        },
        verified_sha: &report.tested_head,
        base_branch,
        confidence: VerdictConfidence::High,
        detail: &report.reasoning,
        evidence: report
            .evidence
            .iter()
            .map(|citation| FindingEvidence {
                location: citation.location.clone(),
                note: citation.note.clone(),
            })
            .collect(),
        crew: crew.as_deref(),
        run_id: Some(&report.run_id),
    };
    match task::reject_invalid_finding(runtime.stored(), &report.task_id, &finding)? {
        VerdictWrite::Recorded(_) => Ok(()),
        VerdictWrite::Superseded { reason, detail } => Err(OrbitError::Execution(format!(
            "finding_invalid_unrecorded: {reason}: {detail}"
        ))),
    }
}

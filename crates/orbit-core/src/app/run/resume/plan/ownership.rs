use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_types::record::OrbitEvent;
use orbit_types::task::{Task, TaskDecision, TaskHistoryEntry, TaskStatus};
use serde_json::Value;
use std::collections::BTreeSet;

use super::ResumePlan;
use crate::app::run::get_job_run_backend;
use crate::app::run::resume::binding::{blocking_run_id, requeuing_run_id};
use crate::app::task::{self, SYSTEM_ACTOR_LABEL, TaskRecordUpdateParams, TaskRecords};
use crate::runtime::Stored;
use crate::runtime::run::task_coupling::resumed_task_run_id;

pub(super) struct ReclaimTarget {
    restored: Option<TaskStatus>,
    blocking_run: Option<String>,
    reused_promotion: bool,
    restamp: Option<String>,
    owner: String,
}

/// Re-admit and re-claim the tasks this resume owns, so the resumed run
/// can reach its delivery tail.
///
/// Scope is deliberately narrow: only tasks currently stamped with a run id
/// from `plan.lineage`, further intersected with the run input's own
/// `task_ids` and recorded quota-hold delivery tasks when input names any,
/// and never a task still owned by a
/// *live* run in that lineage (an earlier resume that is still executing
/// keeps its claim). Per-task write failures are logged and skipped — one
/// task must not strand the rest of the bundle — and the downstream
/// admission/ownership checks still fail closed on anything this pass could
/// not repair.
///
/// Idempotent: a second call against already-reconciled tasks writes
/// nothing and returns an empty list.
pub(crate) fn reconcile_resume_task_ownership(
    rt: &Stored,
    plan: &ResumePlan,
    resumed_run_id: &str,
) -> Result<Vec<String>, OrbitError> {
    let scoped = plan.scoped_task_ids();
    let mut visited = BTreeSet::new();
    let mut reconciled = Vec::new();

    for lineage_run_id in &plan.lineage {
        if lineage_run_id != &plan.source.run_id
            && get_job_run_backend(rt, lineage_run_id)?.is_some_and(|run| !run.state.is_terminal())
        {
            tracing::info!(
                target: "orbit.core.job_run",
                run_id = resumed_run_id,
                owner_run_id = %lineage_run_id,
                "resume leaves tasks claimed by a still-live run in the same lineage alone",
            );
            continue;
        }
        let owned = task::list_run_tasks(rt, lineage_run_id)?;
        for task in owned {
            if !visited.insert(task.id.clone()) {
                continue;
            }
            if scoped
                .as_ref()
                .is_some_and(|task_ids| !task_ids.contains(&task.id))
            {
                continue;
            }
            match reclaim_task_for_resumed_run(rt, &task.id, lineage_run_id, plan, resumed_run_id) {
                Ok(true) => reconciled.push(task.id),
                Ok(false) => {}
                Err(error) => {
                    let current_status = task::get_task(rt, &task.id)
                        .map(|current| current.status)
                        .unwrap_or(task.status);
                    if !current_status.accepts_delivery_handoff() {
                        tracing::warn!(
                            target: "orbit.core.job_run",
                            run_id = resumed_run_id,
                            source_run_id = %plan.source.run_id,
                            task_id = %task.id,
                            task_status = %current_status,
                            error = %error,
                            "resume refused because task could not be readmitted from a status \
                             delivery steps refuse",
                        );
                        return Err(unreconcilable_readmission_error(
                            &plan.source.run_id,
                            &task.id,
                            current_status,
                            &error,
                            false,
                        ));
                    }
                    tracing::warn!(
                        target: "orbit.core.job_run",
                        run_id = resumed_run_id,
                        source_run_id = %plan.source.run_id,
                        task_id = %task.id,
                        task_status = %current_status,
                        error = %error,
                        "resume could not reconcile task ownership; task is already in a status \
                         delivery steps accept, so downstream admission and handoff checks stay \
                         authoritative",
                    );
                }
            }
        }
    }

    Ok(reconciled)
}

fn reclaim_status_event(restored: Option<TaskStatus>) -> &'static str {
    if restored == Some(TaskStatus::Review) {
        "resume_review_restored"
    } else {
        "resume_readmitted"
    }
}

pub(super) fn reclaim_target_for_task(
    plan: &ResumePlan,
    task: &Task,
    history: &[TaskHistoryEntry],
    expected_owner: &str,
    resumed_run_id: Option<&str>,
) -> Option<ReclaimTarget> {
    // Only a completion repair readmits a task its lineage's final recovery
    // requeued to `backlog`.
    let shelved = task.status == TaskStatus::Blocked
        || (plan.completion_repair && task.status == TaskStatus::Backlog);
    if task.job_run_id.as_deref() != Some(expected_owner)
        || !(shelved || matches!(task.status, TaskStatus::InProgress | TaskStatus::Review))
    {
        return None;
    }
    let block = history.iter().rev().find(|entry| entry.to_status.is_some());
    let blocking_run = block.and_then(|entry| {
        if task.status == TaskStatus::Backlog {
            requeuing_run_id(entry)
        } else {
            blocking_run_id(entry)
        }
    });
    // A manual block or requeue is a decision, not a failed-run admission to
    // undo.
    if shelved && !blocking_run.is_some_and(|run| plan.lineage.contains(run)) {
        return None;
    }
    // A completion repair reruns completion on a prefix that promoted the
    // task, whatever stage the shelving found it in.
    let checkpoint = plan.review_checkpoints.get(&task.id).filter(|output| {
        plan.ancestors.contains(expected_owner)
            && plan
                .checkpoint_batch_id
                .as_ref()
                .is_some_and(|batch| plan.ancestors.contains(batch))
            && blocking_run.is_some_and(|run| plan.ancestors.contains(run))
            && (plan.completion_repair
                || block.is_some_and(|entry| entry.from_status == Some(TaskStatus::Review)))
            && (output.get("no_diff_expected").and_then(Value::as_bool) == Some(true)
                || output
                    .get("pr_number")
                    .and_then(Value::as_str)
                    .is_some_and(|number| task.github_pr_number() == Some(number)))
    });
    let restored = shelved.then_some(if checkpoint.is_some() {
        TaskStatus::Review
    } else {
        TaskStatus::InProgress
    });
    let restamp = plan
        .checkpoint_batch_id
        .as_ref()
        .filter(|batch| task.job_run_id.as_ref() != Some(batch))
        .cloned();
    let owner = plan
        .checkpoint_batch_id
        .as_deref()
        .unwrap_or(expected_owner)
        .to_string();
    // The batch binding is needed by handoff checks; the history entry couples
    // cleanup to this attempt without changing that binding.
    let recouple = task.status == TaskStatus::InProgress
        && resumed_run_id
            .is_some_and(|resumed| resumed_task_run_id(history, &owner) != Some(resumed));
    if restored.is_none() && restamp.is_none() && !recouple {
        return None;
    }
    Some(ReclaimTarget {
        restored,
        blocking_run: blocking_run.map(ToOwned::to_owned),
        reused_promotion: checkpoint.is_some(),
        restamp,
        owner,
    })
}

pub(super) fn preflight_readmission(
    rt: &Stored,
    id: &str,
    target: &ReclaimTarget,
) -> Result<(), OrbitError> {
    rt.ensure_coordination_task_write_permitted()?;
    task::ensure_task_not_closing(rt, id)?;
    if target.restored == Some(TaskStatus::InProgress) {
        rt.stores()
            .task_history()
            .check_ordinary_work_start_footprint(
                id,
                Some(TaskStatus::InProgress),
                Some(reclaim_status_event(target.restored)),
                None,
            )?;
    }
    Ok(())
}

pub(super) fn unreconcilable_readmission_error(
    source_run_id: &str,
    task_id: &str,
    status: TaskStatus,
    error: &OrbitError,
    pre_insert: bool,
) -> OrbitError {
    let detail = match error {
        OrbitError::InvalidInput(message) | OrbitError::ClaimRefused { message, .. } => {
            message.clone()
        }
        other => other.to_string(),
    };
    let outcome = if pre_insert {
        "Nothing was changed."
    } else {
        "No step was started."
    };
    let clearance = if error.claim_refusal() == Some(ClaimRefusalKind::FootprintOverlap) {
        format!(
            "Wait for the holding run to finish (or recover its execution claim), then retry \
             `orbit job resume {source_run_id}`."
        )
    } else {
        format!(
            "Resolve what prevented readmission, then retry `orbit job resume {source_run_id}`."
        )
    };
    OrbitError::JobValidation(format!(
        "job run '{source_run_id}' cannot be resumed: task '{task_id}' is '{status}' \
         (which delivery steps refuse) and could not be readmitted: {detail}. {outcome} \
         {clearance}"
    ))
}

/// Recheck ownership, withdrawal and stage evidence under the task lock.
/// History is append-only; restoration grants no completion authority.
fn reclaim_task_for_resumed_run(
    rt: &Stored,
    id: &str,
    expected_owner: &str,
    plan: &ResumePlan,
    resumed_run_id: &str,
) -> Result<bool, OrbitError> {
    rt.ensure_coordination_task_write_permitted()?;
    let mut changed = false;
    rt.stores().tasks().with_task_write_lock(id, &mut || {
        task::ensure_task_not_closing(rt, id)?;
        let task = task::get_task(rt, id)?;
        let history = task::get_task_history(rt, id)?;
        let Some(target) =
            reclaim_target_for_task(plan, &task, &history, expected_owner, Some(resumed_run_id))
        else {
            return Ok(());
        };
        let stage = target.restored.unwrap_or(task.status);
        let note = format!(
            "resume lineage reconciliation: run '{resumed_run_id}' resumes '{}'; stage={stage}; blocking_run={}; reused_promotion={}; owner_run_id={}{}",
            plan.source.run_id,
            target.blocking_run.as_deref().unwrap_or("-"),
            target.reused_promotion,
            target.owner,
            if plan.completion_repair {
                "; out_of_run_auto_fix=true"
            } else {
                ""
            },
        );
        rt.base().with_mutation(|| {
            let updated = rt.stores().task_records().update(
                id,
                TaskRecordUpdateParams {
                    actor: SYSTEM_ACTOR_LABEL.to_string(),
                    status: target.restored,
                    job_run_id: target.restamp.clone().map(Some),
                    status_event: Some(reclaim_status_event(target.restored).to_string()),
                    status_note: Some(note.clone()),
                    status_decision: Some(TaskDecision::ResumeCoupling {
                        owner_run_id: target.owner.clone(),
                        resumed_run_id: resumed_run_id.to_string(),
                    }),
                    expected_status: Some(vec![task.status]),
                    ..Default::default()
                },
            )?;
            let event = if target.restored == Some(TaskStatus::InProgress) {
                OrbitEvent::TaskStarted {
                    id: id.to_string(),
                    started_by: SYSTEM_ACTOR_LABEL.to_string(),
                    approved_from_proposed: false,
                }
            } else {
                OrbitEvent::TaskUpdated { id: id.to_string() }
            };
            Ok((updated, event))
        })?;
        changed = true;
        Ok(())
    })?;
    Ok(changed)
}

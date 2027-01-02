//! Hold stale repilots that finish apply without certifying unchanged meaning.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_engine::DispatchError;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{
    ProviderFailureClass, SOURCE_INSPECTION_FETCH_TIMEOUT_ERROR_CODE,
    is_inspection_crew_unavailable,
};
use serde_json::Value;
use std::collections::BTreeMap;

use super::admission::{PreparedTaskSnapshot, PromotionAuthority};
use super::input::{PartitionResult, Record};
use super::{ApplyContext, settled};
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::pilot;
use crate::app::task::pilot::feasibility::feasibility_rules_current;
use crate::app::task::pilot::get_task_pilot_comments;
use crate::app::task::pilot::persist::{superseded_with_current, with_task_locks};
use crate::app::task::pilot::pilot_receipts;
use crate::app::task::pilot::reuse::pilot_requirements_stale;
use crate::app::task::pilot::unresolved_pilot_run_id;
use crate::app::task::{SYSTEM_ACTOR_LABEL, TaskRecordUpdateParams, TaskRecords, TaskRunReadPort};

/// Record both proposed and backlog failures here: standalone scheduled runs
/// have no drain to record unresolved children after they finish. A later
/// successful repair applies a newer receipt and releases this hold.
pub(super) fn record_failed_repilots(
    context: &ApplyContext<'_>,
    snapshots: &BTreeMap<String, PreparedTaskSnapshot>,
    decisions: &[Value],
    results: &[Record<PartitionResult>],
) -> Result<(), DispatchError> {
    let Some(run_id) = context.run_id else {
        return Ok(());
    };
    let runtime = context.runtime;
    let record = || -> Result<(), OrbitError> {
        let run = TaskJob(runtime).stored_job_run(run_id)?;
        let independent_failure = run.is_some_and(|run| {
            run.steps.iter().any(|step| {
                ProviderFailureClass::of(step.error_code.as_deref(), step.error_message.as_deref())
                    .is_some()
                    || is_inspection_crew_unavailable(
                        step.error_code.as_deref(),
                        step.error_message.as_deref(),
                    )
                    || step.error_code.as_deref()
                        == Some(SOURCE_INSPECTION_FETCH_TIMEOUT_ERROR_CODE)
            })
        });
        for (position, decision) in decisions.iter().enumerate() {
            // An outage with no assessment says nothing about the task. A
            // concrete task result still owns its refusal even when another
            // partition of this run encountered an independent failure.
            let has_assessments = results
                .get(position)
                .and_then(|result| result.fields.tasks.get())
                .is_some_and(|tasks| !tasks.is_empty());
            if independent_failure && !has_assessments {
                continue;
            }
            for outcome in decision["task_outcomes"].as_array().into_iter().flatten() {
                if settled(outcome) {
                    continue;
                }
                let Some(task_id) = outcome["task_id"].as_str() else {
                    continue;
                };
                let Some(snapshot) = snapshots.get(task_id) else {
                    continue;
                };
                if context.source_superseded.contains_key(task_id) {
                    continue;
                }
                let mut entered = false;
                let recorded = with_task_locks(
                    runtime.stored(),
                    task_id,
                    &[task_id.to_string()],
                    0,
                    &mut || {
                        entered = true;
                        let current = task::get_task(runtime.stored(), task_id)?;
                        if !matches!(
                            current.status,
                            TaskStatus::Proposed | TaskStatus::Backlog | TaskStatus::Review
                        ) || (current.status == TaskStatus::Review
                            && snapshot.status != TaskStatus::Review)
                        {
                            return Ok(());
                        }
                        let history = task::get_task_history(runtime.stored(), task_id)?;
                        if superseded_with_current(
                            runtime,
                            &current,
                            &history,
                            snapshot,
                            context.policy,
                            matches!(context.authority, PromotionAuthority::CiSweep(..)),
                        )?
                        .is_some()
                        {
                            return Ok(());
                        }
                        // Never overwrite a newer apply, or duplicate a replay of
                        // this run's unresolved settlement.
                        if history
                            .iter()
                            .skip(snapshot.history_len.unwrap_or(0))
                            .any(|entry| {
                                entry.event == "task_pilot_applied"
                                    || unresolved_pilot_run_id(entry)
                                        .is_some_and(|recorded| recorded == run_id)
                            })
                        {
                            return Ok(());
                        }
                        let comments = get_task_pilot_comments(runtime.stored(), task_id)?;
                        let Some((_, receipt)) = pilot_receipts(&comments).next() else {
                            return Ok(());
                        };
                        let Ok(audit) = serde_json::from_str::<Value>(receipt.body) else {
                            return Ok(());
                        };
                        if feasibility_rules_current(&audit)
                            && !pilot_requirements_stale(
                                &current,
                                &audit,
                                receipt.operation_id,
                                &|| Ok(history.clone()),
                            )?
                        {
                            return Ok(());
                        }
                        runtime.stored().stores().task_records().update(
                            task_id,
                            TaskRecordUpdateParams {
                                actor: SYSTEM_ACTOR_LABEL.to_string(),
                                append_history: vec![pilot::unresolved_pilot_entry(
                                    run_id,
                                    Utc::now(),
                                )],
                                expected_status: Some(if snapshot.status == TaskStatus::Review {
                                    vec![TaskStatus::Review]
                                } else {
                                    vec![TaskStatus::Proposed, TaskStatus::Backlog]
                                }),
                                ..Default::default()
                            },
                        )?;
                        Ok(())
                    },
                );
                if let Err(error) = recorded {
                    // A protecting execution claim refuses the write lock
                    // before the closure runs, whatever the task's status. Its
                    // holder owns the task, so no hold is recorded. Re-read
                    // durable ownership instead of matching error prose.
                    let claimed = !entered
                        && task::inspect_task_execution_claims(runtime.stored(), task_id)?
                            .iter()
                            .any(|inspection| inspection.claim.phase.protects_footprint());
                    if !claimed {
                        return Err(error);
                    }
                }
            }
        }
        Ok(())
    };
    record().map_err(|error| {
        DispatchError::action_failed(
            context.action,
            format!("record unresolved task-pilot results: {error}"),
        )
    })
}

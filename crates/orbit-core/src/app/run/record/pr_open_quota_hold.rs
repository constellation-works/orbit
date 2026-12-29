//! The task comment of a run held because the local GitHub quota guard refused
//! `pr_open`'s pull request lookup.
//!
//! It tells the reader to resume the run, which is true only of a run that
//! ended `held`. Finalization therefore writes it after winning that
//! transition, never the executor that raised the hold: a cancel can still
//! settle the run in between.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::TaskComment;
use orbit_types::workflow::github_quota_reset_text;

use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::runtime::Run;

/// Tell each task of the held delivery that `run_id` is held until
/// `reset_epoch_seconds` and how to resume it. Once per run and task, and best
/// effort: the run's step records the same guidance, and its outcome stands
/// either way.
pub(crate) fn record_pr_open_quota_hold(
    rt: &Run,
    run_id: &str,
    delivery_task_ids: &[String],
    reset_epoch_seconds: u64,
) {
    let message = format!(
        "Pull request handoff is held because the pull request could not be read; \
         `graphql` reads may resume at {}; the clock resumes this run automatically after the \
         reset, or run `orbit job resume {run_id}`.",
        github_quota_reset_text(reset_epoch_seconds)
    );
    for task_id in delivery_task_ids {
        if let Err(error) = append_comment(rt, run_id, task_id, &message) {
            tracing::warn!(
                target: "orbit.core.job_run",
                run_id,
                task_id,
                %error,
                "pr_open quota hold comment not recorded",
            );
        }
    }
}

fn append_comment(rt: &Run, run_id: &str, task_id: &str, message: &str) -> Result<(), OrbitError> {
    // The run is terminal, so a host bound to it would refuse the write. The
    // comment still names the run as its author.
    let mut provenance = task::current_task_write_provenance().unwrap_or_default();
    provenance.actor = Some(Box::new(rt.host().automated_record_actor(Some(run_id))));
    task::with_task_write_provenance(provenance, || {
        RunLifecycle::apply_task_automation_update(
            &rt.engine_host(),
            task_id,
            TaskAutomationUpdate {
                append_comments: vec![TaskComment {
                    actor: None,
                    at: Utc::now(),
                    by: "system".to_string(),
                    message: message.to_string(),
                    // The task store keeps one comment per operation ID.
                    operation_id: Some(format!("pr-open-quota-hold:{run_id}")),
                }],
                ..TaskAutomationUpdate::default()
            },
        )
    })
}

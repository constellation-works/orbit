//! The task comment of a run held because `pr_open` hit GitHub API quota
//! with a known reset.
//!
//! It tells the reader how the run continues, which is true only of a run that
//! ended `held`. Finalization therefore writes it after winning that
//! transition, never the executor that raised the hold: a cancel can still
//! settle the run in between.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::TaskComment;
use orbit_types::workflow::{github_quota_reset_text, pr_open_quota_source_repair_guidance};

use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::runtime::Run;

/// What continues a run held on `pr_open` quota.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrOpenQuotaRecovery {
    /// The typed hold is stored, so the clock resumes the run.
    Clock,
    /// No typed hold is stored: only an operator resumes the run.
    Operator,
    /// An explicit source repair, which nothing resumes.
    SourceRepair,
}

/// Tell each task of the held delivery that `run_id` is held until
/// `reset_epoch_seconds` and what continues it. Once per run and task, and best
/// effort: the run's step records the same guidance, and its outcome stands
/// either way.
pub(crate) fn record_pr_open_quota_hold(
    rt: &Run,
    run_id: &str,
    delivery_task_ids: &[String],
    reset_epoch_seconds: u64,
    recovery: PrOpenQuotaRecovery,
) {
    let recovery = match recovery {
        PrOpenQuotaRecovery::Clock => format!(
            "the clock resumes this run automatically after the reset, or run \
             `orbit job resume {run_id}`"
        ),
        PrOpenQuotaRecovery::Operator => format!(
            "the clock does not resume this run, because its hold could not be stored; after \
             the reset, run `orbit job resume {run_id}`"
        ),
        PrOpenQuotaRecovery::SourceRepair => pr_open_quota_source_repair_guidance(run_id),
    };
    let message = format!(
        "Pull request handoff is held on GitHub API quota; quota resets at {}; {recovery}.",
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

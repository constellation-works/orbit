//! Keep the repair of a review a run was stopped inside [ORB-15314].
//!
//! Cancelling a run, or reconciling one whose worker died, while a review
//! gate's reviewer is working would leave the reviewer's uncommitted edits
//! in a worktree no later run reads. Before the run is finalized, and so
//! before a claimed leaf's settlement is computed, the host that stopped it
//! commits those edits as a marked partial-repair commit on the candidate
//! head, keeps it under a ref beside the candidate's, and records what it kept
//! in the run's pipeline state. A cancel also pushes that ref to `origin`;
//! reconciliation, which also runs when a workspace opens, keeps it local. The
//! settlement hands the record to the owner, which adds the attempt's
//! findings, and the task's next claim resumes from the repair. An owner
//! run's task gets a comment naming the ref.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_engine::review_gate::{
    INTERRUPTED_REVIEW_KEY, carry_interrupted_review, preserve_interrupted_review, review_in_flight,
};
use orbit_store::contract::{AuditEffect, AuditEffectReceipt};
use orbit_types::task::TaskComment;
use orbit_types::workflow::{self, JobRun};
use serde_json::{Value, json};
use std::path::Path;

use super::projection::job_run_task_ids;
use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::runtime::Run;

/// Keep the uncommitted repair of the review `run` stopped inside, if
/// any; `carry` also pushes it to `origin`. Best effort: a run is
/// stopped whether or not its repair could be kept.
pub(super) fn keep_interrupted_review(rt: &Run, run: &JobRun, carry: bool) {
    if let Err(error) = try_keep_interrupted_review(rt, run, carry) {
        tracing::warn!(
            target: "orbit.core.job_run",
            run_id = %run.run_id,
            %error,
            "the stopped review's repair could not be kept"
        );
    }
}

fn try_keep_interrupted_review(rt: &Run, run: &JobRun, carry: bool) -> Result<(), OrbitError> {
    let Some(state) = super::action::read_run_state(rt.stored(), &run.run_id)? else {
        return Ok(());
    };
    let Some(review) = review_in_flight(&state.pipeline) else {
        return Ok(());
    };
    // A checkpoint resume or a later review attempt can carry an older
    // stop's record. Only this run's current review has already been kept.
    if state
        .pipeline
        .get(INTERRUPTED_REVIEW_KEY)
        .is_some_and(|kept| {
            kept["run_id"].as_str() == Some(run.run_id.as_str())
                && kept["step_id"].as_str() == Some(review.step_id.as_str())
                && kept["attempt_id"].as_str() == Some(review.attempt_id.as_str())
        })
    {
        return Ok(());
    }
    let task_ids = job_run_task_ids(run);
    let [task_id] = task_ids.as_slice() else {
        return Ok(());
    };
    let Some(workspace) = state
        .pipeline
        .pointer("/worktree/workspace_path")
        .and_then(Value::as_str)
        .map(Path::new)
        .filter(|path| path.is_dir())
    else {
        return Ok(());
    };
    let mut record = json!({
        "run_id": run.run_id,
        "step_id": review.step_id,
        "attempt_id": review.attempt_id,
        "repair_ref": null,
        "repair_commit": null,
        "carried": false,
    });
    // The commit type is the task's own; an unreadable task counts as a chore.
    let commit_type = task::get_task(rt.stored(), task_id)
        .map(|task| workflow::CommitType::for_task_type(task.task_type))
        .unwrap_or(workflow::CommitType::Chore);
    match preserve_interrupted_review(
        rt.base().env(),
        workspace,
        task_id,
        commit_type,
        &run.run_id,
        &review,
        &rt.base().pr_config().conventions.commit_emails,
    ) {
        Ok(kept) => {
            if let Some(commit) = &kept.commit {
                record["repair_ref"] = json!(kept.repair_ref);
                record["repair_commit"] = json!(commit);
                if carry {
                    // The push is an effect of the call cancelling, recorded
                    // before it is attempted; git's success is its receipt.
                    let pushed = rt.stored().stores().host_store().run_audit_effect(
                        AuditEffect::BranchPush,
                        &format!("{} at {commit} to origin", kept.repair_ref),
                        || carry_interrupted_review(&rt.engine_host(), workspace, &kept),
                        |pushed| match pushed {
                            Ok(()) => AuditEffectReceipt::Made(format!("pushed {commit}")),
                            Err(_) => AuditEffectReceipt::Unknown,
                        },
                    );
                    match pushed {
                        Ok(Ok(())) => record["carried"] = json!(true),
                        Ok(Err(why)) => record["carry_failure"] = json!(why),
                        Err(error) => record["carry_failure"] = json!(error.to_string()),
                    }
                }
            }
        }
        Err(error) => record["failure"] = json!(error.to_string()),
    }
    rt.stored()
        .stores()
        .jobs()
        .update_run_state(&run.run_id, &mut |_, state| {
            if let Some(pipeline) = state.pipeline.as_object_mut() {
                pipeline.insert(INTERRUPTED_REVIEW_KEY.to_string(), record.clone());
            }
            Ok(())
        })?;
    // A claimed leaf's task lives on the owner: its record reaches it
    // through the settlement, not a comment here.
    if !workflow::is_claimed_delivery_leaf_job(&run.job_id)
        && let Some(commit) = record["repair_commit"].as_str()
    {
        let at = if record["carried"] == json!(true) {
            "here and on origin"
        } else {
            "in this repository only"
        };
        RunLifecycle::apply_task_automation_update(
            &rt.engine_host(),
            task_id,
            TaskAutomationUpdate {
                append_comments: vec![TaskComment {
                    actor: None,
                    at: Utc::now(),
                    by: "system".to_string(),
                    message: format!(
                        "Run {} was stopped during review step `{}` (attempt `{}`). The \
                             reviewer's uncommitted repair is kept as commit `{commit}` at `{}`, \
                             {at}; its parent is the reviewed candidate. The attempt's report \
                             stays on this task.",
                        run.run_id,
                        review.step_id,
                        review.attempt_id,
                        record["repair_ref"].as_str().unwrap_or_default(),
                    ),
                    operation_id: None,
                }],
                ..TaskAutomationUpdate::default()
            },
        )?;
    }
    Ok(())
}

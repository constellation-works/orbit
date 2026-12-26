//! The drain step that adopts interrupted delivery leaves' open pull
//! requests before it admits new work, resumes a merge the local GitHub quota
//! held once its reset passed, and, in an `--auto-fix` drain, hands a
//! conflicting or red Orbit pull request whose task has no live run back to
//! its delivery for a repair. What qualifies is
//! `app::run::resume::orphan_adoption`'s, `app::run::recover_merge_quota_holds`'s and
//! `app::run::repair_out_of_run_pull_requests`'s decision; this step only
//! supplies the drain's authority and its free leaf slots. Only a malformed step input
//! or a non-contention checkpoint failure fails it; candidate store or forge
//! errors are reported in the completed pass instead. A busy checkpoint is
//! retried on the next iteration, without replaying an adoption's effects.

use chrono::Utc;
use orbit_engine::DispatchError;
use orbit_types::workflow::{RunCompletion, run_completion};
use serde_json::{Value, json};

use super::classify::templated_u64;
use super::drains::{
    DEFAULT_MAX_ACTIVE_LEAF_RUNS, drain_run_id, live_admissions_stop, live_worker_limit,
};
use crate::app::run;
use crate::app::run::AdoptionAuthority;
use crate::app::run::DrainResume::MergeQuota;
use crate::app::run::{
    recover_merge_quota_holds, repair_out_of_run_pull_requests, submit_drain_resume,
};
use crate::runtime::Run;

pub(crate) fn adopt_orphaned_deliveries(
    runtime: &Run,
    action: &str,
    input: &Value,
) -> Result<Value, DispatchError> {
    let mut output = adoption_pass(runtime, action, input)?;
    if let Some(run_id) = drain_run_id(input)
        && !runtime.stored().is_write_free()
    {
        output["observed_at"] = json!(Utc::now());
        // This is a loop-body step: the enclosing loop may not checkpoint
        // until the drain ends. Save this pass now for run show and readiness,
        // using the transactional update that preserves operator controls.
        if let Err(error) =
            runtime
                .stored()
                .stores()
                .jobs()
                .update_run_state(run_id, &mut |_, state| {
                    state.record_pipeline_output("adopt_orphans", output.clone());
                    Ok(())
                })
        {
            if !error.is_lock_busy() {
                return Err(DispatchError::JobExecution(format!(
                    "persist step diagnostics (run {run_id}, step `adopt_orphans`): {error}"
                )));
            }
            tracing::warn!(target: "orbit.core.drain", run_id, %error,
                "adoption checkpoint deferred on a busy store; the next iteration retries");
            output["checkpoint_deferred"] =
                json!({"code": orbit_common::LOCK_BUSY_ERROR_CODE, "reason": error.to_string()});
        }
    }
    Ok(output)
}

fn adoption_pass(runtime: &Run, action: &str, input: &Value) -> Result<Value, DispatchError> {
    let Some(drain_run_id) = drain_run_id(input) else {
        return Ok(json!({ "adopted": [], "skipped": [] }));
    };
    // A stopped drain or a host about to shut down starts nothing, as for
    // admission.
    if live_admissions_stop(runtime.stored(), input).is_some()
        || runtime.host().host_shutdown_admission_hold().is_some()
    {
        return Ok(json!({ "adopted": [], "skipped": [] }));
    }
    let submitted = templated_u64(
        action,
        input,
        "max_active_leaf_runs",
        DEFAULT_MAX_ACTIVE_LEAF_RUNS,
    )?;
    let ceiling = live_worker_limit(runtime.stored(), input)
        .map_or(submitted, |limit| u64::from(limit.max_active_leaf_runs));
    // Adoption is a side step of the pass: an unreadable store skips it for
    // this pass rather than ending the drain.
    let occupied = match runtime
        .stored()
        .stores()
        .jobs()
        .drain_leaf_occupancy_for_run(drain_run_id)
    {
        Ok(occupancy) => occupancy.occupied,
        Err(error) => {
            tracing::warn!(
                target: "orbit.core.drain",
                error = %error,
                "could not read leaf occupancy; this pass adopts nothing",
            );
            return Ok(json!({
                "adopted": [],
                "skipped": [],
                "pass_error": format!("read shared leaf occupancy: {error}"),
            }));
        }
    };
    let authority = AdoptionAuthority {
        drain_run_id,
        completion_done: run_completion(input) == Some(RunCompletion::Done),
        auto_fix: templated_bool(input.get("auto_fix")),
        budget: usize::try_from(ceiling)
            .unwrap_or(usize::MAX)
            .saturating_sub(occupied),
    };
    let mut output = run::adopt_orphaned_deliveries(runtime, &authority, Utc::now());
    // Adoption came first: its leaves hold slots the recoveries and repairs
    // may not. Without `auto_fix` the repair reports why it started nothing.
    let started =
        |pass: &Value, key: &str| pass.get(key).and_then(Value::as_array).map_or(0, Vec::len);
    let adopted = started(&output, "adopted");
    let quota = recover_merge_quota_holds(
        runtime.host(),
        &authority,
        authority.budget.saturating_sub(adopted),
        &mut |run_id, recovery| {
            submit_drain_resume(runtime, run_id, MergeQuota(recovery), Some(drain_run_id))
        },
    );
    let recovered = started(&quota, "started");
    let repairs = repair_out_of_run_pull_requests(
        runtime,
        &authority,
        authority.budget.saturating_sub(adopted + recovered),
    );
    if let Some(object) = output.as_object_mut() {
        object.insert("merge_quota".into(), quota);
        object.insert("auto_fix".into(), repairs);
    }
    Ok(output)
}

/// A templated flag: the template engine may hand a boolean over as text.
fn templated_bool(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => text.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

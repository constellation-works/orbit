//! Every pull request merge Orbit requests leaves an audit row naming its run
//! and step [ORB-26389].
//!
//! A delivery pull request merged by the owner sweep left no audit row, so
//! nothing said which process merged it or on whose authority. Each merge
//! site now goes through here: the owner sweep's automatic landing, the
//! `orbit.workflow.land` call, an operator's handoff landing decision and the
//! engine's private `pr.merge` operation (completion, batch merge and the
//! owner's handoff landing job).
//!
//! A merge writes two rows under the `pr_merge` command: `requested` before
//! the forge is asked, and `merged`, `auto_merge_enabled`, `refused`,
//! `ambiguous` or `failed` after. The
//! `requested` row is written first and fails closed: when it cannot be
//! written the merge is not requested, so no merge goes unaudited. The
//! outcome row is best effort, because the merge has already happened or not
//! by then, and failing the caller would misreport it.

use orbit_common::OrbitError;
use orbit_engine::RunLifecycle;
use orbit_types::task::Task;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::MergeMessage;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

use crate::app::task::{self, EngineHostPort};
use crate::runtime::audit::system::{
    AuditRunAttribution, SystemAuditEvent, record_system_audit_event,
};
use crate::runtime::task_pr_forge::{PullRequestMergeOutcome, TaskPrForge};
use crate::runtime::{Run, Stored};

/// The audit command every Orbit-initiated pull request merge records.
const PR_MERGE_AUDIT_COMMAND: &str = "pr_merge";

/// Who asked for a merge: the run whose authority it acts on and the step
/// (or owner pass) that requested it.
pub(crate) struct PullRequestMergeAttribution<'a> {
    /// The run the merge is attributed to; `None` falls back to the executing
    /// activity's `ORBIT_RUN_ID`, when there is one.
    pub(crate) run_id: Option<&'a str>,
    /// The step or owner pass that requested the merge.
    pub(crate) step: &'a str,
    /// The task the merge delivers, when one is known.
    pub(crate) task_id: Option<&'a str>,
}

/// The merge to ask the forge for.
pub(crate) struct PullRequestMerge<'a> {
    pub(crate) number: u64,
    /// The head the merge is pinned to.
    pub(crate) head_sha: &'a str,
    pub(crate) message: &'a MergeMessage,
}

#[derive(Clone, Copy)]
enum PrivateMergeAuditMode {
    Synchronous,
    Auto,
}

/// Why this host cannot read the tasks of delivery run `run_id`, which `task`
/// was delivered by: it has no record here, or it is another host's. No hold
/// release lets Orbit merge such a delivery. `None` when the run is here.
pub(super) fn delivery_run_out_of_reach(
    rt: &Run,
    task: &Task,
    run_id: &str,
) -> Result<Option<&'static str>, OrbitError> {
    // A run ID is unique on one machine only, so a local run with the ID of
    // the run this task is bound to elsewhere says nothing about it.
    if task.job_run_id.as_deref() == Some(run_id) && !rt.stored().task_run_is_local(task) {
        return Ok(Some("the run belongs to another host"));
    }
    let run = rt.engine_host().get_job_run(run_id)?;
    Ok(run
        .is_none()
        .then_some("the run has no record on this host"))
}

/// Clear the merge of the delivery that `id` belongs to: no task that delivery
/// run `run_id` carries, and no other task bound to the run `id` is bound to,
/// may carry a hold.
pub(crate) fn clear_delivery_merge(
    rt: &Run,
    id: &str,
    run_id: Option<&str>,
) -> Result<orbit_engine::MergeClearance, OrbitError> {
    let unread = |error: OrbitError| orbit_engine::unread_task_refusal(id, &error);
    let named = task::get_task(rt.stored(), id).map_err(unread)?;
    let mut delivered = BTreeSet::from([named.id.clone()]);
    if let Some(run_id) = run_id {
        let out_of_reach = delivery_run_out_of_reach(rt, &named, run_id)
            .map_err(|error| orbit_engine::unread_delivery_refusal(run_id, &error.to_string()))?;
        if let Some(cause) = out_of_reach {
            return Err(orbit_engine::unread_delivery_refusal(run_id, cause));
        }
        delivered.extend(orbit_engine::delivery_task_ids(&rt.engine_host(), run_id)?);
    }
    if let Some(bound_run) = named.job_run_id.as_deref() {
        // Only tasks bound on the same machine share the run.
        let bound =
            task::list_tasks_filtered(rt.stored(), None, None, None, Some(bound_run), None, None)
                .map_err(unread)?;
        delivered.extend(
            bound
                .into_iter()
                .filter(|other| other.job_run_machine == named.job_run_machine)
                .map(|other| other.id),
        );
    }
    orbit_engine::clear_merge(
        &rt.engine_host(),
        &delivered.into_iter().collect::<Vec<_>>(),
    )
}

/// Send `merge` through `forge`, auditing the request and its outcome. The
/// caller shows the clearance the merge needs.
pub(crate) fn audited_forge_merge(
    runtime: &Stored,
    forge: &dyn TaskPrForge,
    repo_root: &Path,
    merge: &PullRequestMerge<'_>,
    _clearance: orbit_engine::MergeClearance,
    attribution: &PullRequestMergeAttribution<'_>,
) -> Result<PullRequestMergeOutcome, OrbitError> {
    let PullRequestMerge {
        number,
        head_sha,
        message,
    } = *merge;
    let pull_request = number.to_string();
    let request = json!({"pull_request": number, "head_sha": head_sha});
    if let Err(error) = record_merge_audit(
        runtime,
        attribution,
        &pull_request,
        "requested",
        AuditEventStatus::Success,
        None,
        request.clone(),
    ) {
        return Ok(PullRequestMergeOutcome::NotSent {
            reason: error.to_string(),
        });
    }
    let outcome = forge.merge_pull_request(repo_root, number, head_sha, message);
    let (phase, status, detail, error_message) = match &outcome {
        Ok(PullRequestMergeOutcome::Merged { merge_commit }) => (
            "merged",
            AuditEventStatus::Success,
            json!({"merge_commit": merge_commit}),
            None,
        ),
        Ok(PullRequestMergeOutcome::NotSent { reason }) => (
            "failed",
            AuditEventStatus::Failure,
            json!({"reason": reason, "merge_not_sent": true}),
            Some(reason.clone()),
        ),
        Ok(PullRequestMergeOutcome::BaseModified { reason })
        | Ok(PullRequestMergeOutcome::Refused { reason }) => (
            "refused",
            AuditEventStatus::Denied,
            json!({"reason": reason}),
            Some(reason.clone()),
        ),
        Err(error) => (
            "failed",
            AuditEventStatus::Failure,
            json!({"error": error.to_string()}),
            Some(error.to_string()),
        ),
    };
    record_merge_outcome(
        runtime,
        attribution,
        &pull_request,
        phase,
        status,
        error_message.as_deref(),
        merged_fields(request, detail),
    );
    outcome
}

/// Run the engine's private `pr.merge` operation, auditing the request and its
/// outcome. The engine names its run and step in
/// [`orbit_engine::PR_MERGE_ATTRIBUTION_FIELD`].
pub(crate) fn audited_private_vcs_merge(
    runtime: &Stored,
    transport: &dyn orbit_engine::VcsEnvironment,
    input: &Value,
) -> Result<Value, OrbitError> {
    let named = |field: &str| {
        input
            .get(orbit_engine::PR_MERGE_ATTRIBUTION_FIELD)
            .and_then(|attribution| attribution.get(field))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let attribution = PullRequestMergeAttribution {
        run_id: named("run_id"),
        step: named("step_id").unwrap_or("unnamed_step"),
        task_id: named("task_id"),
    };
    let pull_request = match input.get("pr") {
        Some(Value::String(selector)) => selector.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    };
    let request = json!({
        "pull_request": pull_request,
        "head_sha": input.get("reviewed_head_sha"),
        "strategy": input.get("strategy"),
        "auto": input.get("auto"),
    });
    record_merge_audit(
        runtime,
        &attribution,
        &pull_request,
        "requested",
        AuditEventStatus::Success,
        None,
        request.clone(),
    )?;
    let outcome = orbit_engine::run_private_vcs_operation(
        transport,
        orbit_engine::PRIVATE_VCS_PR_MERGE,
        input,
    );
    let (phase, status, detail, error_message) = match &outcome {
        Ok(response) => {
            let mode = if input.get("auto").and_then(Value::as_bool) == Some(true) {
                PrivateMergeAuditMode::Auto
            } else {
                PrivateMergeAuditMode::Synchronous
            };
            classify_private_vcs_merge_response(response, mode)
        }
        Err(error) => (
            "failed",
            AuditEventStatus::Failure,
            json!({"error": error.to_string()}),
            Some(error.to_string()),
        ),
    };
    record_merge_outcome(
        runtime,
        &attribution,
        &pull_request,
        phase,
        status,
        error_message.as_deref(),
        merged_fields(request, detail),
    );
    outcome
}

fn classify_private_vcs_merge_response(
    response: &Value,
    mode: PrivateMergeAuditMode,
) -> (&'static str, AuditEventStatus, Value, Option<String>) {
    let refused = |refusal: orbit_engine::ReviewedMergeRefusal| {
        // A synchronous refusal is an answer, not a merge.
        (
            "refused",
            AuditEventStatus::Denied,
            private_merge_audit_detail(None, Some(refusal), None, None),
            Some(refusal.as_str().to_owned()),
        )
    };
    match orbit_engine::ReviewedMergeOutcome::from_response(response) {
        orbit_engine::ReviewedMergeOutcome::NotSent { diagnostic } => (
            // Connection establishment failed before the merge was sent.
            "failed",
            AuditEventStatus::Failure,
            private_merge_audit_detail(None, None, None, Some(&diagnostic)),
            Some(diagnostic),
        ),
        orbit_engine::ReviewedMergeOutcome::Ambiguous { diagnostic } => (
            // The forge's reply was lost: the merge may or may not exist.
            "ambiguous",
            AuditEventStatus::Failure,
            private_merge_audit_detail(None, None, Some(&diagnostic), None),
            Some(diagnostic),
        ),
        orbit_engine::ReviewedMergeOutcome::BaseModified { .. } => {
            refused(orbit_engine::ReviewedMergeRefusal::BaseModified)
        }
        orbit_engine::ReviewedMergeOutcome::Throttled { .. } => {
            refused(orbit_engine::ReviewedMergeRefusal::Throttled)
        }
        orbit_engine::ReviewedMergeOutcome::InProgress { .. } => {
            refused(orbit_engine::ReviewedMergeRefusal::InProgress)
        }
        orbit_engine::ReviewedMergeOutcome::Conflict { .. } => {
            refused(orbit_engine::ReviewedMergeRefusal::Conflict)
        }
        orbit_engine::ReviewedMergeOutcome::Accepted { landed_commit } => {
            let phase = match mode {
                // The forge merges later, once its own checks pass.
                PrivateMergeAuditMode::Auto => "auto_merge_enabled",
                PrivateMergeAuditMode::Synchronous => "merged",
            };
            (
                phase,
                AuditEventStatus::Success,
                private_merge_audit_detail(landed_commit.as_deref(), None, None, None),
                None,
            )
        }
    }
}

fn private_merge_audit_detail(
    merge_commit: Option<&str>,
    refusal: Option<orbit_engine::ReviewedMergeRefusal>,
    ambiguous_merge: Option<&str>,
    merge_not_sent: Option<&str>,
) -> Value {
    json!({
        "merge_commit": merge_commit,
        "refusal": refusal,
        "ambiguous_merge": ambiguous_merge,
        "merge_not_sent": merge_not_sent,
    })
}

fn merged_fields(mut request: Value, detail: Value) -> Value {
    if let (Value::Object(request), Value::Object(detail)) = (&mut request, detail) {
        request.extend(detail);
    }
    request
}

fn record_merge_outcome(
    runtime: &Stored,
    attribution: &PullRequestMergeAttribution<'_>,
    pull_request: &str,
    phase: &str,
    status: AuditEventStatus,
    error_message: Option<&str>,
    detail: Value,
) {
    if let Err(error) = record_merge_audit(
        runtime,
        attribution,
        pull_request,
        phase,
        status,
        error_message,
        detail,
    ) {
        tracing::warn!(
            target: "orbit.core.external_merge",
            pull_request,
            phase,
            step = attribution.step,
            %error,
            "could not record the pull request merge outcome audit row"
        );
    }
}

fn record_merge_audit(
    runtime: &Stored,
    attribution: &PullRequestMergeAttribution<'_>,
    pull_request: &str,
    phase: &str,
    status: AuditEventStatus,
    error_message: Option<&str>,
    detail: Value,
) -> Result<(), OrbitError> {
    let mut payload = json!({
        "run_id": attribution.run_id,
        "step": attribution.step,
        "task_id": attribution.task_id,
    });
    if let (Value::Object(payload), Value::Object(detail)) = (&mut payload, detail) {
        payload.extend(detail);
    }
    let workspace_id = runtime.base().workspace_id().ok();
    record_system_audit_event(
        runtime,
        SystemAuditEvent {
            execution_id_prefix: "audit-pr-merge",
            command: PR_MERGE_AUDIT_COMMAND,
            subcommand: Some(phase),
            tool_name: None,
            target_type: "pull_request",
            target_id: Some(pull_request).filter(|number| !number.is_empty()),
            role: "system",
            status,
            arguments_json: payload.to_string(),
            error_message: error_message.map(ToOwned::to_owned),
            workspace_id: workspace_id.as_deref(),
            task_id: attribution.task_id,
            attribution: match attribution.run_id {
                Some(run_id) => AuditRunAttribution::Run(Some(run_id.to_string())),
                None => AuditRunAttribution::Environment { run_id: None },
            },
        },
    )
}

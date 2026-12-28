//! Reuse of an earlier pilot assessment a drain promotes or excludes.

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskComplexity, TaskStatus};
use orbit_types::workflow::JobRunTriggerKind;
use serde_json::Value;
use std::collections::BTreeSet;

use super::approve::{
    DRAIN_JOB, ExplicitAssessmentReuse, PromotionClassification, PromotionPolicy, approve_as_drain,
    classify_promotion, live_execution_claim_tasks,
};
use crate::app::port::TaskAutomation;
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::pilot::apply::admission::{
    AppliedTaskMaterial, PreparedTaskSnapshot, ValidatedTask,
};
use crate::app::task::pilot::discover_pilot_dependency_graph;
use crate::app::task::pilot::feasibility::feasibility_rules_current;
use crate::app::task::pilot::get_task_pilot_comments;
use crate::app::task::pilot::persist::{assessed_material_drift, with_task_locks};
use crate::app::task::pilot::pilot_admission_hold_with_audit;
use crate::app::task::pilot::pilot_native_hold_ignoring_pilot_skip;
use crate::app::task::pilot::pilot_receipts;
use crate::app::task::pilot::promotion::{DECISION_PENDING, promotion_findings};
use crate::app::task::pilot::reuse::pilot_requirements_stale;
use crate::app::task::pilot::task_pilot_audit;
use crate::app::task::pilot::{
    PilotAdmissionHold, STABLE_TIER_BREAKING_HOLD, StableTierBreakingHold,
    stable_tier_breaking_hold,
};
use crate::app::task::{TaskAutomationPort, TaskDispatchPort, TaskRunReadPort};
use crate::runtime::Run;
use crate::runtime::Stored;

/// Why a child pilot must not call the provider for `task`, if it must not.
///
/// An explicit or routine pilot already certified an assessment: a fresh one
/// is `assessment_already_applied`, a held one names its hold. A drain-owned
/// receipt stays on the ordinary prepare path, so a material change found at
/// that child's own approval can still be piloted again.
pub(crate) fn reused_assessment_exclusion(
    runtime: &Run,
    task: &Task,
) -> Result<Option<&'static str>, OrbitError> {
    Ok(
        match classify_reuse(runtime, task, false, PromotionPolicy::Drain)? {
            ExplicitAssessmentReuse::Promote { .. } => Some("assessment_already_applied"),
            ExplicitAssessmentReuse::Hold { reason, .. } => {
                // A stale assessment is not reused, but it is exactly what a
                // drain child dispatched for a repilot must assess afresh: the
                // drain selected the task because its meaning changed after the
                // certified assessment. A live execution claim keeps the hold.
                if reason == "changed_since_pilot"
                    && !live_execution_claim_tasks(runtime.stored())?.contains(&task.id)
                {
                    None
                } else {
                    Some(reason)
                }
            }
            ExplicitAssessmentReuse::NotReusable => None,
        },
    )
}

/// Approve one fresh explicit or routine assessment under the task lock.
///
/// Returns whether this call moved the task to `backlog`. A concurrent
/// edit that makes the receipt stale, or a pilot that started since the
/// snapshot, leaves the task proposed.
pub(crate) fn promote_reusable_assessment(
    runtime: &Run,
    drain_run_id: &str,
    task_id: &str,
) -> Result<bool, OrbitError> {
    let mut promoted = false;
    with_task_locks(
        runtime.stored(),
        task_id,
        &[task_id.to_string()],
        0,
        &mut || {
            // The selection input is not promotion authority. Verify the live
            // host-owned drain record again at the write boundary.
            let Some(drain) = runtime.stored().stores().jobs().get_job_run(drain_run_id)? else {
                return Ok(());
            };
            if drain.job_id != DRAIN_JOB
                || drain.state.is_terminal()
                || drain
                    .input
                    .as_ref()
                    .and_then(|input| input.get("approve_proposed"))
                    .and_then(Value::as_bool)
                    != Some(true)
            {
                return Ok(());
            }
            let task = task::get_task(runtime.stored(), task_id)?;
            if task.status != TaskStatus::Proposed {
                return Ok(());
            }
            let ExplicitAssessmentReuse::Promote { operation_id } =
                classify_explicit_assessment_reuse(runtime, &task)?
            else {
                return Ok(());
            };
            approve_as_drain(runtime, task_id, drain_run_id, Some(&operation_id))?;
            promoted = true;
            Ok(())
        },
    )?;
    Ok(promoted)
}

/// Classify the latest task-pilot receipt for drain reuse.
///
/// The receipt's `pilot_run_id` is the host-owned identity. Only a run
/// whose admission trigger is `cli`, `mcp`, `dashboard`, or `routine` can
/// be consumed. A `child` trigger, or a run with no trigger, is not an
/// operator or routine request.
pub(crate) fn classify_explicit_assessment_reuse(
    runtime: &Run,
    task: &Task,
) -> Result<ExplicitAssessmentReuse, OrbitError> {
    classify_reuse(runtime, task, true, PromotionPolicy::Drain)
}

/// Classify the latest pilot for reuse, optionally without the live-pilot
/// hold for a drain child preparing its own batch.
pub(in crate::app::task::pilot) fn classify_reuse(
    runtime: &Run,
    task: &Task,
    hold_live_pilot: bool,
    promotion_policy: PromotionPolicy,
) -> Result<ExplicitAssessmentReuse, OrbitError> {
    if promotion_policy == PromotionPolicy::Drain
        && task.status == TaskStatus::Proposed
        && task::has_open_plugin_decision(runtime.stored(), task)?
    {
        return Ok(ExplicitAssessmentReuse::Hold {
            reason: DECISION_PENDING,
            detail: None,
        });
    }
    let comments = match promotion_policy {
        PromotionPolicy::Drain => get_task_pilot_comments(runtime.stored(), &task.id)?,
        PromotionPolicy::ResidentHeld => task::get_task_comments(runtime.stored(), &task.id)?,
    };
    let Some((_, receipt)) = pilot_receipts(&comments).next() else {
        return Ok(ExplicitAssessmentReuse::NotReusable);
    };
    if !orbit_types::identity::is_sha256_hex(receipt.operation_id) {
        return Ok(ExplicitAssessmentReuse::NotReusable);
    }
    let audit = match promotion_policy {
        PromotionPolicy::Drain => {
            let Ok(audit) = serde_json::from_str::<Value>(receipt.body) else {
                return Ok(ExplicitAssessmentReuse::NotReusable);
            };
            audit
        }
        PromotionPolicy::ResidentHeld => task_pilot_audit(runtime.stored(), &task.id, receipt)?,
    };
    let Some(assessment) = audit.get("assessment").filter(|value| value.is_object()) else {
        return Ok(ExplicitAssessmentReuse::NotReusable);
    };
    let Some(pilot_run_id) = audit
        .get("pilot_run_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|run_id| !run_id.is_empty())
    else {
        return Ok(ExplicitAssessmentReuse::NotReusable);
    };
    if promotion_policy == PromotionPolicy::Drain
        && !TaskJob(runtime)
            .stored_run_state(pilot_run_id)?
            .and_then(|state| state.trigger)
            .is_some_and(|recorded| reusable_pilot_trigger(recorded.kind))
    {
        return Ok(ExplicitAssessmentReuse::NotReusable);
    }
    // A receipt written before the audit certified its material and
    // complexity (#4841) cannot be checked for drift, so it is not this
    // identity: the drain pilots the task as usual.
    let Some(written) = audit
        .get("applied_material")
        .and_then(|value| serde_json::from_value::<AppliedTaskMaterial>(value.clone()).ok())
    else {
        return Ok(ExplicitAssessmentReuse::NotReusable);
    };
    if promotion_policy == PromotionPolicy::ResidentHeld
        && (written.material.is_none() || written.status != Some(TaskStatus::Proposed))
    {
        return Ok(ExplicitAssessmentReuse::NotReusable);
    }
    let Some(complexity) = audit
        .get("complexity_after")
        .and_then(|value| serde_json::from_value::<TaskComplexity>(value.clone()).ok())
    else {
        return Ok(ExplicitAssessmentReuse::NotReusable);
    };
    if hold_live_pilot && let Some(run_id) = TaskJob(runtime).live_pilot_run(&task.id)? {
        return Ok(ExplicitAssessmentReuse::Hold {
            reason: "pilot_running",
            detail: Some(format!("task-pilot run {run_id} is assessing it")),
        });
    }
    // Selection lists envelopes. Those omit description, acceptance criteria
    // and plan, so a freshness or fingerprint check against the envelope is a
    // false edit. The receipt seals the stored body.
    let task = task::get_task(runtime.stored(), &task.id)?;
    let task = &task;
    let operation_id = receipt.operation_id;
    let history = || task::get_task_history(runtime.stored(), &task.id);
    if !feasibility_rules_current(&audit) {
        return Ok(ExplicitAssessmentReuse::Hold {
            reason: "changed_since_pilot",
            detail: Some("the task-pilot feasibility rules changed after the assessment".into()),
        });
    }
    if pilot_requirements_stale(task, &audit, operation_id, &history)? {
        return Ok(ExplicitAssessmentReuse::Hold {
            reason: "changed_since_pilot",
            detail: Some("description or acceptance criteria changed after the assessment".into()),
        });
    }
    let policy = TaskAutomation(runtime).claim_preparation_policy(None)?;
    let validated = certified_validated_task(
        task,
        assessment.clone(),
        written,
        complexity,
        operation_id.to_string(),
        pilot_run_id.to_string(),
    );
    let snapshot = certified_snapshot(task);
    if let Some((reason, detail)) =
        assessed_material_drift(runtime, task, &snapshot, &validated, &policy)
    {
        return Ok(ExplicitAssessmentReuse::Hold {
            reason: "changed_since_pilot",
            detail: Some(format!("{reason}: {detail}")),
        });
    }
    let stable_tier_hold = stable_tier_breaking_hold(runtime.host(), task, &history)?;
    if promotion_policy == PromotionPolicy::ResidentHeld {
        match pilot_admission_hold_with_audit(runtime.host(), task, &comments, &history, &|_| {
            Ok(audit.clone())
        })? {
            Some(PilotAdmissionHold::StableTierBreaking(hold)) => {
                return Ok(ExplicitAssessmentReuse::Hold {
                    reason: STABLE_TIER_BREAKING_HOLD,
                    detail: Some(hold.detail()),
                });
            }
            Some(
                PilotAdmissionHold::OperatorValidation(_)
                | PilotAdmissionHold::HostOperational(_)
                | PilotAdmissionHold::NativeOs(_),
            ) => {
                return Ok(ExplicitAssessmentReuse::Hold {
                    reason: "pilot_admission_hold",
                    detail: None,
                });
            }
            _ => {}
        }
    }
    // Resident `promote_held` requires a current pilot free of unresolved
    // holds, while ordinary dispatch honors the operator's `no-pilot` skip.
    // The projection above respects that skip, so an outstanding machine or
    // untagged native OS requirement on a `no-pilot` proposal would otherwise
    // promote. Keep those native holds here; a matching `os:` routing tag, a
    // re-scope or a trusted resolution still releases them.
    if promotion_policy == PromotionPolicy::ResidentHeld
        && audit
            .get("native_os_hold")
            .is_some_and(|hold| !hold.is_null())
        && pilot_native_hold_ignoring_pilot_skip(runtime.base(), task, &audit, &history)?.is_some()
    {
        return Ok(ExplicitAssessmentReuse::Hold {
            reason: "pilot_admission_hold",
            detail: None,
        });
    }
    promotable_reuse(
        runtime.stored(),
        task,
        &snapshot,
        assessment,
        operation_id,
        promotion_policy,
        stable_tier_hold.as_ref(),
    )
}

fn reusable_pilot_trigger(kind: JobRunTriggerKind) -> bool {
    matches!(
        kind,
        JobRunTriggerKind::Cli
            | JobRunTriggerKind::Mcp
            | JobRunTriggerKind::Dashboard
            | JobRunTriggerKind::Routine
    )
}

fn certified_snapshot(task: &Task) -> PreparedTaskSnapshot {
    PreparedTaskSnapshot {
        context_files: task.context_files.clone(),
        status: TaskStatus::Proposed,
        complexity: task.complexity,
        title: task.title.clone(),
        tags: task.tags.clone(),
        material: None,
        status_neutral_fingerprint: None,
        material_components: None,
        history_len: None,
        validation_tool_warnings: Vec::new(),
        context_creation_identity: None,
        required_existing_selectors: Vec::new(),
        pilot_mode: Default::default(),
        comment_hygiene_batch: None,
        agent_corpus_mapping: None,
    }
}

fn certified_validated_task(
    task: &Task,
    assessment: Value,
    written: AppliedTaskMaterial,
    complexity: TaskComplexity,
    operation_id: String,
    pilot_run_id: String,
) -> ValidatedTask {
    // Selector authority is the sealed fingerprint inside `written`. Using
    // the task's current selectors here keeps apply's retained grants from
    // looking like drift; a later selector edit still fails the fingerprint.
    ValidatedTask {
        task_id: task.id.clone(),
        after: task.context_files.clone(),
        assessment,
        admission: None,
        promote: false,
        history_decision: None,
        complexity,
        operation_id,
        required_os: Vec::new(),
        required_machine: None,
        post_deploy: Vec::new(),
        user_facing_ui: false,
        no_diff_expected: false,
        applied_material: Some(written),
        pilot_run_id: Some(pilot_run_id),
        pilot_crew: None,
        pilot_auto_crew: None,
    }
}

fn promotable_reuse(
    runtime: &Stored,
    task: &Task,
    snapshot: &PreparedTaskSnapshot,
    assessment: &Value,
    operation_id: &str,
    policy: PromotionPolicy,
    stable_tier_hold: Option<&StableTierBreakingHold>,
) -> Result<ExplicitAssessmentReuse, OrbitError> {
    let graph = discover_pilot_dependency_graph(runtime, task, &BTreeSet::new())?;
    let dependencies = graph.dependencies(task);
    let findings = match promotion_findings(
        "select_proposed_approvals",
        &task.id,
        assessment,
        &dependencies,
        &|id| task::warning_prerequisite_is_done(runtime, id),
    ) {
        Ok(findings) => findings,
        Err(error) => {
            return Ok(ExplicitAssessmentReuse::Hold {
                reason: "pilot_output_malformed",
                detail: Some(error.to_string()),
            });
        }
    };
    Ok(
        match classify_promotion(&PromotionClassification {
            snapshot,
            current: task,
            assessment,
            findings: &findings,
            selectors: &task.context_files,
            complexity: task.complexity,
            policy,
            stable_tier_hold,
            hold_tags: runtime.base().approval_hold_tags(),
        }) {
            Some(hold) => ExplicitAssessmentReuse::Hold {
                reason: hold.classification,
                detail: hold.detail,
            },
            None => ExplicitAssessmentReuse::Promote {
                operation_id: operation_id.to_string(),
            },
        },
    )
}

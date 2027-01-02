use super::*;
use crate::app::port::JobReview;
use crate::app::run::TaskPort;
use crate::app::run::get_job_run_backend;
use crate::app::run::host_validation_gates;
use crate::app::run::load_v2_job_asset_by_name;
use crate::app::run::read_run_state;
use crate::app::run::resume::source_repair::adoption::admitted_repair_crew;
use crate::app::run::resume::source_repair::adoption::admitted_task_matches;
use crate::app::run::resume::source_repair::base_only_merge::verify_bound_base_only_merge;
use crate::app::run::resume::source_repair::inline_publication::kept_inline_publication;
use crate::app::run::resume::source_repair::inline_publication::requires_fresh_rework_authority;

/// Who starts a delivery recovery leaf.
pub(crate) enum DeliveryRecoveryAuthority<'a> {
    /// The authenticated resident tool, which supplies the ledger key.
    Resident { action_key: &'a str, actor: &'a str },
    /// An operator holding the override, outside any resident cycle. The
    /// reservation records `actor` and `provenance`; the operator's
    /// diagnosis is the audited reason.
    Operator { actor: &'a str, provenance: &'a str },
}

/// Use the ordinary source-repair admission with the exact publication
/// observed by the owner. Source and decision checks share the owning task
/// lock.
///
/// A resident is held to its mandate's limits: one recovery per task per
/// rolling 24 hours, a review task only when its pull request conflicts with
/// its base, and a policy that gates merges. An operator is not; as with an
/// explicit `source_repair` submit, the operator decides. Its task must be
/// blocked or in review, and its request key is bound to the source run so
/// a repeated call replays the recorded run. An operator's call on a
/// successful owner-local publication also supplies the rework consent that
/// publication needs: its diagnosis as the evidence and the policy digest
/// inspected now. A claimed delivery is still refused.
pub(crate) fn submit_delivery_recovery(
    rt: &Run,
    task_id: &str,
    source_id: &str,
    diagnosis: &str,
    authority: DeliveryRecoveryAuthority<'_>,
) -> Result<Value, OrbitError> {
    rt.stored()
        .require_workspace_claim("orbit.task.resume_delivery", None)?;
    rt.stored().ensure_coordination_task_write_permitted()?;
    let mut response = None;
    // A refusal of a blocked task whose stopped run never published, or whose
    // failure handoff published an adoptable `[BLOCKED]` PR, names the requeue
    // route. Naming it asks git and the forge, so an observation refusal is
    // parked here and named only after the task write lock is released.
    let mut observation_refusal = None;
    rt.stored().stores().tasks().with_task_write_lock(task_id, &mut || {
        let (key, actor, provenance, binding, rework) = match authority {
            DeliveryRecoveryAuthority::Resident { action_key, actor } => {
                if let Some(resumed) =
                    submit_resident_quota_completion(rt, task_id, source_id, actor)?
                {
                    response = Some(resumed);
                    return Ok(());
                }
                check_resident_delivery_recovery(rt, task_id, action_key)?;
                let (source, task, binding) =
                    match observe_source_repair(rt, source_id, task_id, false, false, false) {
                        Ok(observed) => observed,
                        Err(refusal) => {
                            observation_refusal = Some(refusal);
                            return Ok(());
                        }
                    };
                if !matches!(source.state, JobRunState::Failed | JobRunState::Held) {
                    return Err(refuse(
                        "resident recovery requires a failed or held delivery run",
                    ));
                }
                if task.status == TaskStatus::Review {
                    require_resident_review_conflict(rt.host(), &binding)?;
                }
                (
                    action_key.to_string(),
                    actor,
                    RESIDENT_SOURCE_REPAIR_PROVENANCE,
                    binding,
                    (None, None),
                )
            }
            DeliveryRecoveryAuthority::Operator { actor, provenance } => {
                let key = SourceRepairAdmission::operator_resume_key(source_id);
                let prior = history(rt.stored(), task_id)?
                    .into_iter()
                    .find(|record| record.request_key == key);
                // A replay answers with its recorded run, even after the task
                // it readmitted has left these states and a newer run is
                // bound, so it resubmits the reserved binding and the rework
                // fields it reserved.
                let (binding, rework) = match prior {
                    Some(record) => (
                        record.binding,
                        (record.unmet_acceptance, record.policy_digest),
                    ),
                    None => {
                        if !matches!(
                            task::get_task(rt.stored(), task_id)?.status,
                            TaskStatus::Blocked | TaskStatus::Review
                        ) {
                            return Err(refuse(
                                "operator delivery recovery requires a blocked task or a task in review",
                            ));
                        }
                        match observe_source_repair(rt, source_id, task_id, false, false, false) {
                            Ok((source, _, binding)) => {
                                // The operator's diagnosis supplies rework evidence
                                // under the same policy as explicit inspection.
                                let state = read_run_state(rt.stored(), source_id)?
                                    .ok_or_else(|| refuse("source checkpoints missing"))?;
                                let rework = if requires_fresh_rework_authority(&source, &state) {
                                    (
                                        Some(operator_rework_evidence(diagnosis)),
                                        Some(source_rework_policy(rt, actor, provenance)?),
                                    )
                                } else {
                                    (None, None)
                                };
                                (binding, rework)
                            }
                            Err(refusal) => {
                                observation_refusal = Some(refusal);
                                return Ok(());
                            }
                        }
                    }
                };
                (key, actor, provenance, binding, rework)
            }
        };
        let (unmet_acceptance, policy_digest) = rework;
        // A resident never mints the consent needed to rework an already
        // successful publication or a kept inline handoff; the operator supplies it above.
        let request = Request {
            action: "submit".into(),
            task_id: task_id.into(),
            request_key: Some(key),
            binding: Some(binding),
            diagnosis: Some(diagnosis.into()),
            unmet_acceptance,
            policy_digest,
            reservation_digest: None,
            adopt_retained_edits: None,
            reconcile_observed_head: None,
            disposition: None,
        };
        response = Some(submit_source_repair(
            rt, source_id, &request, actor, provenance, false,
        )?);
        Ok(())
    })?;
    if let Some(refusal) = observation_refusal {
        let refused = RefusedRecovery {
            rt,
            task_id,
            source_id,
        };
        return Err(refused.name_requeue_route(refusal));
    }
    response.ok_or_else(|| refuse("admission lock did not execute"))
}

/// The rework evidence an operator's call on a successful publication carries:
/// the consent statement followed by their diagnosis, cut at a character
/// boundary when the pair would pass the evidence limit. The full diagnosis
/// still travels in the request's own `diagnosis` field, so the limit a caller
/// can meet stays the diagnosis one.
fn operator_rework_evidence(diagnosis: &str) -> String {
    const LEAD: &str = "The operator chose to repair the published candidate: ";
    const CUT: &str = " [cut; the full diagnosis is recorded with the repair]";
    let room = MAX_UNMET_ACCEPTANCE_BYTES - LEAD.len();
    if diagnosis.len() <= room {
        return format!("{LEAD}{diagnosis}");
    }
    let mut end = room - CUT.len();
    while !diagnosis.is_char_boundary(end) {
        end -= 1;
    }
    format!("{LEAD}{}{CUT}", &diagnosis[..end])
}

/// How explicit source repair can resolve a conflicting pipeline
/// publication given `task`'s current status and bound source run.
pub(crate) fn pipeline_conflict_source_repair_route(
    rt: &Run,
    task: &Task,
) -> Result<ConflictSourceRepairRoute, OrbitError> {
    let Some(bound_id) = task.job_run_id.as_deref() else {
        return Ok(ConflictSourceRepairRoute::Unavailable { source_state: None });
    };
    let (source_id, source) =
        match TaskPort(rt).held_review_decision_completion_retry(task, bound_id)? {
            Some((retry_id, retry, _)) => (retry_id, retry),
            None => {
                let Some(source) = get_job_run_backend(rt.stored(), bound_id)? else {
                    return Ok(ConflictSourceRepairRoute::Unavailable { source_state: None });
                };
                (bound_id.to_string(), source)
            }
        };
    let source_id = source_id.as_str();
    let source_state = Some(source.state);
    let Some(state) = read_run_state(rt.stored(), source_id)? else {
        return Ok(ConflictSourceRepairRoute::Unavailable { source_state });
    };
    if !repairable_published_source(rt.host(), &source, &task.id)? {
        return Ok(ConflictSourceRepairRoute::Unavailable { source_state });
    }
    if let Some(resumed) = resumed_recovery(rt.host(), &source, &task.id)?
        && resumed.owner.run_id != source_id
    {
        return Ok(ConflictSourceRepairRoute::Unavailable { source_state });
    }
    let inline = source.state == JobRunState::Failed && kept_inline_publication(&state);
    let adopt_retained_edits = if inline {
        if observe_source_repair(rt, source_id, &task.id, false, false, false).is_ok() {
            false
        } else if observe_source_repair(rt, source_id, &task.id, false, true, false).is_ok() {
            true
        } else {
            return Ok(ConflictSourceRepairRoute::Unavailable { source_state });
        }
    } else {
        false
    };
    let status_admitted = task.status == TaskStatus::Review
        || inline
        || matches!(
            (source.state, task.status),
            (
                JobRunState::Failed,
                TaskStatus::Backlog | TaskStatus::Blocked
            ) | (JobRunState::Held, TaskStatus::Blocked)
        );
    if !status_admitted {
        return Ok(ConflictSourceRepairRoute::Unavailable { source_state });
    }
    if requires_fresh_rework_authority(&source, &state) {
        Ok(ConflictSourceRepairRoute::ReworkRequired {
            adopt_retained_edits,
        })
    } else {
        Ok(ConflictSourceRepairRoute::FieldFree)
    }
}

// Task meaning and the immutable publication are bound separately. Keeping
// policy independent of task selectors allows the host's recorded delivery
// widening while still refusing configuration changes before source effects.
pub(in crate::app::run::resume::source_repair) fn source_rework_policy(
    rt: &Run,
    actor: &str,
    provenance: &str,
) -> Result<String, OrbitError> {
    let mut definition = load_v2_job_asset_by_name(rt.host(), workflow::TASK_PR_PIPELINE_JOB)?.1;
    // Match `source_repair_definition`: an unloadable catalog is an
    // operational error, not a validation refusal.
    let catalog = rt
        .host()
        .v2_activity_catalog()
        .map_err(|error| OrbitError::Execution(format!("load the activity catalog: {error}")))?;
    orbit_engine::resolve_job_catalog_refs_for_execution(&mut definition, &catalog)
        .map_err(|e| refuse(e.to_string()))?;
    let mut fresh = json!({"task_ids":[]});
    JobReview(rt.stored()).install_review_admission(
        workflow::TASK_PR_PIPELINE_JOB,
        &mut fresh,
        None,
        false,
    )?;
    // Capture time is not policy; every inspection resolves it afresh.
    fresh[orbit_types::workflow::REVIEW_ADMISSION_KEY]
        .as_object_mut()
        .ok_or_else(|| refuse("current review admission unavailable"))?
        .remove("captured_at");
    let environment = rt.engine_host().validation_subprocess_environment();
    digest(&json!({
        "schema_version":1, "workspace":rt.base().workspace_id()?,
        "machine":rt.stored().automation_machine_identity(), "actor":actor, "provenance":provenance,
        "definition":definition, "review":fresh,
        "gates":host_validation_gates(rt).gates,
        "operation":rt.base().operation_policy(), "crews":rt.base().settings().crews(),
        "validation_policy":format!("{:?}",rt.base().settings().validation_env()),
        "environment":format!("{environment:?}"),
    }))
}

pub(crate) fn validate_source_repair_admission(rt: &Run, run_id: &str) -> Result<(), OrbitError> {
    if rt.base().role().is_worker() {
        return Err(refuse(
            "claimed executions cannot apply operator source repair",
        ));
    }
    let run =
        get_job_run_backend(rt.stored(), run_id)?.ok_or_else(|| refuse("repair run missing"))?;
    let record: SourceRepairAdmission = serde_json::from_value(
        run.input
            .as_ref()
            .and_then(|i| i.get(SOURCE_REPAIR_KEY))
            .cloned()
            .ok_or_else(|| refuse("admission missing"))?,
    )
    .map_err(|e| refuse(e.to_string()))?;
    let binding = &record.binding;
    let task = task::get_task(rt.stored(), &binding.task_id)?;
    let source = get_job_run_backend(rt.stored(), &binding.source_run_id)?
        .ok_or_else(|| refuse("source disappeared"))?;
    let state = read_run_state(rt.stored(), &binding.source_run_id)?
        .ok_or_else(|| refuse("source checkpoints disappeared"))?;
    let definition = source_repair_definition(rt.host(), &source)?;
    if requires_fresh_rework_authority(&source, &state)
        && (record
            .unmet_acceptance
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
            || record.policy_digest.as_deref()
                != Some(
                    source_rework_policy(rt, &record.authorized_by, &record.authorizer_provenance)?
                        .as_str(),
                ))
    {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::ReworkAuthorityChanged,
        ));
    }
    if source.state == JobRunState::Failed
        && kept_inline_publication(&state)
        && binding.superseded.is_none()
    {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::InlineLineageMissing,
        ));
    }
    retained_patch_unchanged(rt.host(), binding)?;
    verify_bound_base_only_merge(&rt.base().paths().repo_root, binding)?;
    if !source_successor_unchanged(rt, binding, run_id)? {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::SuccessorChanged,
        ));
    }
    refuse_active_task_deliveries(rt.stored().stores().jobs(), &task.id, Some(run_id))?;
    if !source_owner_unchanged(rt.host(), &source, binding)? {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::CheckpointOwnerChanged,
        ));
    }
    if run_evidence_digest(&source, &state, &definition)? != binding.source_digest {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::SourceEvidenceChanged,
        ));
    }
    if !admitted_task_matches(
        &task,
        &task::get_task_history(rt.stored(), &task.id)?,
        run_id,
        record.authorized_at,
        &binding.task_digest,
        run.created_at,
        admitted_repair_crew(&run),
    )? {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::TaskMeaningChanged,
        ));
    }
    if binding.schema_version != 1
        || binding.workspace_id != rt.base().workspace_id()?
        || run
            .executed_on
            .as_ref()
            .is_none_or(|origin| origin.machine_id != binding.machine_id)
        || task
            .job_run_machine
            .as_ref()
            .is_none_or(|origin| origin.machine_id != binding.machine_id)
        || run.job_id != workflow::TASK_PR_PIPELINE_JOB
        || !matches!(run.state, JobRunState::Pending | JobRunState::Running)
        || run.retry_source_run_id.as_deref() != Some(binding.source_run_id.as_str())
        || task.job_run_id.as_deref() != Some(run_id)
        || task.status != TaskStatus::InProgress
        || rt.stored().automation_machine_identity() != Some(binding.machine_id.as_str())
        || !repairable_published_source(rt.host(), &source, &task.id)?
        || run_owner_liveness(&source) != RunOwnerLiveness::Stopped
        || rt
            .stored()
            .stores()
            .jobs()
            .local_pull_for_run(run_id)?
            .is_some()
        || !task::resolve_task_execution_claims(rt.stored(), &task.id)?.is_empty()
        || !history(rt.stored(), &task.id)?
            .iter()
            .any(|r| digest(r).ok() == digest(&record).ok())
    {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::BindingChanged,
        ));
    }
    task_pr_association(&task, &binding.pull_request, &binding.pull_request_url)?;
    Ok(())
}

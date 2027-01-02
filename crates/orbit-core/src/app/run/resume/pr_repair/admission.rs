//! Admission of `orbit run auto --auto-fix` pull-request repairs.
//!
//! The completion watcher asks before it hands a failed required check or a
//! merge conflict to the run's repair pipeline. The answer comes from two
//! durable records: the run's frozen `workflow.purpose_crews.auto_fix` draw
//! (the low complexity pool while that purpose is unset), which names the
//! crew every repair of the run uses, and the pull request's
//! ledger in the primary task's history, which bounds and deduplicates the
//! dispatches across heads, restarts and runs. Infrastructure prerequisite
//! recovery has a separate one-rerun history reservation under the same owner
//! lock; it draws no crew and never dispatches an agent.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_engine::RunLifecycle;
use orbit_engine::{PrAutoFixAdmission, PrAutoFixRequest, TaskAutomationUpdate};
use orbit_types::task::{TaskComplexity, TaskDecision, TaskHistoryEntry};
use orbit_types::workflow::{
    CrewPurpose, PR_AUTO_FIX_ADMITTED_EVENT, PR_AUTO_FIX_BUDGET, PR_AUTO_FIX_CREWS_KEY,
    PR_AUTO_FIX_HEAD_FAILURE_EVENT, PrAutoFixClaim, PrAutoFixDecision, PrAutoFixHeadFailure,
    PrAutoFixLead, decide_pr_auto_fix_settled, decide_shared_repair, pr_auto_fix_attempts,
};
use serde_json::json;

use super::shared;
use crate::app::port::JobDrain;
use crate::app::run::JobDrainPort;
use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::runtime::Run;
use crate::runtime::engine::crew::enforce_crew_allowlist;
use crate::unit::crew_pool::{self, complexity_crews_key, random_crew_ticket};

/// The host a reservation write goes through: bound to the executing run when
/// there is one, so a run that turned terminal cannot append to the ledger.
fn host_for_run<'a, P: EngineHostPort>(port: &'a P, bound_run_id: Option<&str>) -> P::Host<'a> {
    match bound_run_id {
        Some(run_id) => port.engine_host_for_run(run_id),
        None => port.engine_host(),
    }
}

/// Decide one auto-fix repair, recording it when admitted.
///
/// The crew is drawn first, through the same frozen per-run draw the
/// repair activity's dispatch reads, so the recorded crew is the one that
/// runs. A pool the run's allowlist, the configured crews or this host
/// cannot serve refuses the repair; nothing escalates to another pool.
///
/// A failure another pull request can share is first compared with the repairs
/// open tasks run, under one workspace lock: a covering repair is the answer
/// and nothing is recorded. An admitted repair records the failure it was
/// handed in the same write as its attempt, so the next caller sees it.
pub(crate) fn admit_pr_auto_fix(
    rt: &Run,
    bound_run_id: Option<&str>,
    request: &PrAutoFixRequest,
) -> Result<PrAutoFixAdmission, OrbitError> {
    // A claimed worker writes its owner's record only through the typed
    // handoff, so the ledger lives on the owning host.
    if rt.stored().task().held_by_owner() {
        return Ok(PrAutoFixAdmission::Refused(
            "auto-fix repairs run on the host that owns the task".to_string(),
        ));
    }
    let Some(primary) = request.task_ids.iter().min() else {
        return Ok(PrAutoFixAdmission::Refused(
            "the pull request names no task to keep its auto-fix ledger on".to_string(),
        ));
    };
    let shareable = request
        .failure
        .as_ref()
        .filter(|failure| failure.can_share_repair());
    let Some(failure) = shareable else {
        return admit_own_repair(rt, bound_run_id, request, primary, None);
    };
    shared::with_lead_lock(rt, || {
        let others = shared::other_leads(rt.stored(), &request.task_ids)?;
        admit_own_repair(rt, bound_run_id, request, primary, Some((failure, &others)))
    })
}

/// Decide the request against the primary task's ledger, unless one of the
/// other pull requests' repairs in `sharing` covers the failure.
fn admit_own_repair(
    rt: &Run,
    bound_run_id: Option<&str>,
    request: &PrAutoFixRequest,
    primary: &str,
    sharing: Option<(&PrAutoFixHeadFailure, &[PrAutoFixLead])>,
) -> Result<PrAutoFixAdmission, OrbitError> {
    let history = task::get_task_history(rt.stored(), primary)?;
    // A repair this head already has is settled by its own ledger.
    let repaired = pr_auto_fix_attempts(&history, &request.pr_number)?
        .iter()
        .any(|attempt| {
            attempt.head_sha == request.head_sha
                && attempt.blocker == request.blocker
                && !run_ended(rt, &attempt.run_id)
        });
    if let Some((failure, others)) = sharing.filter(|_| !repaired)
        && let Some(shared) = decide_shared_repair(
            failure,
            primary,
            &history,
            others,
            request.landed_repair_applied,
            &|repair| shared::lead_state(rt.stored(), repair),
        )
    {
        return Ok(PrAutoFixAdmission::Shared(shared));
    }
    let draw_input = json!({
        "job_run_id": request.run_id,
        "allowed_crews": request.allowed_crews,
    });
    let crew = match crew_pool::purpose_activity_crew(
        rt,
        &draw_input,
        CrewPurpose::AutoFix,
        &mut random_crew_ticket,
    )
    .and_then(|crew| {
        let allowlist = rt.host().crew_allowlist_from_input(&draw_input)?;
        let origin = format!("`{PR_AUTO_FIX_CREWS_KEY}`");
        enforce_crew_allowlist(allowlist.as_ref(), &crew, &origin)?;
        Ok(crew)
    }) {
        Ok(crew) => crew,
        Err(error) => {
            return Ok(PrAutoFixAdmission::Refused(format!(
                "no repair crew can be drawn from `{PR_AUTO_FIX_CREWS_KEY}`: {error}"
            )));
        }
    };
    let crew_source = rt
        .stored()
        .stores()
        .jobs()
        .read_run_state(&request.run_id)?
        .and_then(|mut state| {
            // A run admitted before the auto-fix purpose froze its draw
            // under the low complexity pool's key.
            let legacy = complexity_crews_key(TaskComplexity::Low);
            state
                .activity_crew_draws
                .remove(PR_AUTO_FIX_CREWS_KEY)
                .or_else(|| state.activity_crew_draws.remove(&legacy))
        })
        .map_or_else(
            || PR_AUTO_FIX_CREWS_KEY.to_string(),
            |draw| draw.source.to_string(),
        );

    let claim = PrAutoFixClaim {
        pr_number: &request.pr_number,
        head_sha: &request.head_sha,
        blocker: request.blocker,
        run_id: &request.run_id,
    };
    let mut decision = None;
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(primary, &mut || {
            let history = task::get_task_history(rt.stored(), primary)?;
            let attempts = pr_auto_fix_attempts(&history, &request.pr_number)?;
            // An earlier run's attempt on this head that ended without
            // publishing a new head leaves the head repairable.
            let ended =
                |attempt: &orbit_types::workflow::PrAutoFixAttempt| run_ended(rt, &attempt.run_id);
            let source_repairs = source_repairs_reserved(&history, &request.pr_number)?;
            let decided = decide_pr_auto_fix_settled(
                &attempts,
                &claim,
                PR_AUTO_FIX_BUDGET.saturating_sub(source_repairs),
                &crew.name,
                &crew_source,
                &ended,
            );
            if let PrAutoFixDecision::Admit(attempt) = &decided {
                let note = serde_json::to_string(attempt).map_err(|error| {
                    OrbitError::Execution(format!(
                        "auto-fix attempt could not be recorded: {error}"
                    ))
                })?;
                let now = Utc::now();
                let mut append_history = vec![
                    TaskHistoryEntry::new(now, "system", PR_AUTO_FIX_ADMITTED_EVENT)
                        .with_note(Some(note))
                        .with_decision(Some(TaskDecision::PrAutoFixAdmitted(attempt.clone()))),
                ];
                append_history.extend(request.failure.as_ref().map(|failure| {
                    TaskHistoryEntry::new(now, "system", PR_AUTO_FIX_HEAD_FAILURE_EVENT)
                        .with_note(Some(failure.history_note()))
                        .with_decision(Some(TaskDecision::PrAutoFixHeadFailure(failure.clone())))
                }));
                host_for_run(rt, bound_run_id).apply_task_automation_update(
                    primary,
                    TaskAutomationUpdate {
                        append_history,
                        ..TaskAutomationUpdate::default()
                    },
                )?;
            }
            decision = Some((decided, source_repairs));
            Ok(())
        })?;
    let (decision, source_repairs) = decision.ok_or_else(|| {
        OrbitError::Execution("auto-fix admission did not run under the task lock".to_string())
    })?;
    Ok(PrAutoFixAdmission::Decided {
        decision,
        source_repairs,
    })
}

/// Whether `run_id` is recorded and finished. An unreadable run is not.
fn run_ended(rt: &Run, run_id: &str) -> bool {
    matches!(
        rt.stored().stores().jobs().get_job_run(run_id),
        Ok(Some(run)) if run.state.is_terminal()
    )
}

/// Reserve infrastructure recovery without drawing or invoking a crew.
pub(crate) fn admit_pr_infrastructure(
    rt: &Run,
    bound_run_id: Option<&str>,
    execution: &str,
    task_ids: &[String],
    evidence: &orbit_types::workflow::PrInfrastructureEvidence,
) -> Result<orbit_types::workflow::PrInfrastructureAdmission, OrbitError> {
    use orbit_types::workflow::{
        PR_INFRASTRUCTURE_RESERVED_EVENT, PrInfrastructureAdmission, decide_pr_infrastructure,
    };
    if rt.stored().task().held_by_owner() {
        return Ok(PrInfrastructureAdmission::Refused(
            "infrastructure recovery requires the owning host".into(),
        ));
    }
    let Some(primary) = task_ids.iter().min() else {
        return Ok(PrInfrastructureAdmission::Refused(
            "no owning task for the infrastructure ledger".into(),
        ));
    };
    let mut decision = None;
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(primary, &mut || {
            let history = task::get_task_history(rt.stored(), primary)?;
            let admitted = decide_pr_infrastructure(&history, execution, evidence);
            if let PrInfrastructureAdmission::Reserved(reservation) = &admitted {
                let note = serde_json::to_string(reservation)
                    .map_err(|error| OrbitError::Execution(error.to_string()))?;
                host_for_run(rt, bound_run_id).apply_task_automation_update(
                    primary,
                    TaskAutomationUpdate {
                        append_history: vec![
                            TaskHistoryEntry::new(
                                Utc::now(),
                                "system",
                                PR_INFRASTRUCTURE_RESERVED_EVENT,
                            )
                            .with_note(Some(note))
                            .with_decision(Some(
                                TaskDecision::PrInfrastructureReserved(Box::new(
                                    reservation.clone(),
                                )),
                            )),
                        ],
                        ..TaskAutomationUpdate::default()
                    },
                )?;
            }
            decision = Some(admitted);
            Ok(())
        })?;
    decision.ok_or_else(|| {
        OrbitError::Execution("infrastructure admission did not execute under the task lock".into())
    })
}

/// Persist before any base-update mutation, using the same owner task lock
/// for inherited failures and missing workflow emission.
pub(crate) fn admit_pr_base_update(
    rt: &Run,
    bound_run_id: Option<&str>,
    task_ids: &[String],
    request: &orbit_types::workflow::PrBaseUpdateReservation,
) -> Result<orbit_types::workflow::PrBaseUpdateAdmission, OrbitError> {
    reserve_pr_base_update(rt, bound_run_id, task_ids, request)
}

pub(crate) fn admit_handoff_base_update(
    rt: &Run,
    handoff_id: &str,
    request: &orbit_types::workflow::PrBaseUpdateReservation,
) -> Result<orbit_types::workflow::PrBaseUpdateAdmission, OrbitError> {
    let (claim, accepted) = task::landing_claim(rt.stored(), handoff_id)?;
    if request.execution != handoff_id
        || accepted.handoff.candidate.repository != request.repository
        || accepted.handoff.candidate.source_branch != request.head_branch
        || accepted.handoff.candidate.base_branch != request.base_branch
        || accepted.handoff.candidate.delivery
            != (orbit_types::workflow::handoff::HandoffDelivery::PullRequest {
                number: request
                    .pr_number
                    .parse()
                    .map_err(|_| OrbitError::InvalidInput("invalid base update PR".into()))?,
            })
    {
        return Err(OrbitError::InvalidInput(
            "base update differs from accepted handoff".into(),
        ));
    }
    if request.head_sha != accepted.handoff.candidate.candidate.commit {
        let response = orbit_engine::HostEnvironment::run_private_vcs_operation(
            &rt.engine_host(),
            "pr.status",
            serde_json::json!({
                "workspace_path":rt.base().paths().repo_root,"pr":request.pr_number,
            }),
        )?;
        let status = orbit_engine::PullRequestStatus::from_status_response(&response);
        if status.head_sha.as_deref() != Some(&request.head_sha) {
            return Err(OrbitError::InvalidInput(
                "base update head changed before admission".into(),
            ));
        }
        orbit_engine::verify_handoff_pull_request_head(
            rt.base().env(),
            &rt.base().paths().repo_root,
            &accepted.handoff.candidate,
            &status,
        )?;
    }
    let observation = orbit_store::contract::HandoffObservation {
        candidate: accepted.handoff.candidate.clone(),
        footprint_widening: accepted.handoff.footprint_widening.clone(),
        required_commands: rt.base().workflow_required_validation_commands().to_vec(),
        owner_completion_authority: JobDrain(rt).handoff_completion_authority(),
        review: None,
        known_red: vec![],
        // Approval and landing recompute this owner's judgement of the
        // accepted candidate. The base-update recheck has to do the same,
        // or a skip-validation or skip-review handoff that acceptance
        // already authorized is refused before a provider update is reserved.
        light_delivery: task::owner_light_delivery(
            rt,
            &accepted.handoff.task_id,
            &accepted.handoff.candidate,
        )?,
    };
    let auth = orbit_store::contract::ClaimInvocation::trusted_operator(
        claim.claim.task_id.clone(),
        claim.claim.claim_id,
        "owner-base-update".into(),
    )
    .with_handoff_observation(observation);
    JobDrain(rt)
        .owner_task_coordination()?
        .reserve_handoff_base_update(&auth, request)
}

fn reserve_pr_base_update(
    rt: &Run,
    bound_run_id: Option<&str>,
    task_ids: &[String],
    request: &orbit_types::workflow::PrBaseUpdateReservation,
) -> Result<orbit_types::workflow::PrBaseUpdateAdmission, OrbitError> {
    use orbit_types::workflow::{
        PR_BASE_UPDATE_RESERVED_EVENT, PrBaseUpdateAdmission, PrBaseUpdateRefusal,
        decide_pr_base_update,
    };
    if rt.stored().task().held_by_owner() {
        return Ok(PrBaseUpdateAdmission::Refused(
            PrBaseUpdateRefusal::RequiresOwningHost,
        ));
    }
    let primary = task_ids
        .iter()
        .min()
        .ok_or_else(|| OrbitError::InvalidInput("no owning task for base update".into()))?;
    let mut decision = None;
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(primary, &mut || {
            let admitted =
                decide_pr_base_update(&task::get_task_history(rt.stored(), primary)?, request);
            if matches!(admitted, PrBaseUpdateAdmission::Reserved) {
                host_for_run(rt, bound_run_id).apply_task_automation_update(
                    primary,
                    TaskAutomationUpdate {
                        append_history: vec![
                            TaskHistoryEntry::new(
                                Utc::now(),
                                "system",
                                PR_BASE_UPDATE_RESERVED_EVENT,
                            )
                            .with_note(Some(
                                serde_json::to_string(request)
                                    .map_err(|e| OrbitError::Execution(e.to_string()))?,
                            ))
                            .with_decision(Some(
                                TaskDecision::PrBaseUpdateReserved(request.clone()),
                            )),
                        ],
                        ..Default::default()
                    },
                )?;
            }
            decision = Some(admitted);
            Ok(())
        })?;
    decision.ok_or_else(|| {
        OrbitError::Execution("base update admission did not run under the task lock".into())
    })
}

/// Reserve the shared retry while holding owner/claim admission.
pub(crate) fn admit_ci_rerun(
    rt: &Run,
    bound_run_id: Option<&str>,
    task_ids: &[String],
    handoff_id: Option<&str>,
    plan: &orbit_types::workflow::CiRerunPlan,
    now_ms: u64,
    second_send: bool,
) -> Result<orbit_types::workflow::CiRerunAdmission, OrbitError> {
    use orbit_types::workflow::{
        CI_CHECK_RERUN_SECOND_SEND_EVENT, CiRerunAdmission, CiRerunRefusal,
        ci_rerun_second_send_available, ci_rerun_second_send_note, decide_ci_rerun_with_policy,
    };
    rt.stored().ensure_coordination_task_write_permitted()?;
    if rt.stored().task().held_by_owner() {
        return Ok(CiRerunAdmission::Refused(
            CiRerunRefusal::RequiresOwningHost,
        ));
    }
    if let Some(handoff_id) = handoff_id {
        if plan
            .roots
            .iter()
            .any(|root| root.classification == "no_edit_repair")
        {
            return Ok(CiRerunAdmission::Refused(
                CiRerunRefusal::InvalidAuthorization,
            ));
        }
        let (claim, accepted) = task::landing_claim(rt.stored(), handoff_id)?;
        let candidate = &accepted.handoff.candidate;
        if plan.repository != candidate.repository
            || plan.head_branch != candidate.source_branch
            || plan.base_branch != candidate.base_branch
            || candidate.delivery
                != (orbit_types::workflow::handoff::HandoffDelivery::PullRequest {
                    number: plan
                        .pr_number
                        .parse()
                        .map_err(|_| OrbitError::InvalidInput("invalid CI retry PR".into()))?,
                })
        {
            return Err(OrbitError::InvalidInput(
                "CI retry differs from accepted handoff".into(),
            ));
        }
        if plan.head_sha != candidate.candidate.commit {
            let response = orbit_engine::HostEnvironment::run_private_vcs_operation(
                &rt.engine_host(),
                "pr.status",
                serde_json::json!({
                    "workspace_path": rt.base().paths().repo_root,
                    "pr": plan.pr_number,
                }),
            )?;
            let status = orbit_engine::PullRequestStatus::from_status_response(&response);
            if status.head_sha.as_deref() != Some(&plan.head_sha) {
                return Err(OrbitError::InvalidInput(
                    "CI retry head changed before admission".into(),
                ));
            }
            orbit_engine::verify_handoff_pull_request_head(
                rt.base().env(),
                &rt.base().paths().repo_root,
                candidate,
                &status,
            )?;
        }
        let observation = orbit_store::contract::HandoffObservation {
            candidate: candidate.clone(),
            footprint_widening: accepted.handoff.footprint_widening.clone(),
            required_commands: rt.base().workflow_required_validation_commands().to_vec(),
            owner_completion_authority: JobDrain(rt).handoff_completion_authority(),
            review: None,
            known_red: vec![],
            light_delivery: task::owner_light_delivery(rt, &accepted.handoff.task_id, candidate)?,
        };
        let auth = orbit_store::contract::ClaimInvocation::trusted_operator(
            claim.claim.task_id.clone(),
            claim.claim.claim_id,
            "owner-ci-retry".into(),
        )
        .with_handoff_observation(observation);
        return JobDrain(rt)
            .owner_task_coordination()?
            .reserve_handoff_ci_rerun(
                &auth,
                handoff_id,
                plan,
                crate::runtime::pr_config(rt.base()).ci_infrastructure_retry,
                now_ms,
                second_send,
            );
    }
    let primary = task_ids
        .iter()
        .min()
        .ok_or_else(|| OrbitError::InvalidInput("CI retry has no owning task".into()))?;
    let mut decision = None;
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(primary, &mut || {
            if task::get_task(rt.stored(), primary)?.status.is_terminal() {
                decision = Some(CiRerunAdmission::Refused(
                    CiRerunRefusal::OwningTaskTerminal,
                ));
                return Ok(());
            }
            let admitted = decide_ci_rerun_with_policy(
                &task::get_task_history(rt.stored(), primary)?,
                plan,
                crate::runtime::pr_config(rt.base()).ci_infrastructure_retry,
                now_ms,
            );
            if second_send {
                if matches!(&admitted, CiRerunAdmission::Observe(previous) if **previous == *plan)
                    && ci_rerun_second_send_available(
                        &task::get_task_history(rt.stored(), primary)?,
                        plan,
                    )
                {
                    let note = ci_rerun_second_send_note(plan)
                        .map_err(|e| OrbitError::Execution(e.to_string()))?;
                    host_for_run(rt, bound_run_id).apply_task_automation_update(
                        primary,
                        TaskAutomationUpdate {
                            append_history: vec![
                                TaskHistoryEntry::new(
                                    Utc::now(),
                                    "system",
                                    CI_CHECK_RERUN_SECOND_SEND_EVENT,
                                )
                                .with_note(Some(note)),
                            ],
                            ..Default::default()
                        },
                    )?;
                    decision = Some(CiRerunAdmission::Reserved);
                } else {
                    decision = Some(CiRerunAdmission::Refused(
                        CiRerunRefusal::InvalidAuthorization,
                    ));
                }
                return Ok(());
            }
            if matches!(admitted, CiRerunAdmission::Reserved) {
                host_for_run(rt, bound_run_id).apply_task_automation_update(
                    primary,
                    TaskAutomationUpdate {
                        append_history: vec![
                            plan.reservation_entry(
                                chrono::DateTime::from_timestamp_millis(
                                    i64::try_from(now_ms).map_err(|_| {
                                        OrbitError::InvalidInput("invalid CI retry clock".into())
                                    })?,
                                )
                                .ok_or_else(|| {
                                    OrbitError::InvalidInput("invalid CI retry clock".into())
                                })?,
                            ),
                        ],
                        ..Default::default()
                    },
                )?;
            }
            decision = Some(admitted);
            Ok(())
        })?;
    decision.ok_or_else(|| {
        OrbitError::Execution("CI retry admission did not run under the task lock".into())
    })
}

/// The repairs `pr_number` may receive from the watcher: [`PR_AUTO_FIX_BUDGET`],
/// less the source repairs reserved for it, which spend the same budget.
pub(crate) fn pr_auto_fix_budget(
    history: &[TaskHistoryEntry],
    pr_number: &str,
) -> Result<u32, OrbitError> {
    Ok(PR_AUTO_FIX_BUDGET.saturating_sub(source_repairs_reserved(history, pr_number)?))
}

/// The repairs `pr_number` has spent in all, against [`PR_AUTO_FIX_BUDGET`]:
/// its admitted watcher attempts plus the source repairs reserved for it. An
/// unreadable ledger is an error, never a refund of its budget.
pub(crate) fn pr_auto_fix_spent(
    history: &[TaskHistoryEntry],
    pr_number: &str,
) -> Result<u32, OrbitError> {
    let admitted =
        u32::try_from(pr_auto_fix_attempts(history, pr_number)?.len()).unwrap_or(u32::MAX);
    Ok(admitted.saturating_add(source_repairs_reserved(history, pr_number)?))
}

/// The source repairs reserved for `pr_number`. An unreadable ledger is an
/// error, never a refund of its budget.
fn source_repairs_reserved(
    history: &[TaskHistoryEntry],
    pr_number: &str,
) -> Result<u32, OrbitError> {
    let reserved = orbit_types::workflow::source_repair_reservations(history)
        .map_err(|e| OrbitError::JobValidation(format!("unreadable source repair ledger: {e}")))?
        .iter()
        .filter(|record| record.binding.pull_request == pr_number)
        .count();
    Ok(u32::try_from(reserved).unwrap_or(u32::MAX))
}

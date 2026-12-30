use orbit_common::OrbitError;
use orbit_common::governance::authorization::agent_context_declared;
use orbit_common::security::redaction::redact_all;
use orbit_types::identity::{RecordActorKind, normalize_attribution_label};
use orbit_types::task::{
    ArtifactWriter, CANDIDATE_DISCARDED_EVENT, CREW_ASSIGNED_EVENT, CrewAssignmentState,
    CrewSource, FINAL_RECOVERY_DECIDED_EVENT, FINDING_ACCEPTANCE_EVENT,
    GRANTED_TOOLS_CHANGED_EVENT, RecordedCrewAssignment, RecordedFinalRecovery, Task, TaskDecision,
    TaskHistoryEntry, TaskStatus, canonical_artifact_path, granted_tools_change_note,
};
use orbit_types::workflow::{
    RESIDENT_MANDATE_ARTIFACT, RESIDENT_TAG, SHORTFALL_ACCEPTED_EVENT, SOURCE_REPAIR_KEY,
    SOURCE_REPAIR_LINKED, SourceRepairLink,
};
use serde_json::Value;

use super::artifacts::admit_task_artifact;
use super::entry::{
    AppliedTaskUpdate, LockedTaskUpdate, StatusAuthority, TaskFieldWriter, TaskUpdateContext,
    task_field_writer,
};
use crate::app::port::TaskAutomation;
use crate::app::port::TaskJob;
use crate::app::port::TaskResident;
use crate::app::port::TaskReview;
use crate::app::task;
use crate::app::task::is_automation_actor;
use crate::app::task::pilot::approval_blocker_warnings;
use crate::app::task::pilot::pilot_context_files_edit_history;
use crate::app::task::pilot::pilot_hold_resolution;
use crate::app::task::pilot::pilot_requirement_edit_history;
use crate::app::task::pilot::pilot_skip_history;
use crate::app::task::readiness_waiver_history;
use crate::app::task::transition::{
    FORCED_STATUS_EVENT, HUMAN_CREW_BYPASS_NOTE, PROPOSAL_APPROVED_EVENT,
    ensure_completion_run_stopped, ensure_post_deploy_criteria_met, ensure_status_change_allowed,
    ensure_status_change_not_run_owned, refuse_resident_comment_in_transition,
    run_ownership_recovery_for_caller,
};
use crate::app::task::update::hold_notice::claimed_hold_refusal;
use crate::app::task::what_landed::{TaskLanding, admit_done, observe_for_done};
use crate::app::task::{
    ClaimAdmittedEffect, SYSTEM_ACTOR_LABEL, TaskAttributionInput, TaskAutomationPort,
    TaskRecordUpdateParams, TaskRecords, TaskResidentPort, TaskReviewPort, TaskRunReadPort,
    TaskUpdateParams, assemble_task_attribution, build_task_comments,
    describe_optional_field_value,
};
use crate::runtime::Run;
use crate::runtime::context::trusted_write_identity;

/// What an update read from the forge before it took the task lock.
#[derive(Default)]
pub(super) struct ForgeObservations {
    manual_delivery: Option<task::ObservedManualDelivery>,
    landing: Option<TaskLanding>,
    asks_landing: bool,
}

/// Post-lock side effects of a task update: lexical search indexing,
/// cascading resolves bookkeeping, and pull-request closure on terminal or
/// requeue transitions.
#[must_use = "a task update's deferred effects must run after the caller's task lock"]
pub(crate) struct DeferredTaskUpdateEffects {
    previous_status: TaskStatus,
    task: Task,
    status_note: Option<String>,
    attributed_requeue: bool,
    discarded: bool,
    needs_search_index: bool,
}

/// Run the side effects a task update deferred until its caller released the
/// task's write lock and partition commit boundary.
pub(crate) fn run_deferred_task_update_effects(rt: &Run, effects: DeferredTaskUpdateEffects) {
    let DeferredTaskUpdateEffects {
        previous_status,
        task: updated,
        status_note,
        attributed_requeue,
        discarded,
        needs_search_index,
    } = effects;
    // Search indexing (and any lock-busy clock probe) runs outside the task
    // bundle lock, seat admission, and task-commit boundary so SQLite
    // contention or native clock-manager probes never stall same-partition
    // admissions.
    if needs_search_index {
        rt.stored().stores().task_records().index_task(&updated);
    }
    // Cascading friction/task resolution touches *other* records, so it
    // stays outside this task's lock.
    task::record_resolves_side_effects(rt, previous_status, &updated);
    // So does the forge round trip that closes the task's PRs.
    task::close_task_prs_after_transition(
        rt.host(),
        previous_status,
        &updated,
        status_note.as_deref(),
    );
    if attributed_requeue {
        task::close_task_prs_after_requeue(
            rt.host(),
            previous_status,
            &updated,
            status_note.as_deref(),
            discarded,
            false,
        );
    }
}

/// Apply an update, holding the task's write lock across the whole
/// read-modify-write.
///
/// ORB-10988: the body below reads the task, derives history entries and
/// status-transition validity from that snapshot, and only then writes. The
/// store locks each write, but not the read that decided it — so two
/// concurrent updates to the same task each validated against the same
/// pre-state and the later write silently discarded the earlier one. The
/// lock is re-entrant per thread, so the store's own per-write locking
/// still holds underneath this one.
pub(super) fn update_task_with_context(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    context: TaskUpdateContext,
) -> Result<Task, OrbitError> {
    Ok(update_task_applied(rt, id, params, context)?.task)
}

/// [`update_task_with_context`], also returning the post-write row
/// when the write did not change status or attach evidence, and the
/// warnings of a write that approved a proposal.
pub(super) fn update_task_applied(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    context: TaskUpdateContext,
) -> Result<AppliedTaskUpdate, OrbitError> {
    let (applied, effects) = update_task_applied_deferring_effects(rt, id, params, context)?;
    run_deferred_task_update_effects(rt, effects);
    Ok(applied)
}

/// [`update_task_applied`], returning post-lock side effects (resolves and PR
/// closure) to its caller so a caller holding an outer task write lock can run
/// them only after releasing that lock.
pub(super) fn update_task_applied_deferring_effects(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    context: TaskUpdateContext,
) -> Result<(AppliedTaskUpdate, DeferredTaskUpdateEffects), OrbitError> {
    // An operator's or agent's own move back to backlog or someday may
    // also close the task's undelivered PRs; Orbit's own holds and
    // requeues keep them for the run that continues the candidate.
    let attributed_requeue = matches!(
        context.status_authority,
        StatusAuthority::Lifecycle | StatusAuthority::Forced
    ) && !context.system_writer;
    let discarded = params.discard_candidate;
    // A manual delivery link reads the forge before the task lock.
    let manual_delivery = (params.manual_delivery.as_ref())
        .map(|bind| {
            task::ensure_link_update_keeps_its_terms(id, &params)?;
            task::observe_manual_delivery(rt, id, bind)
        })
        .transpose()?;
    // So does the check of what landed. A resident's accepted shortfall was
    // admitted by an audit that proved the landed commit.
    let asks_landing = context.asks_landing && params.shortfall_acceptance.is_none();
    let landing = if asks_landing {
        match context.observed_landing.clone() {
            Some(observed) => observed,
            None => observe_for_done(rt, id, params.status)?,
        }
    } else {
        None
    };
    let forge = ForgeObservations {
        manual_delivery,
        landing,
        asks_landing,
    };
    let mut provenance = task::current_task_write_provenance().unwrap_or_default();
    if provenance.actor.is_none() {
        let actor = match context.calling_run_id.as_deref() {
            Some(run_id) => rt.host().automated_record_actor(Some(run_id)),
            None => rt.host().local_record_actor(),
        };
        if actor.job_run_id.is_some()
            || (context.calling_run_id.is_none()
                && context.actor_override.is_none()
                && context.agent.is_none()
                && context.model.is_none()
                && !context.system_writer
                && (actor.actor_kind == RecordActorKind::Human
                    || actor.actor_kind == RecordActorKind::Routine
                    || actor.os_user.is_some()))
        {
            provenance.actor = Some(Box::new(actor));
        }
    }
    // [ORB-16723, ORB-40870] An operator's comment-only update (including a
    // post-deploy measurement record under a `handed_off` claim) may land under
    // an execution claim. Its lock admits the claim; the write itself is
    // re-classified below and by the store, which refuses anything more.
    // Setting or releasing the hold alone is admitted the same way: a held
    // delivery would otherwise merge, or wait for a release nobody can give.
    let changes_hold = params.hold.is_some();
    let claim_admitted = context.operator_decision_authority
        && !context.system_writer
        && context.agent.is_none()
        && context.model.is_none()
        && !agent_context_declared(&orbit_common::Env::capture())
        && params.claim_admitted_effect().is_some();
    // A write that can publish a live mandate takes the seat admission
    // boundary before the task lock: the seat check scans other tasks'
    // bundles, which must never happen while waiting on a writer that holds
    // one of them and waits on this one.
    let needs_seat_admission = may_publish_live_mandate(&params, || {
        task::get_task(rt.stored(), id)
            .map(|task| task.tags.iter().any(|tag| tag == RESIDENT_TAG))
            .unwrap_or(true)
    });
    let write = move || {
        task::with_task_write_provenance(provenance, || {
            if claim_admitted {
                task::with_task_comment_write_locked(rt.stored(), id, || {
                    update_task_locked(rt, id, params, context, forge)
                })
            } else {
                task::with_task_write_locked(rt.stored(), id, || {
                    update_task_locked(rt, id, params, context, forge)
                })
            }
        })
    };
    let locked = if needs_seat_admission {
        let mut write = Some(write);
        let mut output = None;
        TaskResident(rt).with_seat_admission(&mut || {
            if let Some(write) = write.take() {
                output = Some(write()?);
            }
            Ok(())
        })?;
        output.ok_or_else(|| {
            OrbitError::Execution("seat admission did not run the task update".into())
        })?
    } else {
        write().map_err(|error| {
            if changes_hold {
                claimed_hold_refusal(rt.stored(), id, error)
            } else {
                error
            }
        })?
    };
    let LockedTaskUpdate {
        task: updated,
        row,
        previous_status,
        status_note,
        approval_warnings,
        needs_search_index,
    } = locked;

    // A status change can append history after this lock (resolves, pull
    // request closure). Keep the in-memory row only while that cannot
    // have happened, so a full response does not serve a stale sidecar.
    let row = if previous_status == updated.status {
        row
    } else {
        None
    };
    let effects = DeferredTaskUpdateEffects {
        previous_status,
        task: updated.clone(),
        status_note,
        attributed_requeue,
        discarded,
        needs_search_index,
    };
    Ok((
        AppliedTaskUpdate {
            task: updated,
            row,
            approval_warnings,
        },
        effects,
    ))
}

/// Whether `params` may reach the seat check in [`update_task_locked`]: a
/// mandate artifact upsert, or a tag or status write on a task that is or
/// becomes `resident`. A move to `review` or a terminal status never reaches
/// the seat check, so it takes no admission (a handoff settles under the
/// assignment's lock, which the keeper's scan waits on). A superset by design;
/// the locked check itself refuses a write this misjudged rather than waiting
/// on the boundary.
pub(crate) fn may_publish_live_mandate(
    params: &TaskUpdateParams,
    stored_task_is_resident: impl FnOnce() -> bool,
) -> bool {
    let mandate_upsert = params.upsert_artifacts.iter().any(|artifact| {
        canonical_artifact_path(&artifact.path).ok().as_deref() == Some(RESIDENT_MANDATE_ARTIFACT)
    });
    if !mandate_upsert && params.tags.is_none() && params.status.is_none() {
        return false;
    }
    if params
        .status
        .is_some_and(|status| status == TaskStatus::Review || status.is_terminal())
    {
        return false;
    }
    match params.tags.as_ref() {
        Some(tags) => orbit_types::task::normalize_task_tags(tags.clone())
            .iter()
            .any(|tag| tag == RESIDENT_TAG),
        None => stored_task_is_resident(),
    }
}

/// Refuse a write that would leave `task` a live seated mandate while its
/// seat already has another. Runs under the seat admission boundary that
/// [`may_publish_live_mandate`] asks for; a mandate upsert is checked by its
/// new bytes, a tag or status write by the stored mandate. Shared by the
/// ordinary update and the guarded start, so neither can publish a second
/// live mandate the other would refuse.
pub(crate) fn ensure_seat_admitted(
    resident: &dyn TaskResidentPort,
    id: &str,
    task: &Task,
    params: &TaskUpdateParams,
) -> Result<(), OrbitError> {
    let resident_after_write = match params.tags.as_ref() {
        Some(tags) => orbit_types::task::normalize_task_tags(tags.clone())
            .iter()
            .any(|tag| tag == RESIDENT_TAG),
        None => task.tags.iter().any(|tag| tag == RESIDENT_TAG),
    };
    let status_after_write = params.status.unwrap_or(task.status);
    if !resident_after_write
        || status_after_write.is_terminal()
        || status_after_write == TaskStatus::Review
    {
        return Ok(());
    }
    if let Some(artifact) = params.upsert_artifacts.iter().rev().find(|artifact| {
        canonical_artifact_path(&artifact.path).ok().as_deref() == Some(RESIDENT_MANDATE_ARTIFACT)
    }) {
        resident.ensure_seat_mandate_bytes_allowed(id, &artifact.content)
    } else if params.tags.is_some() || params.status.is_some() {
        resident.ensure_stored_seat_mandate_allowed(id)
    } else {
        Ok(())
    }
}

/// The refusal of a move to `done` of a human `crew`'s task by a caller that
/// is not an operator.
pub(in crate::app::task) fn human_crew_close_refusal(id: &str, crew: &str) -> OrbitError {
    OrbitError::PolicyDenied(format!(
        "task {id} is assigned to human crew '{crew}': only an operator may move it to done"
    ))
}

/// Hold a forced status and a discarded candidate to an operator, whichever
/// entry point asks for them.
///
/// Each is judged by the caller its entry point resolved, not by what this
/// process's environment declares: a dashboard's operator session outranks the
/// shell its server was started from. An answered decision may discard too, and
/// Orbit may apply one it answered itself, so a discard needs its entry point's
/// authority and no more.
fn refuse_operator_only_write(
    id: &str,
    unproven_force: bool,
    unproven_discard: bool,
) -> Result<(), OrbitError> {
    let act = if unproven_force {
        "force a status change on"
    } else if unproven_discard {
        "discard the preserved candidate of"
    } else {
        return Ok(());
    };
    Err(OrbitError::CapabilityDenied(format!(
        "only an operator can {act} task {id}, so nothing was written. Run `orbit task update` \
         from the operator's own terminal without naming an agent or a model, set \
         `ORBIT_OPERATOR=1` to act as the operator, or use a dashboard started with \
         `orbit web serve --operator`. An agent asks the operator and does not set the override"
    )))
}

pub(super) fn update_task_locked(
    rt: &Run,
    id: &str,
    mut params: TaskUpdateParams,
    context: TaskUpdateContext,
    forge: ForgeObservations,
) -> Result<LockedTaskUpdate, OrbitError> {
    let TaskUpdateContext {
        status_note,
        status_decision,
        actor_override,
        agent,
        model,
        artifact_owner,
        expected_status,
        status_authority,
        calling_run_id,
        operator_decision_authority,
        unproven_caller,
        system_writer,
        guard_work_start,
        tool_surface,
        asks_landing: _,
        observed_landing: _,
        authenticated_backlog_preservation,
    } = context;
    let ForgeObservations {
        manual_delivery,
        landing,
        asks_landing,
    } = forge;
    let (canonical_agent, canonical_model) = match actor_override.as_ref() {
        Some(_) => trusted_write_identity(agent.as_deref(), model.as_deref()),
        None => rt
            .base()
            .try_canonical_agent_model_identity(agent.as_deref(), model.as_deref())?,
    };
    let task = task::get_task(rt.stored(), id)?;
    // The tool's approval takes no field edit and keeps the approval
    // body's rules: it records no resident record, signs its comment with
    // the actor label, and re-admits no seat, since a proposal's mandate is
    // already live.
    let tool_approval = tool_surface
        && task.status == TaskStatus::Proposed
        && params.status == Some(TaskStatus::Backlog);
    if tool_approval {
        refuse_resident_comment_in_transition(params.comment.as_deref())?;
    }
    TaskResident(rt).admit_locked_resident_comment(
        &task,
        params.comment.as_deref(),
        operator_decision_authority
            && canonical_agent.is_none()
            && canonical_model.is_none()
            && !agent_context_declared(&orbit_common::Env::capture()),
    )?;
    if !tool_approval {
        ensure_seat_admitted(&TaskResident(rt), id, &task, &params)?;
    }
    let claim_admitted = params.claim_admitted_effect();
    if params.review_settlement.is_some() && (!system_writer || params.comment.is_none()) {
        return Err(OrbitError::PolicyDenied(
            "review settlement metadata requires a system verdict comment".to_string(),
        ));
    }
    // Gate records are certificates and authority, not agent claims.
    // Only the trusted system entry point may write them; an actor label
    // or artifact/tool field cannot opt into that authority. Normalize
    // before checking exactly the key the store will persist.
    for artifact in &mut params.upsert_artifacts {
        if system_writer {
            artifact.path = canonical_artifact_path(&artifact.path)?;
        } else {
            admit_task_artifact(rt, &task, artifact)?;
        }
    }
    if let Some(expected_status) = expected_status
        && task.status != expected_status
    {
        return Err(OrbitError::InvalidInput(format!(
            "task '{id}' status changed to '{}' before this activity write; expected '{expected_status}'",
            task.status
        )));
    }
    // `operator_write` below reads the same label. An agent identity does not
    // consult it, and resolving it would repeat work the canonical pair
    // already settled.
    let classification_label = if let Some(label) = actor_override.as_deref() {
        normalize_attribution_label(label, None)
    } else if canonical_agent.is_none() && canonical_model.is_none() {
        rt.base().actor().label.clone()
    } else {
        String::new()
    };
    let writer = task_field_writer(
        operator_decision_authority,
        unproven_caller,
        canonical_agent.as_deref(),
        canonical_model.as_deref(),
        &classification_label,
    );
    let operator_write = operator_decision_authority
        && canonical_agent.is_none()
        && canonical_model.is_none()
        && !is_automation_actor(&classification_label);
    refuse_operator_only_write(
        id,
        status_authority == StatusAuthority::Forced && !operator_write,
        params.discard_candidate && !operator_decision_authority,
    )?;
    let requested_status = params.status.filter(|status| *status != task.status);
    if requested_status.is_some() && calling_run_id.is_some() {
        if task.status.is_terminal() {
            return Err(OrbitError::InvalidInput(
                "A run cannot change the status of a closed task.".into(),
            ));
        }
        task::ensure_task_not_closing(rt.stored(), id)?;
    }
    if requested_status.is_some()
        && status_authority == StatusAuthority::Lifecycle
        && !system_writer
    {
        let recovery = run_ownership_recovery_for_caller(
            rt.base().actor().kind,
            writer == TaskFieldWriter::Operator,
            canonical_agent.as_deref(),
            canonical_model.as_deref(),
        );
        ensure_status_change_not_run_owned(rt.stored(), id, recovery)?;
    }
    // An operator moving a human crew's task is not held to the lifecycle
    // table or its plan, review, evidence and verdict gates: the operator
    // does that work outside any pipeline. Only an attributed operator
    // surface qualifies — the same writer class `--force` requires — so an
    // agent, an MCP caller or Orbit's own machinery keeps the lifecycle,
    // and assigning a task to a human crew is never a way to skip review.
    // The move out of `done` or `archived` keeps the force rules.
    let human_crew_bypass = if requested_status.is_some()
        && status_authority == StatusAuthority::Lifecycle
        && !system_writer
        && !matches!(task.status, TaskStatus::Done | TaskStatus::Archived)
        && writer == TaskFieldWriter::Operator
    {
        rt.host()
            .human_crew(task.crew.as_deref())
            .map(|crew| crew.name.clone())
    } else {
        None
    };
    // The gates below see the bypass as the human override they already
    // implement; only the history entry tells the two apart.
    let gate_authority = if human_crew_bypass.is_some() {
        StatusAuthority::Forced
    } else {
        status_authority
    };
    // Moving a proposal into the backlog approves it, whichever surface
    // writes the status. A forced move, a human crew's bypass and Orbit's
    // own writers record their own events instead.
    let approves_proposal = task.status == TaskStatus::Proposed
        && requested_status == Some(TaskStatus::Backlog)
        && gate_authority == StatusAuthority::Lifecycle
        && !system_writer;
    if requested_status == Some(TaskStatus::Done) && gate_authority != StatusAuthority::Lifecycle {
        ensure_completion_run_stopped(
            rt,
            &task,
            params.job_run_id.as_ref().and_then(|id| id.as_deref()),
            calling_run_id.as_deref(),
        )?;
        let human_force = gate_authority == StatusAuthority::Forced
            && operator_write
            && !agent_context_declared(&orbit_common::Env::capture());
        if !human_force {
            ensure_post_deploy_criteria_met(rt.stored(), &task)?;
            task::ensure_mutation_proposals_applied(rt.stored(), &task)?;
        }
    }
    // [granted-tools §4] An attributed completion is held the same way:
    // a task is never done while a mutation it proposed did not happen.
    if requested_status == Some(TaskStatus::Done) && gate_authority == StatusAuthority::Lifecycle {
        task::ensure_mutation_proposals_applied(rt.stored(), &task)?;
    }
    let status_note = status_note
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(redact_all);
    if status_note.is_some() && requested_status.is_none() {
        return Err(OrbitError::InvalidInput(
            "`note` requires a status change; use `comment` for free-form discussion".to_string(),
        ));
    }
    if let Some(target) = requested_status
        && gate_authority == StatusAuthority::Lifecycle
    {
        ensure_status_change_allowed(rt, &task, &params, target)?;
    }
    if params.discard_candidate && task.status == TaskStatus::InProgress {
        return Err(OrbitError::InvalidInput(format!(
            "task {id} is in-progress; discard a preserved candidate after its run stops"
        )));
    }
    // Only the caller's own replacement counts: normalization may write
    // back a re-canonicalized stored list for an unrelated edit.
    let explicit_context_files = params.context_files.is_some();
    let validated =
        super::field::validate_and_normalize_task_field_edits(rt, id, &task, params, writer)?;
    let crew_assignment = validated.crew_assignment;
    let crew_source = validated.crew_source;
    let crew_redraw_history = validated.crew_redraw_history;
    let granted_tools_change = validated.granted_tools_change;
    params = validated.params;
    if explicit_context_files
        && !system_writer
        && let (Some(owner), Some(requested)) =
            (artifact_owner.as_deref(), params.context_files.as_ref())
        && *requested != task.context_files
        && live_source_repair_owned_by(rt, &task, owner)?
    {
        return Err(OrbitError::PolicyDenied(format!(
            "task {id} is being repaired by source-repair run `{owner}`, whose publication \
                 authority is bound to the admitted task scope, so this run cannot replace \
                 `context_files`; nothing in this update was written. Resend it without \
                 `context_files` (execution_summary and comment are accepted) and keep your \
                 changes in the worktree: the delivery commit widens `context_files` with the \
                 paths you actually changed."
        )));
    }
    // Operator work is completed by its operator: an agent-attributed
    // update cannot close a human crew's task, before or after a crew
    // change in the same write.
    if requested_status == Some(TaskStatus::Done)
        && status_authority == StatusAuthority::Lifecycle
        && writer == TaskFieldWriter::Agent
    {
        let next_crew = params
            .crew
            .as_ref()
            .map_or(task.crew.as_deref(), Option::as_deref);
        if let Some(human) = rt
            .host()
            .human_crew(task.crew.as_deref())
            .or_else(|| rt.host().human_crew(next_crew))
        {
            return Err(human_crew_close_refusal(id, &human.name));
        }
    }
    // A plain blocked/review-to-backlog move on an attributed surface applies
    // the same publication authentication as `orbit task requeue`:
    // refuse before writing what the next run would refuse, and record
    // the preservation a requeue would record for what it accepts.
    // Internal machinery and a discard keep their own contracts.
    let backlog_preservation = if requested_status == Some(TaskStatus::Backlog)
        && matches!(task.status, TaskStatus::Blocked | TaskStatus::Review)
        && matches!(
            status_authority,
            StatusAuthority::Lifecycle | StatusAuthority::Forced
        )
        && !system_writer
        && !params.discard_candidate
    {
        match authenticated_backlog_preservation {
            Some(pre_authenticated) => pre_authenticated,
            None => {
                let preview = super::publication_preview(&task, &params, &crew_source);
                task::authenticate_published_backlog_return(rt, &preview)?
            }
        }
    } else {
        None
    };

    let actor = rt.base().actor().clone();
    let attribution = assemble_task_attribution(
        &task,
        TaskAttributionInput {
            default_actor_label: &actor.label,
            actor_override: actor_override.as_deref(),
            agent: canonical_agent.as_deref(),
            model: canonical_model.as_deref(),
            runtime_model_identity: None,
            plan_changed: params.plan.is_some(),
            // A classification edit alone is not implementation evidence.
            // Activity writes carry an expected status and therefore come
            // from an execution boundary; ordinary edits must include a
            // summary before implementation attribution is inferred.
            target_status: (expected_status.is_some() || params.execution_summary.is_some())
                .then_some(params.status)
                .flatten(),
            explicit_planned_by: params.planned_by.as_ref(),
            explicit_implemented_by: params.implemented_by.as_ref(),
        },
    )?;
    let effective_label = attribution.actor.clone();
    let append_comments = build_task_comments(
        params.comment.clone(),
        if tool_approval {
            effective_label.as_str()
        } else {
            attribution.authored_role_label.as_str()
        },
    )?;
    // ORB-10311: a persisted task comment no longer emits a bare `commented`
    // history stub; the comment itself (append_comments) is the record.
    let source_task_id_replacement = params
        .source_task_id
        .as_ref()
        .map(|value| value.as_deref())
        .filter(|replacement| task.source_task_id() != *replacement);

    // [ORB-14530] Review evidence counts only from a trusted writer class,
    // so it is stamped from the entry point, never from a label. A process
    // that declares an agent envelope or a managed run is never an operator.
    let artifact_writer = if system_writer {
        Some(ArtifactWriter::System)
    } else if operator_write && !agent_context_declared(&orbit_common::Env::capture()) {
        Some(ArtifactWriter::Operator)
    } else {
        None
    };
    let mut append_history: Vec<TaskHistoryEntry> = Vec::new();
    if let Some(settlement) = &params.review_settlement {
        let comment = append_comments.first().ok_or_else(|| {
            OrbitError::InvalidInput(
                "review settlement metadata requires a non-empty verdict comment".to_string(),
            )
        })?;
        append_history.push(settlement.history_entry(comment.at, &comment.by));
    }
    if let Some(note) = params.finding_acceptance.clone() {
        // Outside the specification, so the preserved candidate still
        // implements the task the next run resumes.
        append_history.push(
            TaskHistoryEntry::new(
                chrono::Utc::now(),
                effective_label.clone(),
                FINDING_ACCEPTANCE_EVENT,
            )
            .with_note(Some(note)),
        );
    }
    if let Some(note) = params.shortfall_acceptance.clone() {
        // A resident's waiver of partly met criteria, in the same commit as
        // the move to `done` it permits.
        append_history.push(
            TaskHistoryEntry::new(
                chrono::Utc::now(),
                effective_label.clone(),
                SHORTFALL_ACCEPTED_EVENT,
            )
            .with_note(Some(note)),
        );
    }
    if let Some(edit) =
        pilot_requirement_edit_history(rt.stored(), &task, &params, &effective_label)?
    {
        append_history.push(edit);
    }
    if let Some(edit) =
        pilot_context_files_edit_history(rt.stored(), &task, &params, &effective_label)?
    {
        append_history.push(edit);
    }
    // Field validation admitted only an operator's skip [ORB-21238].
    if let Some(skip) = pilot_skip_history(rt, &task, &params, &effective_label)? {
        append_history.push(skip);
    }
    // Field validation admitted only an operator's waiver [ORB-25084].
    if let Some(waiver) = readiness_waiver_history(&task, &params, &effective_label, || {
        TaskAutomation(rt).task_pilot_state()
    }) {
        append_history.push(waiver);
    }
    if let Some(preserved) = backlog_preservation {
        // The `requeued` decision is written only with its preservation
        // record, exactly as `write_candidate_requeue` writes it.
        if let Some(run_id) =
            task::requeue::preserved_source_run_id(&preserved).or_else(|| task.job_run_id.clone())
        {
            append_history.push(
                TaskHistoryEntry::new(
                    chrono::Utc::now(),
                    SYSTEM_ACTOR_LABEL,
                    FINAL_RECOVERY_DECIDED_EVENT,
                )
                .with_note(Some(format!(
                    "operator_requeue (run_id={run_id}): outcome=requeued"
                )))
                .with_decision(Some(TaskDecision::FinalRecovery {
                    run_id,
                    decision: "operator_requeue".to_string(),
                    outcome: RecordedFinalRecovery::Requeued,
                    // An operator requeue judges no fault.
                    fault: Default::default(),
                    fault_evidence: String::new(),
                    fault_judged_by: None,
                })),
            );
        }
        append_history.push(preserved);
    }
    if operator_write
        && let Some(resolution) =
            pilot_hold_resolution(rt.host(), &task, &params, &effective_label)?
    {
        append_history.push(resolution);
    }
    if operator_write
        && let Some(result) = task::post_deploy_resolution(
            rt.stored(),
            &task,
            params.comment.as_deref(),
            &effective_label,
        )?
    {
        append_history.push(result);
    }
    if asks_landing {
        append_history.extend(admit_done(
            &task,
            requested_status,
            landing.as_ref(),
            params.lands_nothing.as_deref(),
            &effective_label,
        )?);
    }
    if let Some(observed) = &manual_delivery {
        append_history.extend(task::manual_delivery_link_entry(
            rt,
            &task,
            observed,
            requested_status.unwrap_or(task.status),
            if system_writer {
                SYSTEM_ACTOR_LABEL
            } else {
                &effective_label
            },
        )?);
    }
    if let Some(history) = crew_redraw_history {
        append_history.push(history);
    } else if let Some(replacement) = params.crew.as_ref()
        && (replacement.as_deref() != task.crew.as_deref()
            || crew_source
                .as_ref()
                .is_some_and(|source| *source != task.crew_source))
    {
        let source = match &crew_assignment {
            Some(assignment) if assignment.source == CrewSource::Explicit => {
                "explicit name".to_string()
            }
            Some(assignment) => format!("pool draw ({})", assignment.source),
            None if replacement.is_none() => "pool draw (no crew available)".to_string(),
            None => "explicit name".to_string(),
        };
        let after_source = crew_source
            .clone()
            .unwrap_or_else(|| task.crew_source.clone());
        append_history.push(
            TaskHistoryEntry::new(
                chrono::Utc::now(),
                effective_label.clone(),
                CREW_ASSIGNED_EVENT,
            )
            .with_note(Some(format!(
                "crew changed from `{}` to `{}` via {source}",
                describe_optional_field_value(task.crew.as_deref()),
                describe_optional_field_value(replacement.as_deref()),
            )))
            .with_decision(Some(TaskDecision::CrewAssignment(
                RecordedCrewAssignment::new(
                    CrewAssignmentState::new(task.crew.clone(), task.crew_source.clone()),
                    CrewAssignmentState::new(replacement.clone(), after_source),
                ),
            ))),
        );
    }
    if let (Some((before, state)), Some(after)) =
        (&granted_tools_change, params.granted_tools.as_deref())
    {
        // [granted-tools §1] Who changed the grant (`by`, the attributed
        // writer the chokepoint admitted as an operator), both tool sets,
        // and the run/claim state the change window admitted it in.
        append_history.push(
            TaskHistoryEntry::new(
                chrono::Utc::now(),
                effective_label.clone(),
                GRANTED_TOOLS_CHANGED_EVENT,
            )
            .with_note(Some(granted_tools_change_note(before, after, state))),
        );
    }
    if params.discard_candidate {
        // [ORB-13985] `candidate_resume` honours a discard recorded since
        // the candidate's run began, so the next run implements fresh.
        let note = match task.job_run_id.as_deref() {
            Some(run_id) => format!(
                "discarded any candidate run `{run_id}` preserved; the next run implements fresh"
            ),
            None => "discarded any preserved candidate; the next run implements fresh".to_string(),
        };
        append_history.push(
            TaskHistoryEntry::new(
                chrono::Utc::now(),
                effective_label.clone(),
                CANDIDATE_DISCARDED_EVENT,
            )
            .with_note(Some(note)),
        );
    }
    if let Some(replacement) = source_task_id_replacement {
        // ORB-10311: record the explicit previous and replacement source
        // ids (with a clear marker for the unset case) so the change is
        // auditable from history alone.
        append_history.push(
            TaskHistoryEntry::new(chrono::Utc::now(), effective_label.clone(), "updated")
                .with_note(Some(format!(
                    "source_task_id changed: {} → {}",
                    describe_optional_field_value(task.source_task_id()),
                    describe_optional_field_value(replacement),
                ))),
        );
    }
    // A forced transition is still a transition: naming it in history is
    // what separates a human override from a governed lifecycle move.
    let status_event = if gate_authority == StatusAuthority::Forced && requested_status.is_some() {
        Some(FORCED_STATUS_EVENT.to_string())
    } else if approves_proposal {
        Some(PROPOSAL_APPROVED_EVENT.to_string())
    } else if guard_work_start
        && requested_status == Some(TaskStatus::InProgress)
        && !(operator_write && !agent_context_declared(&orbit_common::Env::capture()))
    {
        // An agent or managed-run shell moving a task into `in-progress`
        // starts work. Only a trusted operator's move (including the
        // rescue close of a blocked task) is exempt from the footprint
        // guard the store runs for a work-starting event.
        Some("started".to_string())
    } else {
        None
    };
    let evidence_attached = !params.upsert_artifacts.is_empty();
    let previous_status = task.status;
    let written_note = status_note.clone();
    // The forced entry names the human-crew bypass; the operator's own
    // note, optional, follows it.
    let status_note = match (&human_crew_bypass, status_note) {
        (Some(crew), Some(note)) => Some(format!("{HUMAN_CREW_BYPASS_NOTE} '{crew}': {note}")),
        (Some(crew), None) => Some(format!("{HUMAN_CREW_BYPASS_NOTE} '{crew}'")),
        (None, note) => note,
    };
    let operator_alone = operator_write && !agent_context_declared(&orbit_common::Env::capture());
    // Read before the write, so an unreadable assessment refuses it.
    let approval_warnings = if approves_proposal {
        approval_blocker_warnings(rt.stored(), id)?
    } else {
        Vec::new()
    };
    let (row, has_changes) = rt
        .stored()
        .stores()
        .task_records()
        .commit_update_returning_row(
            id,
            TaskRecordUpdateParams {
                artifact_owner_run_id: artifact_owner.clone(),
                artifact_writer,
                actor: effective_label.clone(),
                planned_by: attribution.planned_by.clone(),
                implemented_by: attribution.implemented_by.clone(),
                crew_source: crew_source.clone(),
                status_event: status_event.clone(),
                status_note,
                status_decision,
                append_history: append_history.clone(),
                append_comments: append_comments.clone(),
                expected_status: expected_status.map(|status| vec![status]),
                operator_comment: operator_alone
                    && claim_admitted == Some(ClaimAdmittedEffect::Comment),
                operator_hold: operator_alone && claim_admitted == Some(ClaimAdmittedEffect::Hold),
                answers_reopening: operator_alone,
                ..TaskRecordUpdateParams::from(params)
            },
        )?;
    let mut updated = row.task.clone();
    let mut row = Some(row);

    if evidence_attached {
        // Evidence resume can change the task after the write. The
        // in-memory row would hide that, so the response reads again.
        TaskReview(rt).resume_review_evidence(id)?;
        updated = task::get_task(rt.stored(), id)?;
        row = None;
    }
    Ok(LockedTaskUpdate {
        task: updated,
        row,
        previous_status,
        status_note: written_note,
        approval_warnings,
        needs_search_index: has_changes,
    })
}

/// Whether `owner` is the live source-repair run this task's history
/// links to it [ORB-21019].
///
/// Read under the task's write lock from the run store and the system
/// `source_repair_linked` history entry; request input and actor labels
/// contribute nothing. A run that is terminal, carries no source-repair
/// admission for this task, or was never linked by the system is not one.
fn live_source_repair_owned_by(rt: &Run, task: &Task, owner: &str) -> Result<bool, OrbitError> {
    let Some(run) = TaskJob(rt).stored_job_run(owner)? else {
        return Ok(false);
    };
    if run.state.is_terminal() {
        return Ok(false);
    }
    let Some(admission) = run
        .input
        .as_ref()
        .and_then(|input| input.get(SOURCE_REPAIR_KEY))
    else {
        return Ok(false);
    };
    let Some(request_key) = admission.get("request_key").and_then(Value::as_str) else {
        return Ok(false);
    };
    if admission["binding"]["task_id"].as_str() != Some(task.id.as_str()) {
        return Ok(false);
    }
    Ok(task::get_task_history(rt.stored(), &task.id)?
        .iter()
        .any(|entry| {
            entry.event == SOURCE_REPAIR_LINKED
                && entry.by == SYSTEM_ACTOR_LABEL
                && SourceRepairLink::from_history_entry(entry)
                    .is_ok_and(|link| link.run_id == owner && link.request_key == request_key)
        }))
}

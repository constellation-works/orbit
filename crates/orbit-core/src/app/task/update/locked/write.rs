use orbit_common::OrbitError;
use orbit_common::governance::authorization::agent_context_declared;
use orbit_common::security::redaction::redact_all;
use orbit_types::identity::normalize_attribution_label;
use orbit_types::task::{
    ArtifactWriter, CANDIDATE_DISCARDED_EVENT, CREW_ASSIGNED_EVENT, CrewAssignmentState,
    CrewSource, FINAL_RECOVERY_DECIDED_EVENT, FINDING_ACCEPTANCE_EVENT,
    GRANTED_TOOLS_CHANGED_EVENT, RecordedCrewAssignment, RecordedFinalRecovery, TaskDecision,
    TaskHistoryEntry, TaskStatus, canonical_artifact_path, granted_tools_change_note,
};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, SHORTFALL_ACCEPTED_EVENT, source_repair_authorizations,
    unresolved_source_repair_completion_hold,
};

use super::admission::{
    ensure_seat_admitted, human_crew_close_refusal, live_source_repair_owned_by,
    refuse_operator_only_write,
};
use super::apply::ForgeObservations;
use crate::app::port::TaskAutomation;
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
use crate::app::task::update::artifacts::admit_task_artifact;
use crate::app::task::update::entry::{
    LockedTaskUpdate, StatusAuthority, TaskFieldWriter, TaskUpdateContext, task_field_writer,
};
use crate::app::task::update::field::validate_and_normalize_task_field_edits;
use crate::app::task::update::publication_preview;
use crate::app::task::what_landed::admit_done;
use crate::app::task::{
    ClaimAdmittedEffect, SYSTEM_ACTOR_LABEL, TaskAttributionInput, TaskAutomationPort,
    TaskRecordUpdateParams, TaskRecords, TaskResidentPort, TaskReviewPort, TaskUpdateParams,
    assemble_task_attribution, build_task_comments, describe_optional_field_value,
};
use crate::runtime::Run;
use crate::runtime::context::trusted_write_identity;

pub(in crate::app::task::update) fn update_task_locked(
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
    let validated = validate_and_normalize_task_field_edits(rt, id, &task, params, writer)?;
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
                let preview = publication_preview(&task, &params, &crew_source);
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
        && let Some(resolution) = pilot_hold_resolution(rt, &task, &params, &effective_label)?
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
    if requested_status == Some(TaskStatus::Review)
        && task.status != TaskStatus::Review
        && !params.discard_candidate
    {
        let existing_history = task::get_task_history(rt.stored(), id)?;
        if let Some(prior_hold) =
            unresolved_source_repair_completion_hold(task.status, &existing_history).cloned()
        {
            let rules = rt.base().completion_hold_rules();
            let evaluated = if rules.is_empty() {
                Some(prior_hold)
            } else {
                source_repair_authorizations(&existing_history)
                    .ok()
                    .and_then(|records| records.into_iter().last())
                    .map(|record| {
                        orbit_engine::candidate_completion_hold(
                            rt.base().env(),
                            rules,
                            &task,
                            &rt.base().paths().repo_root,
                            &record.binding.base_branch,
                            &record.binding.head_sha,
                            &record.binding.source_run_id,
                        )
                        .map(|evaluated| match evaluated {
                            Some(hold) if hold.matched.starts_with("changed files unreadable") => {
                                Some(prior_hold.clone())
                            }
                            other => other,
                        })
                    })
                    .transpose()?
                    .unwrap_or(Some(prior_hold))
            };
            if let Some(preserved_hold) = evaluated {
                append_history.push(
                    TaskHistoryEntry::new(
                        chrono::Utc::now(),
                        SYSTEM_ACTOR_LABEL,
                        COMPLETION_HELD_EVENT,
                    )
                    .with_note(Some(format!(
                        "preserved on return to review from stopped source_repair: {}",
                        preserved_hold.summary()
                    )))
                    .with_decision(Some(TaskDecision::CompletionHeld(preserved_hold))),
                );
            }
        }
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

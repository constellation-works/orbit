//! Starting a resident cycle: skip checks, dead-cycle recovery, the cycle grant and launch events.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{TaskComment, TaskHistoryEntry};
use orbit_types::workflow::{
    RESIDENT_CYCLE_GRANTED_EVENT, ResidentCheckpoint, ResidentCheckpointAuthority,
    ResidentCheckpointWake, ResidentComment, ResidentCycleGrant, ResidentLiveCycle,
    ResidentMandate, ResidentNextWake,
};
use serde_json::{Value, json};

use super::RESIDENT_CYCLE_LEASE_MINUTES;
use super::brief::{ResidentBriefInput, resident_brief, resident_open_requests};
use super::finish::{append_resident_history, resident_cycle_id, synthesize_resident_checkpoint};
use crate::app::notice::resident_cycle_mandate_of_run;
use crate::app::resident::assignment::activate_resident_assignment;
use crate::app::resident::assignment::settle_resident_handoff;
use crate::app::resident::control;
use crate::app::resident::control::resident_control_from_history;
use crate::app::resident::cycle::clear_resident_live_cycle;
use crate::app::resident::cycle::live_cycle_from_history;
use crate::app::resident::cycle::publish_resident_live_cycle;
use crate::app::resident::due::continuity_rebuilt;
use crate::app::resident::due::resident_cycle_dead;
use crate::app::resident::due::resident_due;
use crate::app::resident::due::{checkpoints, cycle_grant};
use crate::app::resident::read::resident_view;
use crate::app::resident::resident_mandate_from_artifact;
use crate::app::resident::seat::ResidentSeats;
use crate::app::resident::wake::CONDITION_BASELINE_EVENT;
use crate::app::resident::wake::ConditionBaseline;
use crate::app::resident::worktree::create_resident_cycle_worktree;
use crate::app::resident::worktree::discard_resident_cycle_worktree;
use crate::app::resident::would_wake::ResidentWouldWake;
use crate::app::resident::{ResidentDue, ResidentEffectiveAuthority, ResidentMandateState};
use crate::app::task;
use crate::app::task::commit_at;
use crate::app::task::{TaskRecordUpdateParams, TaskRecords};
use crate::runtime::{Base, Host, Run, Stored};

/// The resident history event a cycle records for its run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResidentCycleEvent {
    /// A provider was launched for the run's live cycle.
    ModelLaunched,
    /// The run's continuity was rebuilt for its cycle, for `reason`.
    ContinuityRebuilt { reason: String },
    /// The run ended with this provider conversation.
    ConversationCaptured { reference: String },
}

/// The cycle agent runs the mandate's crew, an explicit activity crew, while
/// the run was admitted with the assignment task's own `crew` field. Record
/// the crew that runs, so the run's Resolved Run Crew and recorded model
/// match the agent's.
fn record_resident_cycle_run_crew(
    rt: &Host,
    run_id: &str,
    mandate: &orbit_types::workflow::ResidentMandate,
) -> Result<(), OrbitError> {
    let crew = rt.resolve_crew_for_task(Some(&mandate.crew), None)?;
    rt.stored()
        .stores()
        .jobs()
        .record_job_run_crew(run_id, &crew)?;
    Ok(())
}

/// `resident_observe`: start this run's cycle for its mandate, or report
/// why it does not (`cycle_count: 0`). A dead predecessor first gets its
/// synthesized `incomplete` checkpoint, and this cycle recovers it.
pub fn begin_resident_cycle(
    rt: &Run,
    run_id: &str,
    now: DateTime<Utc>,
) -> Result<Value, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let task_id = resident_cycle_mandate_of_run(rt.stored(), run_id)?;
    // Finish a committed seat resume or pause before the mandate history is
    // read. When the seat publication still cannot land, this returns the
    // error and no cycle starts. A seat that remains paused does not admit
    // a cycle even if an earlier resume already marked the mandate active.
    let seats = ResidentSeats(rt);
    seats.recover_seat_control_for_task(&task_id)?;
    let task = task::get_task(rt.stored(), &task_id)?;
    let history = task::get_task_history(rt.stored(), &task_id)?;
    let view = resident_view(rt, task.clone(), &history)?;
    let state = view.state().0;
    if state == ResidentMandateState::Active && seats.task_seat_is_paused(&task_id)? {
        return Ok(skipped(&task_id, "seat_paused"));
    }
    if state != ResidentMandateState::Active {
        return skip_inactive_resident_mandate(rt, &task_id, state, &history, now);
    }
    let Ok(mandate) = view.mandate.clone() else {
        return Ok(skipped(&task_id, "mandate_invalid"));
    };
    let effective = view.effective();
    let live = live_cycle_from_history(&history)?;
    // A resumed run re-enters the cycle it already holds.
    if let Some(live) = &live
        && live.run_id == run_id
        && let Some(grant) = cycle_grant(&history, &live.cycle)
    {
        record_resident_cycle_run_crew(rt.host(), run_id, &mandate)?;
        return launch_resident_cycle_brief(
            rt,
            run_id,
            ResidentBriefInput {
                task_id: &task_id,
                mandate: &mandate,
                effective: &effective,
                grant: &grant,
                history: &history,
                notices: None,
                condition_items: None,
                now,
            },
        );
    }
    let mut due = resident_due(rt, &task, mandate.clone(), &effective, &history, now)?;
    if let Some(skip) =
        try_skip_resident_cycle_before_start(rt, &task_id, run_id, live.as_ref(), &due, now)?
    {
        return Ok(skip);
    }
    // A heartbeat coinciding with a sweep skips only while the full qualifying
    // attention read is complete and unchanged since the last sweep.
    let attention_moved = due.reasons.iter().any(|reason| reason == "sweep")
        && ResidentWouldWake(rt)
            .sweep_moved_from_read(due.qualifying_attention.as_ref(), &mut due.wake_observation);
    let may_skip =
        !attention_moved && may_skip_unchanged_heartbeat(rt, &task_id, &mandate, &due, now)?;
    record_resident_cycle_run_crew(rt.host(), run_id, &mandate)?;
    let worktree_removal_error =
        recover_dead_resident_cycle(rt, &task_id, run_id, due.dead_cycle.as_ref())?;
    seats.recover_seat_control_for_task(&task_id)?;
    if seats.task_seat_is_paused(&task_id)? {
        return Ok(skipped(&task_id, "seat_paused"));
    }
    let grant = publish_and_grant_resident_cycle(
        rt,
        &task_id,
        run_id,
        &effective,
        &due,
        live.as_ref(),
        now,
    )?;
    if may_skip && heartbeat_wake(&grant.reasons) {
        return record_unchanged_heartbeat_skip(rt, &task_id, run_id, &mandate, &grant, now);
    }
    // A mandate attached before core owned this status starts here.
    activate_resident_assignment(rt, &task_id);
    let history = task::get_task_history(rt.stored(), &task_id)?;
    let brief = launch_resident_cycle_brief(
        rt,
        run_id,
        ResidentBriefInput {
            task_id: &task_id,
            mandate: &mandate,
            effective: &effective,
            grant: &grant,
            history: &history,
            notices: Some(&due.notices),
            condition_items: Some(&due.condition_items),
            now,
        },
    )?;
    Ok(with_worktree_removal_error(brief, worktree_removal_error))
}

fn discard_other_cycle_worktree(
    rt: &Base,
    dead: &ResidentLiveCycle,
    current_run_id: &str,
) -> Option<String> {
    (dead.run_id != current_run_id)
        .then(|| discard_resident_cycle_worktree(rt, &dead.run_id))
        .flatten()
}

fn skip_inactive_resident_mandate(
    rt: &Run,
    task_id: &str,
    state: ResidentMandateState,
    history: &[TaskHistoryEntry],
    now: DateTime<Utc>,
) -> Result<Value, OrbitError> {
    // A stopped mandate never starts another cycle, but its live
    // cycle may have died before finalizing: recover that handoff
    // (final checkpoint, live entry cleared, assignment to review)
    // instead of only skipping. The checkout stays while that cycle
    // can still act, so pause, takeover and stop do not pull the
    // worktree out from under a running owner. A liveness lookup
    // error is returned and the checkout is kept.
    let mut result = skipped(task_id, "mandate_not_active");
    if state == ResidentMandateState::Ended {
        result["handoff"] = json!(control::hand_off_stopped_resident_at(rt, task_id, now)?);
    }
    // `history` is the pre-handoff snapshot, so a dead cycle this
    // handoff just closed is still visible and its checkout can be
    // removed. An unreadable snapshot is kept, not deleted.
    let worktree_removal_error = if let Ok(Some(live)) = live_cycle_from_history(history)
        && resident_cycle_dead(rt, &live, now)?
    {
        discard_resident_cycle_worktree(rt.base(), &live.run_id)
    } else {
        None
    };
    Ok(with_worktree_removal_error(result, worktree_removal_error))
}

fn try_skip_resident_cycle_before_start(
    rt: &Run,
    task_id: &str,
    run_id: &str,
    live: Option<&ResidentLiveCycle>,
    due: &ResidentDue,
    now: DateTime<Utc>,
) -> Result<Option<Value>, OrbitError> {
    // A `handoff` checkpoint whose finalize never ran (the agent step
    // failed after writing it) or whose move was refused: it ends the
    // cycles, so settle it instead of starting another one.
    if (live.is_none() || due.dead_cycle.is_some())
        && let Some(handoff) = settle_resident_handoff(rt, task_id, now)?
    {
        let mut worktree_removal_error = None;
        if let Some(dead) = &due.dead_cycle {
            if !handoff.live_cycle_settled {
                clear_resident_live_cycle(rt, task_id, &dead.cycle)?;
            }
            worktree_removal_error = discard_other_cycle_worktree(rt.base(), dead, run_id);
        }
        let skip_reason = if handoff.outcome == "cycle_live" {
            "mandate_not_active"
        } else {
            "handoff_settled"
        };
        let mut result = skipped(task_id, skip_reason);
        result["handoff"] = json!(handoff.outcome);
        return Ok(Some(with_worktree_removal_error(
            result,
            worktree_removal_error,
        )));
    }
    if let Some(reason) = &due.withheld {
        // A dead predecessor may coincide with a withhold (its lease
        // expired before the cadence floor elapsed): its worktree is
        // unreferenced, so discard it as the handoff and recovery
        // paths do rather than leaving it until a later due cycle.
        let worktree_removal_error = due
            .dead_cycle
            .as_ref()
            .and_then(|dead| discard_other_cycle_worktree(rt.base(), dead, run_id));
        return Ok(Some(with_worktree_removal_error(
            skipped(task_id, reason),
            worktree_removal_error,
        )));
    }
    if due.reasons.is_empty() {
        return Ok(Some(skipped(task_id, "not_due")));
    }
    Ok(None)
}

/// Whether `reasons` are the heartbeat alone or the heartbeat with a sweep
/// due in the same check. The sweep's findings are the wake baseline, which
/// `baseline_unchanged` compares, plus the qualifying attention its read
/// compares (`ResidentWouldWake::sweep_moved_from_read`). A sweep due alone, or with
/// any other reason, still runs one.
fn heartbeat_wake(reasons: &[String]) -> bool {
    reasons.iter().any(|reason| reason == "heartbeat")
        && reasons
            .iter()
            .all(|reason| reason == "heartbeat" || reason == "sweep")
}

fn may_skip_unchanged_heartbeat(
    rt: &Run,
    task_id: &str,
    mandate: &ResidentMandate,
    due: &ResidentDue,
    now: DateTime<Utc>,
) -> Result<bool, OrbitError> {
    let eligible = heartbeat_wake(&due.reasons)
        && due.baseline_unchanged
        && mandate.deadline.is_none_or(|deadline| deadline > now)
        && due.maintenance.is_empty();
    if !eligible {
        return Ok(false);
    }
    let comments = task::get_task_comments(rt.stored(), task_id)?;
    let previous = checkpoints(task_id, &comments);
    let last_real = previous.iter().rev().find(|c| c.outcome != "unchanged");
    let previous_allows_skip = previous.last().is_some_and(|checkpoint| {
        // A handoff ended the mandate; reopening it must cycle.
        checkpoint.outcome != "incomplete" && checkpoint.outcome != "handoff"
    });
    if !previous_allows_skip
        || resident_open_requests(rt, task_id, mandate, last_real, &comments)?
            .iter()
            .any(|request| request["state"] == "open")
    {
        return Ok(false);
    }
    // Older acted-on tasks can remain in the baseline after the last
    // checkpoint stops naming them. Their open decisions matter too.
    for (id, _) in due.wake_observation.tasks() {
        if task::get_task_decision_requests(rt, id)?
            .iter()
            .any(|request| request.state == orbit_types::task::DecisionRequestState::Open)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn recover_dead_resident_cycle(
    rt: &Run,
    task_id: &str,
    run_id: &str,
    dead: Option<&ResidentLiveCycle>,
) -> Result<Option<String>, OrbitError> {
    let Some(dead) = dead else {
        return Ok(None);
    };
    synthesize_resident_checkpoint(
        rt,
        task_id,
        dead,
        "unknown: the cycle died before it wrote a checkpoint (process killed or lease expired)",
        None,
    )?;
    Ok(discard_other_cycle_worktree(rt.base(), dead, run_id))
}

fn publish_and_grant_resident_cycle(
    rt: &Run,
    task_id: &str,
    run_id: &str,
    effective: &ResidentEffectiveAuthority,
    due: &ResidentDue,
    live: Option<&ResidentLiveCycle>,
    now: DateTime<Utc>,
) -> Result<ResidentCycleGrant, OrbitError> {
    let cycle = resident_cycle_id(run_id);
    let last_cycle_at_before_publication = due.last_cycle.as_ref().map(|cycle| cycle.at);
    let history_at_publication = publish_resident_live_cycle(
        rt,
        task_id,
        live.map(|live| live.cycle.as_str()),
        &ResidentLiveCycle {
            cycle: cycle.clone(),
            run_id: run_id.to_string(),
            expires_at: now + Duration::minutes(RESIDENT_CYCLE_LEASE_MINUTES),
        },
    )?;
    // A wake committed after the observation above but before
    // publication is in this snapshot: its timestamp precedes the new
    // cycle's start, so the next cycle would treat it as consumed.
    // Fold any such pending wake into this cycle's grant instead.
    let mut grant_reasons = due.reasons.clone();
    let control_at_publication =
        resident_control_from_history(&history_at_publication).map_err(OrbitError::Execution)?;
    if control_at_publication
        .pending_wake(last_cycle_at_before_publication)
        .is_some()
        && !grant_reasons.iter().any(|reason| reason == "wake")
    {
        grant_reasons.push("wake".to_string());
    }
    if control_at_publication.pending_status_request(last_cycle_at_before_publication)
        && !grant_reasons
            .iter()
            .any(|reason| reason == "status_request")
    {
        grant_reasons.push("status_request".to_string());
    }
    let deadline_passed = due.mandate.deadline.is_some_and(|deadline| deadline <= now);
    let narrowed_by = if let Some(notice) = due.maintenance.first() {
        Some(format!("notice:{notice}"))
    } else if deadline_passed {
        Some("deadline".to_string())
    } else {
        None
    };
    if let Some(items) = due.wake_observation.condition_baseline() {
        let snapshot = ConditionBaseline {
            cycle: cycle.clone(),
            items: items.clone(),
        };
        append_resident_history(
            rt.stored(),
            task_id,
            CONDITION_BASELINE_EVENT,
            serde_json::to_string(&snapshot).map_err(|error| {
                OrbitError::Execution(format!("serialize condition baseline: {error}"))
            })?,
        )?;
    }
    let grant = ResidentCycleGrant {
        cycle,
        run_id: run_id.to_string(),
        rights: if narrowed_by.is_some() {
            Vec::new()
        } else {
            effective.rights.clone()
        },
        workspaces: effective.workspaces.clone(),
        observe_only: narrowed_by.is_some(),
        narrowed_by,
        recovery_of: due.dead_cycle.as_ref().map(|dead| dead.cycle.clone()),
        digest: due.digest.clone(),
        reasons: grant_reasons,
        wake_items: Some(due.wake_observation.to_legacy()),
    };
    append_resident_history(
        rt.stored(),
        task_id,
        RESIDENT_CYCLE_GRANTED_EVENT,
        serde_json::to_string(&grant)
            .map_err(|error| OrbitError::Execution(format!("serialize grant: {error}")))?,
    )?;
    Ok(grant)
}

fn record_unchanged_heartbeat_skip(
    rt: &Run,
    task_id: &str,
    run_id: &str,
    mandate: &ResidentMandate,
    grant: &ResidentCycleGrant,
    now: DateTime<Utc>,
) -> Result<Value, OrbitError> {
    let record = ResidentCheckpoint {
        schema: 1,
        mandate: task_id.to_string(),
        cycle: grant.cycle.clone(),
        run_id: run_id.to_string(),
        crew: mandate.crew.clone(),
        recovery_of: None,
        wake: ResidentCheckpointWake {
            reasons: grant.reasons.clone(),
            digest: grant.digest.clone(),
        },
        authority: ResidentCheckpointAuthority {
            rights: grant.rights.clone(),
            observe_only: grant.observe_only,
            narrowed_by: grant.narrowed_by.clone(),
        },
        actions: Vec::new(),
        decisions: Vec::new(),
        consensus_decisions: Vec::new(),
        requests: Vec::new(),
        costs: Vec::new(),
        notes: String::new(),
        next_wake: ResidentNextWake {
            reason: "heartbeat".into(),
            // Publication records its own timestamp just after `now`.
            // Clamp to its heartbeat rather than scheduling an early wake.
            not_before: now.max(Utc::now())
                + Duration::minutes(i64::from(mandate.cadence.heartbeat_minutes)),
        },
        continuity: "off".into(),
        continuity_reason: None,
        outcome: "unchanged".into(),
        probe: mandate.probe,
        error: None,
        conversation_ref: None,
    };
    append_system_resident_checkpoint(rt.stored(), task_id, record, now)?;
    clear_resident_live_cycle(rt, task_id, &grant.cycle)?;
    Ok(skipped(task_id, "unchanged"))
}

fn launch_resident_cycle_brief(
    rt: &Run,
    run_id: &str,
    input: ResidentBriefInput<'_>,
) -> Result<Value, OrbitError> {
    let (worktree, worktree_error) = create_resident_cycle_worktree(rt.base(), run_id);
    let worktree_sha = worktree
        .as_ref()
        .and_then(|path| commit_at(path, "HEAD").ok());
    let mut brief = resident_brief(rt, input, worktree)?;
    brief["worktree_sha"] = json!(worktree_sha);
    if let Some(error) = worktree_error {
        brief["worktree_error"] = json!(error);
    }
    Ok(brief)
}

pub(super) fn append_system_resident_checkpoint(
    rt: &Stored,
    task_id: &str,
    record: ResidentCheckpoint,
    at: DateTime<Utc>,
) -> Result<(), OrbitError> {
    let message = serde_json::to_string(&ResidentComment::Checkpoint(Box::new(record)))
        .map_err(|error| OrbitError::Execution(format!("serialize checkpoint: {error}")))?;
    ResidentComment::parse(&message).map_err(|error| OrbitError::Execution(error.to_string()))?;
    rt.stores().task_records().update(
        task_id,
        TaskRecordUpdateParams {
            actor: "system".into(),
            append_comments: vec![TaskComment {
                actor: None,
                at,
                by: "system".into(),
                message,
                operation_id: None,
            }],
            ..Default::default()
        },
    )?;
    Ok(())
}

pub(crate) fn crew_supports_continuity(rt: &Host, crew_name: &str) -> bool {
    rt.resolve_crew_for_task(Some(crew_name), None)
        .is_ok_and(|crew| {
            orbit_types::workflow::activity_job::Provider::parse(&crew.assignment.provider)
                .is_ok_and(orbit_engine::provider_supports_continuity)
        })
}

/// Record either a provider launch or a continuity rebuild for a resident run.
pub fn record_resident_cycle_event_for_run(
    rt: &Run,
    run_id: &str,
    event: ResidentCycleEvent,
) -> Result<(), OrbitError> {
    let task_id = match resident_cycle_mandate_of_run(rt.stored(), run_id) {
        Ok(task_id) => task_id,
        Err(error) if event == ResidentCycleEvent::ModelLaunched => return Err(error),
        Err(_) => return Ok(()),
    };
    let history = task::get_task_history(rt.stored(), &task_id)?;
    let live = live_cycle_from_history(&history)?.filter(|live| live.run_id == run_id);
    match event {
        ResidentCycleEvent::ModelLaunched => {
            let live = live.ok_or_else(|| {
                OrbitError::Execution("resident cycle no longer holds its lease".into())
            })?;
            append_resident_history(rt.stored(), &task_id, "resident_model_launched", live.cycle)
        }
        ResidentCycleEvent::ContinuityRebuilt { reason } => {
            let cycle = live
                .map(|live| live.cycle)
                .unwrap_or_else(|| resident_cycle_id(run_id));
            if !continuity_rebuilt(&history, &cycle) {
                let note = serde_json::to_string(&orbit_types::workflow::ResidentContinuityNote {
                    cycle,
                    reason,
                })
                .map_err(|error| OrbitError::Execution(format!("serialize note: {error}")))?;
                append_resident_history(
                    rt.stored(),
                    &task_id,
                    orbit_types::workflow::RESIDENT_CONTINUITY_REBUILT_EVENT,
                    note,
                )?;
            }
            Ok(())
        }
        ResidentCycleEvent::ConversationCaptured { reference } => {
            let Ok(Ok(mandate)) = resident_mandate_from_artifact(rt, &task_id) else {
                return Ok(());
            };
            let cycle = live
                .map(|live| live.cycle)
                .unwrap_or_else(|| resident_cycle_id(run_id));
            let note = serde_json::to_string(&orbit_types::workflow::ResidentConversationNote {
                cycle,
                crew: mandate.crew,
                reference,
            })
            .map_err(|error| OrbitError::Execution(format!("serialize note: {error}")))?;
            append_resident_history(
                rt.stored(),
                &task_id,
                orbit_types::workflow::RESIDENT_CONVERSATION_REF_EVENT,
                note,
            )
        }
    }
}

fn skipped(task_id: &str, reason: &str) -> Value {
    json!({"task_id": task_id, "cycle_count": 0, "skip_reason": reason})
}

fn with_worktree_removal_error(mut result: Value, error: Option<String>) -> Value {
    if let Some(error) = error {
        result["worktree_removal_error"] = json!(error);
    }
    result
}

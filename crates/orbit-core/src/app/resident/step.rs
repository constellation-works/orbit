//! The resident cycle's deterministic steps: `resident_observe` takes the
//! cycle lease, recovers a dead predecessor, records the cycle's grant and
//! builds the brief; `resident_finalize` closes the cycle, synthesizing an
//! `incomplete` checkpoint when the agent wrote none, and moves the assignment
//! to review when the agent checkpointed `handoff` or the mandate was stopped.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::AuditEventFilter;
use orbit_types::record::Notice;
use orbit_types::task::{TaskComment, TaskHistoryEntry};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{
    RESIDENT_BRIEF_CHECKPOINTS, RESIDENT_CHECKPOINT_NOTES_MAX_CHARS, RESIDENT_CYCLE_GRANTED_EVENT,
    ResidentCheckpoint, ResidentCheckpointAction, ResidentCheckpointAuthority,
    ResidentCheckpointRefusal, ResidentCheckpointRefusalCode, ResidentCheckpointWake,
    ResidentComment, ResidentCycleGrant, ResidentLiveCycle, ResidentMandate, ResidentNextWake,
};
use serde_json::{Value, json};

use super::comment::{
    format_checkpoint_refusal_error, is_checkpoint_comment_json, sanitize_refusal_message,
};
use super::cycle::live_cycle_from_history;
use super::due::{checkpoints, cycle_grant, resident_wake_baseline, started_cycles};
use super::guard::action_rows;
use super::wake::ResidentWakeObservation;
use super::would_wake::ConditionWakeBrief;
use super::{ResidentDue, ResidentEffectiveAuthority, ResidentMandateState};
use crate::app::notice::resident_cycle_mandate_of_run;
use crate::app::task;
use crate::app::task::{TaskRecordUpdateParams, TaskRecords};
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

/// How long a cycle's lease lasts: the agent step's budget plus margin.
pub const RESIDENT_CYCLE_LEASE_MINUTES: i64 = 40;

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

struct ResidentBriefInput<'a> {
    task_id: &'a str,
    mandate: &'a ResidentMandate,
    effective: &'a ResidentEffectiveAuthority,
    grant: &'a ResidentCycleGrant,
    history: &'a [TaskHistoryEntry],
    notices: Option<&'a [Notice]>,
    condition_items: Option<&'a ConditionWakeBrief>,
    now: DateTime<Utc>,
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
    let seats = super::seat::ResidentSeats(rt);
    seats.recover_seat_control_for_task(&task_id)?;
    let task = task::get_task(rt.stored(), &task_id)?;
    let history = task::get_task_history(rt.stored(), &task_id)?;
    let view = super::read::resident_view(rt, task.clone(), &history)?;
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
    let mut due = super::due::resident_due(rt, &task, mandate.clone(), &effective, &history, now)?;
    if let Some(skip) =
        try_skip_resident_cycle_before_start(rt, &task_id, run_id, live.as_ref(), &due, now)?
    {
        return Ok(skip);
    }
    // A heartbeat coinciding with a sweep skips only while the full qualifying
    // attention read is complete and unchanged since the last sweep.
    let attention_moved = due.reasons.iter().any(|reason| reason == "sweep")
        && super::would_wake::ResidentWouldWake(rt)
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
    super::ConsensusLeader(rt).cycle_started(&task_id, &mandate, now)?;
    if may_skip && heartbeat_wake(&grant.reasons) {
        return record_unchanged_heartbeat_skip(rt, &task_id, run_id, &mandate, &grant, now);
    }
    // A mandate attached before core owned this status starts here.
    super::assignment::activate_resident_assignment(rt, &task_id);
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
        .then(|| super::worktree::discard_resident_cycle_worktree(rt, &dead.run_id))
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
        result["handoff"] = json!(super::control::hand_off_stopped_resident_at(
            rt, task_id, now
        )?);
    }
    // `history` is the pre-handoff snapshot, so a dead cycle this
    // handoff just closed is still visible and its checkout can be
    // removed. An unreadable snapshot is kept, not deleted.
    let worktree_removal_error = if let Ok(Some(live)) = live_cycle_from_history(history)
        && super::due::resident_cycle_dead(rt, &live, now)?
    {
        super::worktree::discard_resident_cycle_worktree(rt.base(), &live.run_id)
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
        && let Some(handoff) = super::assignment::settle_resident_handoff(rt, task_id, now)?
    {
        let mut worktree_removal_error = None;
        if let Some(dead) = &due.dead_cycle {
            super::cycle::clear_resident_live_cycle(rt, task_id, &dead.cycle)?;
            worktree_removal_error = discard_other_cycle_worktree(rt.base(), dead, run_id);
        }
        let mut result = skipped(task_id, "handoff_settled");
        result["handoff"] = json!(handoff);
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
    let history_at_publication = super::cycle::publish_resident_live_cycle(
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
        super::control::resident_control_from_history(&history_at_publication)
            .map_err(OrbitError::Execution)?;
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
        let snapshot = super::wake::ConditionBaseline {
            cycle: cycle.clone(),
            items: items.clone(),
        };
        append_resident_history(
            rt.stored(),
            task_id,
            super::wake::CONDITION_BASELINE_EVENT,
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
    super::cycle::clear_resident_live_cycle(rt, task_id, &grant.cycle)?;
    Ok(skipped(task_id, "unchanged"))
}

fn launch_resident_cycle_brief(
    rt: &Run,
    run_id: &str,
    input: ResidentBriefInput<'_>,
) -> Result<Value, OrbitError> {
    let (worktree, worktree_error) =
        super::worktree::create_resident_cycle_worktree(rt.base(), run_id);
    let worktree_sha = worktree
        .as_ref()
        .and_then(|path| crate::app::task::commit_at(path, "HEAD").ok());
    let mut brief = resident_brief(rt, input, worktree)?;
    brief["worktree_sha"] = json!(worktree_sha);
    if let Some(error) = worktree_error {
        brief["worktree_error"] = json!(error);
    }
    Ok(brief)
}

fn append_system_resident_checkpoint(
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
            if !super::due::continuity_rebuilt(&history, &cycle) {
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
            let Ok(Ok(mandate)) = super::resident_mandate_from_artifact(rt, &task_id) else {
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

/// Cycles whose `incomplete` checkpoint core synthesized for a crashed or
/// timed-out run, never written by the cycle's agent or an operator.
///
/// The author label cannot tell the two apart: `system` is also a label a
/// local operator may write under, and every record write stamps the same
/// attribution. What only [`synthesize_resident_checkpoint`] produces is a
/// record whose `next_wake.not_before` is the very instant its comment was
/// stamped (`append_system_resident_checkpoint` takes both from one `now`).
/// Every stored format of that record carries it, and a checkpoint admitted
/// through the live-cycle write path takes its comment time from the write.
pub(super) fn synthesized_cycles(
    task_id: &str,
    comments: &[TaskComment],
) -> std::collections::BTreeSet<String> {
    comments
        .iter()
        .filter(|comment| comment.by == "system")
        .filter_map(
            |comment| match ResidentComment::parse(&comment.message).ok()? {
                ResidentComment::Checkpoint(record)
                    if record.mandate == task_id
                        && record.outcome == "incomplete"
                        && record.next_wake.reason == "recovery"
                        && record.next_wake.not_before == comment.at =>
                {
                    Some(record.cycle)
                }
                ResidentComment::Checkpoint(_) => None,
                ResidentComment::Request(_) => None,
                ResidentComment::Answer(_) => None,
            },
        )
        .collect()
}

/// The brief a cycle's agent reads, in the checkpoint contract's order.
fn resident_brief(
    rt: &Run,
    input: ResidentBriefInput<'_>,
    worktree: Option<std::path::PathBuf>,
) -> Result<Value, OrbitError> {
    let ResidentBriefInput {
        task_id,
        mandate,
        effective,
        grant,
        history,
        notices,
        condition_items,
        now,
    } = input;
    let comments = task::get_task_comments(rt.stored(), task_id)?;
    let all = checkpoints(task_id, &comments);
    // Heartbeat skips record scheduling state, not a new agent observation.
    let real: Vec<_> = all.iter().filter(|c| c.outcome != "unchanged").collect();
    let since = started_cycles(history)
        .iter()
        .rev()
        .find(|started| started.live.cycle != grant.cycle)
        .map(|started| started.at);
    let (continuity, conversation_ref, continuity_reason) = match mandate.continuity {
        orbit_types::workflow::ResidentContinuity::Off => ("off", None, None),
        orbit_types::workflow::ResidentContinuity::Prefer => {
            match super::due::resumable_conversation(
                mandate,
                crew_supports_continuity(rt.host(), &mandate.crew),
                history,
                &all,
                &grant.cycle,
            ) {
                Ok(reference) => ("resumed", Some(reference), None),
                Err(reason) => ("rebuilt", None, Some(reason)),
            }
        }
    };
    let recent: Vec<ResidentCheckpoint> = real
        .iter()
        .rev()
        .take(1)
        .map(|checkpoint| (*checkpoint).clone())
        .map(|mut checkpoint| {
            checkpoint.conversation_ref = None;
            checkpoint
        })
        .collect();
    let earlier_checkpoint_summaries: Vec<Value> = real
        .iter()
        .rev()
        .skip(1)
        .take(RESIDENT_BRIEF_CHECKPOINTS - 1)
        .map(|checkpoint| {
            json!({
                "cycle": checkpoint.cycle,
                "outcome": checkpoint.outcome,
                "notes": checkpoint.notes.chars()
                    .take(RESIDENT_CHECKPOINT_NOTES_MAX_CHARS)
                    .collect::<String>(),
            })
        })
        .collect();
    let messages: Vec<Value> = comments
        .iter()
        .filter(|comment| since.is_none_or(|since| comment.at >= since))
        .filter(|comment| {
            !matches!(
                ResidentComment::parse(&comment.message),
                Ok(ResidentComment::Checkpoint(_) | ResidentComment::Request(_))
            )
        })
        .map(|comment| json!({"at": comment.at, "by": comment.by, "message": comment.message}))
        .collect();
    let recovered = grant
        .recovery_of
        .as_deref()
        .map(|dead| action_rows(history, dead))
        .unwrap_or_default();
    let mut open_requests =
        resident_open_requests(rt, task_id, mandate, real.last().copied(), &comments)?;
    if let Some(seat) = &mandate.seat {
        super::ConsensusReader(rt).add_to_brief(seat, &mut open_requests)?;
    }
    let mut shift_handoff = None;
    if mandate.seat.is_some() {
        let assignment = task::get_task(rt.stored(), task_id)?;
        if let Some(previous) = super::shift_handoff::ShiftHandoffs(rt)
            .previous_shift(&assignment, mandate.seat.as_deref())?
        {
            if since.is_none() {
                let inherited = previous.acted_on();
                let watched_tasks: Vec<_> =
                    super::due::resident_wake_tasks(rt.stored(), mandate, None, None, &inherited)?
                        .into_iter()
                        .map(|(task, _)| task.id)
                        .filter(|id| inherited.contains(&id.as_str()))
                        .collect();
                let checkpoint = previous.checkpoint();
                let requests: Vec<_> = previous
                    .requests
                    .iter()
                    .map(|request| &request.brief)
                    .collect();
                shift_handoff = Some(json!({
                    "mandate": previous.assignment.id,
                    "at": previous.at,
                    "notes": checkpoint.map(|checkpoint| &checkpoint.notes),
                    "execution_summary": previous.assignment.execution_summary,
                    "next_wake": checkpoint.map(|checkpoint| &checkpoint.next_wake),
                    "watched_tasks": watched_tasks,
                    "requests": requests,
                }));
            } else {
                for request in previous.requests {
                    if !open_requests
                        .iter()
                        .any(|entry| entry["id"] == request.brief["id"])
                    {
                        open_requests.push(request.brief);
                    }
                }
            }
        }
    }
    let resolved_notices;
    let in_scope_notices = match notices {
        Some(notices) => notices,
        None => {
            resolved_notices =
                super::due::resident_notices(rt.stored(), mandate).unwrap_or_default();
            &resolved_notices
        }
    };
    // Bound only what the model reads: the standing-warn read below keeps
    // the complete in-scope listing.
    let quoted_notices = super::notice_brief::brief_notices(in_scope_notices);
    // Core's synthesized `incomplete` checkpoint says nothing about any ask;
    // one the agent wrote itself is an observation and stays in the streak.
    let synthesized = synthesized_cycles(task_id, &comments);
    let observed: Vec<_> = real
        .iter()
        .copied()
        .filter(|checkpoint| !synthesized.contains(checkpoint.cycle.as_str()))
        .collect();
    let warns = super::standing_warn::StandingWarns(rt);
    let standing_warns = warns.brief_entries(&observed, in_scope_notices)?;
    let open_warns = warns.open_entries(task_id, in_scope_notices)?;
    let shortfall_holds = super::shortfall::ShortfallHolds(rt).brief_entries(
        task_id,
        grant,
        &observed,
        in_scope_notices,
    )?;
    let resolved_conditions;
    let condition_items = match condition_items {
        Some(items) => items,
        None => {
            resolved_conditions =
                rebuild_resumed_condition_brief(rt, effective, grant, &all, history, now);
            &resolved_conditions
        }
    };
    let mut brief = json!({
        "task_id": task_id,
        "cycle_count": 1,
        // The managed worktree the cycle's agent launches in. Null when
        // none could be created; `worktree_error` then says why.
        // Finalize removes it when Git accepts, and reports
        // `worktree_removal_error` when a registered worktree is refused
        // or the directory is not one this run can prove it created.
        "workspace_path": worktree.map(|path| path.display().to_string()),
        "cycle": grant.cycle,
        "seat": mandate.seat,
        "seats": rt.host().current_resident_seats().seats.into_keys().collect::<Vec<_>>(),
        "crew": mandate.crew,
        "continuity": continuity,
        "conversation_ref": conversation_ref,
        "continuity_reason": continuity_reason,
        "action_key_prefix": format!("resident:{task_id}:{}:", grant.cycle),
        "mandate": mandate,
        "standing_goals": {
            "goal": mandate.goal,
            "exit_criteria": mandate.exit_criteria,
        },
        "authority": grant,
        "checkpoints": recent,
        "earlier_checkpoint_summaries": earlier_checkpoint_summaries,
        "open_requests": open_requests,
        "comments_since_last_cycle": messages,
        "wake": {"reasons": grant.reasons, "digest": grant.digest},
        "condition_items": condition_items.items,
        "condition_items_total": condition_items.total,
        "condition_items_omitted": condition_items.omitted,
        // A manager asked for status: checkpoint even when idle.
        "status_request": grant.reasons.iter().any(|reason| reason == "status_request"),
        "notices": quoted_notices.entries,
        "notices_total": quoted_notices.total,
        "notices_omitted": quoted_notices.omitted,
        "standing_warns": standing_warns,
        "open_warns": open_warns,
        "shortfall_holds": shortfall_holds,
        "recovery_of": grant.recovery_of,
        "recovered_actions": recovered,
    });
    if let Some(shift_handoff) = shift_handoff {
        brief["shift_handoff"] = shift_handoff;
    }
    super::BlindSeats(rt.host()).project_consensus(&mut brief);
    Ok(brief)
}

fn rebuild_resumed_condition_brief(
    rt: &Run,
    effective: &ResidentEffectiveAuthority,
    grant: &ResidentCycleGrant,
    all_checkpoints: &[ResidentCheckpoint],
    history: &[TaskHistoryEntry],
    now: DateTime<Utc>,
) -> ConditionWakeBrief {
    let previous_baseline = all_checkpoints
        .iter()
        .rev()
        .find(|checkpoint| checkpoint.cycle != grant.cycle)
        .and_then(|checkpoint| resident_wake_baseline(history, &checkpoint.cycle));
    let Ok(attention) =
        super::would_wake::ResidentWouldWake(rt).qualifying_attention_at(effective, now)
    else {
        return ConditionWakeBrief::default();
    };
    let mut scratch = ResidentWakeObservation::default();
    super::would_wake::apply_condition_wakes(
        &attention.items,
        attention.complete,
        previous_baseline.as_ref(),
        now,
        &mut scratch,
    )
}

pub(super) fn resident_open_requests(
    rt: &Run,
    task_id: &str,
    mandate: &orbit_types::workflow::ResidentMandate,
    last_checkpoint: Option<&ResidentCheckpoint>,
    comments: &[TaskComment],
) -> Result<Vec<Value>, OrbitError> {
    let mut resident_requests = Vec::new();
    let mut resident_answers = Vec::new();
    for comment in comments {
        match ResidentComment::parse(&comment.message) {
            Ok(ResidentComment::Request(request)) if request.mandate == task_id => {
                resident_requests.push(request);
            }
            Ok(ResidentComment::Answer(answer)) if answer.mandate == task_id => {
                resident_answers.push(answer);
            }
            _ => {}
        }
    }
    let watched = super::due::resident_watched_tasks(rt.stored(), mandate, last_checkpoint)?;
    let mut task_ids = Vec::new();
    let mut seen_tasks = std::collections::BTreeSet::new();
    for id in std::iter::once(task_id.to_string())
        .chain(watched.into_iter().map(|task| task.id.to_string()))
        .chain(
            resident_requests
                .iter()
                .map(|request| request.task.clone())
                .filter(|task| !task.is_empty()),
        )
    {
        if seen_tasks.insert(id.clone()) {
            task_ids.push(id);
        }
    }
    let mut entries = Vec::new();
    let mut matched_decision_ids = std::collections::BTreeSet::new();
    for id in task_ids {
        let Ok(requests) = task::get_task_decision_requests(rt, &id) else {
            continue;
        };
        for request in requests {
            let resident_request = resident_requests
                .iter()
                .find(|entry| entry.decision_request == request.id);
            if !matches!(
                request.state,
                orbit_types::task::DecisionRequestState::Open
                    | orbit_types::task::DecisionRequestState::Answered
            ) && resident_request.is_none()
            {
                continue;
            }
            matched_decision_ids.insert(request.id.clone());
            let mut entry = task::decision_request_json(&request);
            if let Some(resolution) = &request.resolution {
                let chosen_label = request
                    .answers
                    .iter()
                    .find(|answer| answer.id == resolution.answer_id)
                    .map(|answer| answer.label.as_str())
                    .unwrap_or(resolution.answer_id.as_str());
                entry["answer_id"] = json!(resolution.answer_id);
                entry["answer"] = json!(chosen_label);
                entry["answered_by"] = json!(resolution.answered_by);
            }
            if let Some(resident_request) = resident_request {
                entry["request_id"] = json!(resident_request.id);
                entry["decision_request"] = json!(resident_request.decision_request);
                entry["class"] = json!(resident_request.class);
                entry["question"] = json!(resident_request.question);
                entry["blocking"] = json!(resident_request.blocking);
                entry["blocks"] = json!(resident_request.blocks);
            }
            let matching_answers: Vec<_> = resident_answers
                .iter()
                .filter(|answer| {
                    answer.request_id.as_deref() == Some(request.id.as_str())
                        || resident_request.is_some_and(|req| {
                            answer.request_id.as_deref() == Some(req.id.as_str())
                        })
                })
                .collect();
            if !matching_answers.is_empty() {
                entry["resident_answers"] = json!(matching_answers);
                if entry.get("answer").is_none()
                    && let Some(latest) = matching_answers.last()
                {
                    entry["answer"] = json!(latest.quote);
                }
            }
            entries.push(entry);
        }
    }
    for resident_request in &resident_requests {
        if matched_decision_ids.contains(&resident_request.decision_request) {
            continue;
        }
        let matching_answers: Vec<_> = resident_answers
            .iter()
            .filter(|answer| {
                answer.request_id.as_deref() == Some(resident_request.id.as_str())
                    || answer.request_id.as_deref()
                        == Some(resident_request.decision_request.as_str())
            })
            .collect();
        entries.push(json!({
            "id": resident_request.id,
            "request_id": resident_request.id,
            "cycle": resident_request.cycle,
            "decision_request": resident_request.decision_request,
            "task": resident_request.task,
            "class": resident_request.class,
            "question": resident_request.question,
            "recommended": resident_request.recommended,
            "blocking": resident_request.blocking,
            "blocks": resident_request.blocks,
            "state": if matching_answers.is_empty() { "open" } else { "answered" },
            "answer": matching_answers.last().map(|answer| answer.quote.as_str()),
            "answers": matching_answers,
        }));
    }
    Ok(entries)
}

/// `resident_finalize`: close this run's cycle. A cycle that wrote no
/// checkpoint gets a synthesized `incomplete` one first. A `handoff`
/// checkpoint moves the assignment to review, as does a stop while the
/// cycle ran. A run that holds no live cycle (it skipped, or a newer cycle
/// replaced it) changes nothing.
pub fn finish_resident_cycle(rt: &Run, run_id: &str) -> Result<Value, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let task_id = resident_cycle_mandate_of_run(rt.stored(), run_id)?;
    let history = task::get_task_history(rt.stored(), &task_id)?;
    let Some(live) = live_cycle_from_history(&history)?.filter(|live| live.run_id == run_id) else {
        return Ok(json!({"task_id": task_id, "finalized": false}));
    };
    let synthesized = synthesize_resident_checkpoint(
        rt,
        &task_id,
        &live,
        "unknown: the cycle ended without a valid checkpoint",
        None,
    )?;
    super::ConsensusLeader(rt).cycle_finished(&task_id, &live.cycle)?;
    super::cycle::clear_resident_live_cycle(rt, &task_id, &live.cycle)?;
    // Best-effort: without it the next due check compares against what
    // observe saw, so the cycle's own actions may wake it once more.
    if let Err(error) = super::due::record_resident_wake_settled(rt, &task_id, &live.cycle) {
        tracing::warn!(
            task_id = %task_id,
            cycle = %live.cycle,
            %error,
            "resident wake items not settled"
        );
    }
    // The agent handed off, or the mandate was stopped while this cycle ran.
    let handoff = match super::assignment::settle_resident_handoff(rt, &task_id, Utc::now())? {
        Some(handoff) => handoff,
        None => super::control::hand_off_stopped_resident(rt, &task_id)?,
    };
    // The cycle is closed. Git's refusal of a registered worktree, or an
    // unregistered directory this run cannot prove it created, keeps the
    // directory and is reported; it does not fail finalization.
    let worktree_removal_error =
        super::worktree::discard_resident_cycle_worktree(rt.base(), run_id);
    let mut finished = json!({
        "task_id": task_id,
        "finalized": true,
        "cycle": live.cycle,
        "synthesized": synthesized,
        "handoff": handoff,
    });
    if let Some(error) = worktree_removal_error {
        finished["worktree_removal_error"] = json!(error);
    }
    Ok(finished)
}

/// Resolve why `cycle` ended without an accepted checkpoint: prefer the
/// persisted checkpoint validation refusal on the run state, fall back to
/// the run's audited checkpoint-tool failure, and otherwise preserve the
/// `unknown:` fallback.
fn resolve_synthesized_checkpoint_error(
    rt: &Stored,
    cycle: &ResidentLiveCycle,
    fallback: &str,
) -> String {
    if let Ok(Some(state)) = crate::app::run::read_run_state(rt, &cycle.run_id)
        && let Some(refusal) = state
            .resident_checkpoint_refusal
            .as_ref()
            .filter(|refusal| refusal.cycle == cycle.cycle)
    {
        return format_checkpoint_refusal_error(refusal);
    }
    if let Ok(events) = rt.stores().host_store().read().and_then(|snapshot| {
        snapshot.audit_event().list(&AuditEventFilter {
            job_run_id: Some(cycle.run_id.clone()),
            limit: 50,
            ..Default::default()
        })
    }) {
        for event in events {
            if !matches!(
                event.status,
                AuditEventStatus::Failure | AuditEventStatus::Denied
            ) {
                continue;
            }
            let is_checkpoint_call = match event.tool_name.as_deref() {
                Some("orbit.resident.checkpoint") => true,
                Some("orbit.task.update") => event
                    .arguments_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                    .and_then(|args| {
                        args.get("comment")
                            .and_then(Value::as_str)
                            .map(is_checkpoint_comment_json)
                    })
                    .unwrap_or(false),
                _ => false,
            };
            if !is_checkpoint_call {
                continue;
            }
            let Some(raw_error) = event.error_message.as_deref() else {
                continue;
            };
            if let Some(refusal) =
                legacy_checkpoint_refusal_from_audit_error_text(&cycle.cycle, raw_error)
            {
                return format_checkpoint_refusal_error(&refusal);
            }
        }
    }
    fallback.to_string()
}

/// Legacy audit-log fallback strictly for historical runs written before
/// `PipelineState.resident_checkpoint_refusal` was persisted as a typed record.
/// Live checkpoint refusals never enter this parser; they carry typed
/// [`OrbitError::ResidentCheckpointRefused`] directly into run state.
fn legacy_checkpoint_refusal_from_audit_error_text(
    cycle: &str,
    raw_error: &str,
) -> Option<ResidentCheckpointRefusal> {
    let trimmed = raw_error.trim();
    let stripped = trimmed
        .strip_prefix("invalid input: ")
        .or_else(|| trimmed.strip_prefix("policy denied: "))
        .unwrap_or(trimmed);
    if stripped.starts_with("resident_cycle_stale:")
        || stripped.starts_with("resident_checkpoint_exists:")
        || stripped == "the resident mandate has ended"
        || stripped == "resident records belong on a resident mandate's assignment task"
        || stripped.starts_with("the mandate is not usable:")
    {
        return None;
    }
    let code = if stripped.starts_with("resident_record_invalid:") {
        ResidentCheckpointRefusalCode::ResidentRecordInvalid
    } else if stripped.starts_with("resident records must be supplied without sensitive text") {
        ResidentCheckpointRefusalCode::ResidentRecordRedactionRefused
    } else {
        ResidentCheckpointRefusalCode::ResidentCheckpointInvalid
    };
    let text = sanitize_refusal_message(stripped);
    let field = legacy_extract_audit_refusal_field(&text);
    Some(ResidentCheckpointRefusal {
        cycle: cycle.to_string(),
        code,
        field,
        message: text,
    })
}

fn legacy_extract_audit_refusal_field(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('`') else {
            break;
        };
        let token = after_start[..end].trim();
        if !token.is_empty() && token != "resident_record_invalid" {
            return Some(token.to_string());
        }
        rest = &after_start[end + 1..];
    }
    if text.contains("action keys must be unique") {
        return Some("actions".to_string());
    }
    if text.contains("decision ids must be unique") {
        return Some("decisions".to_string());
    }
    if text.contains("checkpoint requires a resident.checkpoint record") {
        return Some("kind".to_string());
    }
    if text.contains("record exceeds 64 KiB") {
        return Some("record".to_string());
    }
    None
}

/// Write the `incomplete` checkpoint for `cycle` unless it already has
/// one. Trusted: the cycle is no longer live, so this bypasses the
/// live-cycle admission ordinary checkpoint writes need. Returns whether
/// it wrote one.
pub(crate) fn synthesize_resident_checkpoint(
    rt: &Run,
    task_id: &str,
    cycle: &ResidentLiveCycle,
    error: &str,
    now: Option<DateTime<Utc>>,
) -> Result<bool, OrbitError> {
    let now = now.unwrap_or_else(Utc::now);
    let resolved_error = resolve_synthesized_checkpoint_error(rt.stored(), cycle, error);
    let mut wrote = false;
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(task_id, &mut || {
            let comments = task::get_task_comments(rt.stored(), task_id)?;
            if checkpoints(task_id, &comments)
                .iter()
                .any(|checkpoint| checkpoint.cycle == cycle.cycle)
            {
                return Ok(());
            }
            let history = task::get_task_history(rt.stored(), task_id)?;
            let grant = cycle_grant(&history, &cycle.cycle);
            let mandate = super::resident_mandate_from_artifact(rt, task_id)?
                .map_err(OrbitError::InvalidInput)?;
            let actions = action_rows(&history, &cycle.cycle)
                .into_iter()
                .take(50)
                .map(|row| ResidentCheckpointAction {
                    kind: row.tool,
                    subject: row.subject.unwrap_or_else(|| task_id.to_string()),
                    // A call that started and never reported is in doubt:
                    // recorded failed, and refused if retried.
                    result: row.phase.result().unwrap_or("failed").to_string(),
                    reference: row.reference,
                    key: row.key,
                })
                .collect();
            let digest = grant.as_ref().map_or_else(
                || format!("sha256:{}", "0".repeat(64)),
                |grant| grant.digest.clone(),
            );
            let record = ResidentCheckpoint {
                schema: 1,
                mandate: task_id.to_string(),
                cycle: cycle.cycle.clone(),
                run_id: cycle.run_id.clone(),
                crew: mandate.crew.clone(),
                recovery_of: grant.as_ref().and_then(|grant| grant.recovery_of.clone()),
                wake: ResidentCheckpointWake {
                    reasons: grant
                        .as_ref()
                        .map(|grant| grant.reasons.clone())
                        .filter(|reasons| !reasons.is_empty())
                        .unwrap_or_else(|| vec!["unknown".into()]),
                    digest,
                },
                authority: ResidentCheckpointAuthority {
                    rights: grant.as_ref().map(|g| g.rights.clone()).unwrap_or_default(),
                    observe_only: grant.as_ref().is_none_or(|g| g.observe_only),
                    narrowed_by: grant.as_ref().and_then(|g| g.narrowed_by.clone()),
                },
                actions,
                decisions: Vec::new(),
                consensus_decisions: super::ConsensusReader(rt)
                    .decisions_for_checkpoint(task_id, &cycle.cycle)?,
                requests: Vec::new(),
                costs: Vec::new(),
                notes: String::new(),
                next_wake: ResidentNextWake {
                    reason: "recovery".into(),
                    not_before: now,
                },
                continuity: "off".into(),
                continuity_reason: None,
                outcome: "incomplete".into(),
                probe: mandate.probe,
                error: Some(resolved_error.clone()),
                conversation_ref: None,
            };
            append_system_resident_checkpoint(rt.stored(), task_id, record, now)?;
            wrote = true;
            Ok(())
        })?;
    Ok(wrote)
}

/// Append one system history entry to the assignment.
pub(crate) fn append_resident_history(
    rt: &Stored,
    task_id: &str,
    event: &str,
    note: String,
) -> Result<(), OrbitError> {
    rt.stores().task_records().update(
        task_id,
        TaskRecordUpdateParams {
            actor: "system".into(),
            append_history: vec![
                TaskHistoryEntry::new(Utc::now(), "system", event).with_note(Some(note)),
            ],
            ..Default::default()
        },
    )?;
    Ok(())
}

/// The cycle id a run takes.
pub fn resident_cycle_id(run_id: &str) -> String {
    format!("rcy-{run_id}")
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

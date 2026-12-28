//! Closing a resident cycle: the synthesized `incomplete` checkpoint and the hand-off to review.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::AuditEventFilter;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{
    ResidentCheckpoint, ResidentCheckpointAction, ResidentCheckpointAuthority,
    ResidentCheckpointRefusal, ResidentCheckpointRefusalCode, ResidentCheckpointWake,
    ResidentLiveCycle, ResidentNextWake,
};
use serde_json::{Value, json};

use super::begin::append_system_resident_checkpoint;
use crate::app::notice::resident_cycle_mandate_of_run;
use crate::app::resident::assignment::settle_resident_handoff;
use crate::app::resident::comment::{
    format_checkpoint_refusal_error, is_checkpoint_comment_json, sanitize_refusal_message,
};
use crate::app::resident::control::hand_off_stopped_resident;
use crate::app::resident::cycle::clear_resident_live_cycle;
use crate::app::resident::cycle::live_cycle_from_history;
use crate::app::resident::due::record_resident_wake_settled;
use crate::app::resident::due::{checkpoints, cycle_grant};
use crate::app::resident::guard::action_rows;
use crate::app::resident::resident_mandate_from_artifact;
use crate::app::resident::worktree::discard_resident_cycle_worktree;
use crate::app::run::read_run_state;
use crate::app::task;
use crate::app::task::{TaskRecordUpdateParams, TaskRecords};
use crate::runtime::{Run, Stored};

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
    clear_resident_live_cycle(rt, &task_id, &live.cycle)?;
    // Best-effort: without it the next due check compares against what
    // observe saw, so the cycle's own actions may wake it once more.
    if let Err(error) = record_resident_wake_settled(rt, &task_id, &live.cycle) {
        tracing::warn!(
            task_id = %task_id,
            cycle = %live.cycle,
            %error,
            "resident wake items not settled"
        );
    }
    // The agent handed off, or the mandate was stopped while this cycle ran.
    let handoff = match settle_resident_handoff(rt, &task_id, Utc::now())? {
        Some(handoff) => handoff.outcome,
        None => hand_off_stopped_resident(rt, &task_id)?,
    };
    // The cycle is closed. Git's refusal of a registered worktree, or an
    // unregistered directory this run cannot prove it created, keeps the
    // directory and is reported; it does not fail finalization.
    let worktree_removal_error = discard_resident_cycle_worktree(rt.base(), run_id);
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
    if let Ok(Some(state)) = read_run_state(rt, &cycle.run_id)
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
// compat-until: 2027-01-09 (34eee7f13d, ORB-35373)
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
            let mandate =
                resident_mandate_from_artifact(rt, task_id)?.map_err(OrbitError::InvalidInput)?;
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
                consensus_decisions: Vec::new(),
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

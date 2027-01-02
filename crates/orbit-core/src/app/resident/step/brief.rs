//! The brief a resident cycle's agent reads, and the open requests it carries.

use chrono::{DateTime, Utc};
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::record::Notice;
use orbit_types::task::{TaskComment, TaskHistoryEntry};
use orbit_types::workflow::{
    RESIDENT_BRIEF_CHECKPOINTS, RESIDENT_CHECKPOINT_NOTES_MAX_CHARS, ResidentCheckpoint,
    ResidentComment, ResidentCycleGrant, ResidentMandate,
};
use serde_json::{Value, json};

use super::begin::crew_supports_continuity;
use crate::app::resident::ResidentEffectiveAuthority;
use crate::app::resident::due::resident_notices;
use crate::app::resident::due::resident_wake_tasks;
use crate::app::resident::due::resident_watched_tasks;
use crate::app::resident::due::resumable_conversation;
use crate::app::resident::due::{
    checkpoint_with_time, checkpoints, resident_wake_baseline, started_cycles,
};
use crate::app::resident::guard::action_rows;
use crate::app::resident::notice_brief::brief_notices;
use crate::app::resident::shift_handoff::ShiftHandoffs;
use crate::app::resident::shortfall::ShortfallHolds;
use crate::app::resident::standing_warn::StandingWarns;
use crate::app::resident::wake::ResidentWakeObservation;
use crate::app::resident::would_wake::ConditionWakeBrief;
use crate::app::resident::would_wake::ResidentWouldWake;
use crate::app::resident::would_wake::apply_condition_wakes;
use crate::app::task;
use crate::runtime::Run;

// Bound the history quoted to each cycle; full records remain on their tasks.
const BRIEF_COMMENTS_MAX: usize = 20;

const BRIEF_COMMENT_CHARS: usize = 600;

const BRIEF_REQUESTS_MAX: usize = 20;

pub(super) struct ResidentBriefInput<'a> {
    pub(super) task_id: &'a str,
    pub(super) mandate: &'a ResidentMandate,
    pub(super) effective: &'a ResidentEffectiveAuthority,
    pub(super) grant: &'a ResidentCycleGrant,
    pub(super) history: &'a [TaskHistoryEntry],
    pub(super) notices: Option<&'a [Notice]>,
    pub(super) condition_items: Option<&'a ConditionWakeBrief>,
    pub(super) now: DateTime<Utc>,
}

/// Cycles whose `incomplete` checkpoint core synthesized for a crashed or
/// timed-out run, never written by the cycle's agent or an operator.
///
/// The author label cannot tell the two apart: `system` is also a label a
/// local operator may write under, and every record write stamps the same
/// attribution. What only [`super::synthesize_resident_checkpoint`] produces is a
/// record whose `next_wake.not_before` is the very instant its comment was
/// stamped (`append_system_resident_checkpoint` takes both from one `now`).
/// Every stored format of that record carries it, and a checkpoint admitted
/// through the live-cycle write path takes its comment time from the write.
pub(in crate::app::resident) fn synthesized_cycles(
    task_id: &str,
    comments: &[TaskComment],
) -> std::collections::BTreeSet<String> {
    comments
        .iter()
        .filter(|comment| comment.by == "system")
        .filter_map(|comment| {
            let (at, record) = checkpoint_with_time(task_id, comment)?;
            (record.outcome == "incomplete"
                && record.next_wake.reason == "recovery"
                && record.next_wake.not_before == at)
                .then_some(record.cycle)
        })
        .collect()
}

/// The brief a cycle's agent reads, in the checkpoint contract's order.
pub(super) fn resident_brief(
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
            match resumable_conversation(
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
    let mut eligible_comments: Vec<_> = comments
        .iter()
        .filter(|comment| since.is_none_or(|since| comment.at >= since))
        .filter(|comment| {
            !matches!(
                ResidentComment::parse(&comment.message),
                Ok(ResidentComment::Checkpoint(_) | ResidentComment::Request(_))
            )
        })
        .collect();
    eligible_comments.sort_by_key(|comment| comment.at);
    let comments_total = eligible_comments.len();
    let comments_omitted = comments_total.saturating_sub(BRIEF_COMMENTS_MAX);
    let messages: Vec<Value> = eligible_comments
        .into_iter()
        .skip(comments_omitted)
        .map(|comment| {
            json!({
                "at": comment.at,
                "by": comment.by,
                "message": comment.message.chars().take(BRIEF_COMMENT_CHARS).collect::<String>(),
            })
        })
        .collect();
    let recovered = grant
        .recovery_of
        .as_deref()
        .map(|dead| action_rows(history, dead))
        .unwrap_or_default();
    let mut open_requests =
        resident_open_requests(rt, task_id, mandate, real.last().copied(), &comments)?;
    let mut request_times = resident_request_times(task_id, &comments);
    let mut shift_handoff = None;
    if mandate.seat.is_some() {
        let assignment = task::get_task(rt.stored(), task_id)?;
        if let Some(previous) =
            ShiftHandoffs(rt).previous_shift(&assignment, mandate.seat.as_deref())?
        {
            if since.is_none() {
                let inherited = previous.acted_on();
                let watched_tasks: Vec<_> =
                    resident_wake_tasks(rt.stored(), mandate, None, None, &inherited)?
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
                let previous_comments =
                    task::get_task_comments(rt.stored(), &previous.assignment.id)?;
                request_times.extend(resident_request_times(
                    &previous.assignment.id,
                    &previous_comments,
                ));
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
    // Sort after all sources have contributed. Legacy request comments lack
    // raised_at in their brief entry, so use the comment's timestamp for them.
    // compat-until: 2027-01-17 (a52ccbc915, ORB-38668)
    open_requests.sort_by(|a, b| {
        let priority = |entry: &Value| match entry["state"].as_str() {
            Some("open") => 0,
            Some("answered") => 1,
            _ => 2,
        };
        let raised_at = |entry: &Value| {
            entry["raised_at"]
                .as_str()
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .map(|at| at.with_timezone(&Utc))
                .or_else(|| {
                    entry["decision_request"]
                        .as_str()
                        .and_then(|id| request_times.get(id).copied())
                })
        };
        priority(a)
            .cmp(&priority(b))
            .then_with(|| raised_at(b).cmp(&raised_at(a)))
    });
    let open_requests_total = open_requests.len();
    open_requests.truncate(BRIEF_REQUESTS_MAX);
    let open_requests_omitted = open_requests_total - open_requests.len();
    let resolved_notices;
    let in_scope_notices = match notices {
        Some(notices) => notices,
        None => {
            resolved_notices = resident_notices(rt.stored(), mandate)?;
            &resolved_notices
        }
    };
    // Bound only what the model reads: the standing-warn read below keeps
    // the complete in-scope listing.
    let quoted_notices = brief_notices(in_scope_notices);
    // Core's synthesized `incomplete` checkpoint says nothing about any ask;
    // one the agent wrote itself is an observation and stays in the streak.
    let synthesized = synthesized_cycles(task_id, &comments);
    let observed: Vec<_> = real
        .iter()
        .copied()
        .filter(|checkpoint| !synthesized.contains(checkpoint.cycle.as_str()))
        .collect();
    let warns = StandingWarns(rt);
    let standing_warns = warns.brief_entries(&observed, in_scope_notices)?;
    let open_warns = warns.open_entries(task_id, in_scope_notices)?;
    let shortfall_holds =
        ShortfallHolds(rt).brief_entries(task_id, grant, &observed, in_scope_notices)?;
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
        "authority": grant,
        "checkpoints": recent,
        "earlier_checkpoint_summaries": earlier_checkpoint_summaries,
        "open_requests": open_requests,
        "open_requests_total": open_requests_total,
        "open_requests_omitted": open_requests_omitted,
        "comments_since_last_cycle": messages,
        "comments_since_last_cycle_total": comments_total,
        "comments_since_last_cycle_omitted": comments_omitted,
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
    Ok(brief)
}

fn resident_request_times(
    task_id: &str,
    comments: &[TaskComment],
) -> std::collections::BTreeMap<String, DateTime<Utc>> {
    comments
        .iter()
        .filter_map(|comment| match ResidentComment::parse(&comment.message) {
            Ok(ResidentComment::Request(request)) if request.mandate == task_id => {
                Some((request.decision_request, comment.at))
            }
            _ => None,
        })
        .collect()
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
    let attention = match ResidentWouldWake(rt).qualifying_attention_at(effective, now) {
        Ok(attention) => attention,
        Err(error) => {
            tracing::warn!(
                cycle = %grant.cycle,
                %error,
                "a resumed resident brief could not read qualifying attention"
            );
            return ConditionWakeBrief::default();
        }
    };
    let mut scratch = ResidentWakeObservation::default();
    apply_condition_wakes(
        &attention.items,
        attention.complete,
        previous_baseline.as_ref(),
        now,
        &mut scratch,
    )
}

pub(in crate::app::resident) fn resident_open_requests(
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
    let watched = resident_watched_tasks(rt.stored(), mandate, last_checkpoint)?;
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
        let requests = match task::get_task_decision_requests(rt, &id) {
            Ok(requests) => requests,
            // A request may name a task another workspace holds, or no task.
            Err(
                OrbitError::NotFound {
                    kind: NotFoundKind::Task,
                    ..
                }
                | OrbitError::InvalidInput(_),
            ) => continue,
            Err(error) => return Err(error),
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

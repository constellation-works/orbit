//! Runtime reads of resident mandates and their current state.

use orbit_common::OrbitError;
use orbit_types::record::Notice;
use orbit_types::task::{DecisionRequestState, Task, TaskComment, TaskHistoryEntry};
use orbit_types::workflow::{
    RESIDENT_CYCLE_GRANTED_EVENT, RESIDENT_TAG, ResidentAuthority, ResidentComment,
    ResidentCycleGrant, ResidentMandate, ResidentRight,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::{
    ResidentMandateState, ResidentRoutineStatusPort, ResidentView, control, cycle, due,
    resident_cycle_routine_disabled_reason, resident_mandate_ended, resident_mandate_from_artifact,
    view,
};
use crate::OrbitRuntime;
use crate::app::port::ResidentRoutineStatus;
use crate::app::task;
use crate::app::task::decision_request_json;
use crate::runtime::Base;
use crate::runtime::Stored;

/// Judge mandate bytes the way every mandate read does: the
/// `resident.mandate/v1` field rules, a configured crew, and for a seated
/// mandate, that `rt` is the seat's own workspace (the seat's name is its
/// workspace, so its one-live-mandate rule is judged there). The error is
/// the message `orbit resident show` reports as `mandate_error`, so a
/// form that checks a draft here refuses it with the server's words.
pub fn check_resident_mandate(rt: &OrbitRuntime, bytes: &[u8]) -> Result<ResidentMandate, String> {
    let mandate = ResidentMandate::parse(bytes).map_err(|error| error.to_string())?;
    if rt
        .canonical_crew_name(Some(&mandate.crew))
        .ok()
        .flatten()
        .is_none()
    {
        return Err(format!(
            "mandate crew `{}` is not a configured crew",
            mandate.crew
        ));
    }
    if let Some(seat) = mandate.seat.as_deref() {
        super::seat::ResidentSeats(rt).ensure_seat_is_this_workspace(seat)?;
    }
    Ok(mandate)
}

/// The name of this workspace's resident cycle routine when it is
/// loaded and its versioned `enabled` is false; `None` when it is
/// enabled, missing, or its status cannot be read (a failed lookup
/// never fails the caller's read).
pub(crate) fn resident_cycle_routine_disabled(rt: &OrbitRuntime) -> Option<String> {
    ResidentRoutineStatus(rt).disabled_resident_cycle_routine_name()
}

/// Why an active mandate is stalled, as attention and the reads report
/// it; `None` for any other state. When the workspace's cycle routine
/// is disabled (`cycle_routine_disabled` names it), that is named as
/// the cause, since no cycle can fire until it is enabled — and it
/// stalls the mandate in its own right, even one that checkpointed
/// recently, because no cycle will ever fire for it until the routine
/// is enabled or the mandate is stopped.
pub(crate) fn resident_stall_of(
    rt: &Stored,
    view: &ResidentView,
    now: chrono::DateTime<chrono::Utc>,
    cycle_routine_disabled: Option<&str>,
) -> Result<Option<due::ResidentStall>, OrbitError> {
    let Ok(_) = &view.mandate else {
        return Ok(None);
    };
    if view.state().0 != ResidentMandateState::Active {
        return Ok(None);
    }
    let comments = task::get_task_comments(rt, &view.task.id)?;
    Ok(resident_stall_in(
        rt.base(),
        view,
        &comments,
        now,
        cycle_routine_disabled,
    ))
}

pub(crate) fn resident_view(
    rt: &OrbitRuntime,
    task: Task,
    history: &[TaskHistoryEntry],
) -> Result<ResidentView, OrbitError> {
    let mandate = resident_mandate_from_artifact(rt, &task.id)?;
    let authority = ResidentAuthority::from_history(history);
    let open_requests = view::open_grant_requests(task::get_task_decision_requests(rt, &task.id)?);
    let control = control::resident_control_from_history(history);
    Ok(ResidentView {
        task,
        mandate,
        authority,
        open_requests,
        control,
    })
}

/// [`resident_view`] over records the caller already loaded, so a
/// list read does not re-read each mandate's bundle for its decisions.
pub(crate) fn resident_view_in(
    rt: &OrbitRuntime,
    task: Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(ResidentView, Vec<orbit_types::task::DecisionRequest>), OrbitError> {
    let mandate = resident_mandate_from_artifact(rt, &task.id)?;
    let authority = ResidentAuthority::from_history(history);
    let requests = task::task_decision_requests_in(rt, &task, history, comments, now)?;
    let open_requests = view::open_grant_requests(requests.clone());
    let control = control::resident_control_from_history(history);
    Ok((
        ResidentView {
            task,
            mandate,
            authority,
            open_requests,
            control,
        },
        requests,
    ))
}

pub(crate) fn resident_stall_in(
    _rt: &Base,
    view: &ResidentView,
    comments: &[TaskComment],
    now: chrono::DateTime<chrono::Utc>,
    cycle_routine_disabled: Option<&str>,
) -> Option<due::ResidentStall> {
    let Ok(mandate) = &view.mandate else {
        return None;
    };
    if view.state().0 != ResidentMandateState::Active {
        return None;
    }
    let mut stall = due::resident_stall(&view.task, mandate, comments, now);
    if let (Some(stall), Some(routine_name)) = (&mut stall, cycle_routine_disabled) {
        stall.reason = format!(
            "{}; {}",
            stall.reason,
            resident_cycle_routine_disabled_reason(routine_name)
        );
    }
    if stall.is_none()
        && let Some(routine_name) = cycle_routine_disabled
    {
        let last_checkpoint_at = comments.iter().rev().find_map(|comment| {
            match ResidentComment::parse(&comment.message).ok()? {
                ResidentComment::Checkpoint(record) if record.mandate == view.task.id.as_str() => {
                    Some(comment.at)
                }
                _ => None,
            }
        });
        stall = Some(due::ResidentStall {
            reason: resident_cycle_routine_disabled_reason(routine_name),
            since: last_checkpoint_at.unwrap_or(view.task.created_at),
            last_checkpoint_at,
        });
    }
    stall
}

/// The mandate's status line as the reads report it: the title and body
/// of its notice, when it was last posted, when it lapses, and `stale`
/// once it has lapsed or been closed. `null` before the first line, or
/// when the notices cannot be read.
fn resident_status_line_json(rt: &Stored, task_id: &str) -> Value {
    match crate::app::notice::resident_status_line(rt, task_id) {
        Ok(Some(notice)) => status_line_notice_json(&notice),
        Ok(None) => Value::Null,
        Err(error) => {
            tracing::warn!(task = task_id, %error, "failed to read a resident's status line");
            Value::Null
        }
    }
}

/// `orbit.resident.show`: the mandate, its effective authority, the
/// authority record with its grant history, open grant requests, live
/// cycle, latest parsed checkpoint and the mandate's state. Accepts either
/// a mandate task id or a configured seat name.
pub fn show_resident_mandate(rt: &OrbitRuntime, task_id: &str) -> Result<Value, OrbitError> {
    super::seat::ResidentSeats(rt).finish_pending_seat_control()?;
    let target = task_id.trim();
    let now = chrono::Utc::now();
    let row = match task::get_task_row(rt.stored(), target) {
        Ok(row) => row,
        Err(error @ (OrbitError::NotFound { .. } | OrbitError::InvalidInput(_))) => {
            if let Some((seat_rt, seat, settings)) =
                super::seat::ResidentSeats(rt).resolve_seat_target(target)?
            {
                return super::seat::ResidentSeats(&seat_rt).show_seat(
                    &seat,
                    settings.keeper_enabled,
                    now,
                );
            }
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    let (view, _requests) = resident_view_in(rt, row.task, &row.history, &row.comments, now)?;
    let cycle_routine_disabled = resident_cycle_routine_disabled(rt);
    let stall = resident_stall_in(
        rt.base(),
        &view,
        &row.comments,
        now,
        cycle_routine_disabled.as_deref(),
    );
    let status_line = resident_status_line_json(rt.stored(), &view.task.id);
    let mut shown = resident_show_json(
        &view,
        &row.comments,
        &row.history,
        stall,
        cycle_routine_disabled,
        status_line,
        now,
    )?;
    if let Some(seat_name) = view
        .mandate
        .as_ref()
        .ok()
        .and_then(|mandate| mandate.seat.as_deref())
        && let Some(seat_status) = super::seat::ResidentSeats(rt).workspace_seat_status(now)?
        && seat_status.seat == seat_name
    {
        shown["seat_status"] = json!(seat_status);
    }
    shown["would_wake"] = match super::would_wake::ResidentWouldWake(rt).summary(&view.task.id) {
        Ok(summary) => summary,
        Err(error) => {
            tracing::warn!(
                task = %view.task.id,
                %error,
                "failed to read resident would-wake summary"
            );
            json!({ "count": 0, "recent": [] })
        }
    };
    Ok(shown)
}

/// Every valid mandate as [`show_resident_mandate`] reports it,
/// plus the card reads (`goal`, `open_decisions`, `cycle_authority`), in
/// one pass: one bundle read and one notice scan per list, not per card
/// phase. `resident`-tagged tasks without a valid `resident/mandate.json`
/// artifact are omitted.
pub fn list_resident_mandate_cards(
    rt: &OrbitRuntime,
    include_ended: bool,
) -> Result<Vec<Value>, OrbitError> {
    super::seat::ResidentSeats(rt).finish_pending_seat_control()?;
    let now = chrono::Utc::now();
    let cycle_routine_disabled = ResidentRoutineStatus(rt).disabled_resident_cycle_for_cards();
    let mut tasks: Vec<Task> = Vec::new();
    for task in list_resident_task_metadata(rt.stored())? {
        if !task.tags.iter().any(|tag| tag == RESIDENT_TAG) {
            continue;
        }
        if !include_ended && resident_mandate_ended(task.status) {
            continue;
        }
        tasks.push(task);
    }
    let ids: Vec<String> = tasks.iter().map(|task| task.id.clone()).collect();
    let status_lines =
        crate::app::notice::resident_status_lines(rt.stored(), &ids).unwrap_or_else(|error| {
            tracing::warn!(%error, "resident cards could not read status lines");
            Default::default()
        });
    struct Card {
        shown: Value,
        task_id: String,
        history: Vec<TaskHistoryEntry>,
        requests: Vec<orbit_types::task::DecisionRequest>,
    }
    let mut cards: Vec<Card> = Vec::new();
    let mut requests_by_task: BTreeMap<String, Vec<orbit_types::task::DecisionRequest>> =
        BTreeMap::new();
    for task in tasks {
        let task_id = task.id.clone();
        let row = match task::get_task_row(rt.stored(), &task_id) {
            Ok(row) => row,
            Err(error) => {
                tracing::warn!(%error, %task_id, "resident card skipped an unreadable mandate");
                continue;
            }
        };
        let (view, requests) = resident_view_in(rt, row.task, &row.history, &row.comments, now)?;
        if view.mandate.is_err() {
            continue;
        }
        let stall = resident_stall_in(
            rt.base(),
            &view,
            &row.comments,
            now,
            cycle_routine_disabled.as_deref(),
        );
        let status_line = status_lines
            .get(&task_id)
            .map_or(Value::Null, status_line_notice_json);
        let mut shown = resident_show_json(
            &view,
            &row.comments,
            &row.history,
            stall,
            cycle_routine_disabled.clone(),
            status_line,
            now,
        )?;
        shown["goal"] = view
            .mandate
            .as_ref()
            .ok()
            .map_or(Value::Null, |mandate| json!(mandate.goal.clone()));
        requests_by_task.insert(task_id.clone(), requests.clone());
        cards.push(Card {
            shown,
            task_id,
            history: row.history.clone(),
            requests,
        });
    }
    // Checkpoint decisions that live on other tasks, each read once. The
    // cards' own requests and these never share a task id, so one map
    // answers every lookup.
    let mut extra: BTreeMap<String, Vec<orbit_types::task::DecisionRequest>> = BTreeMap::new();
    for card in &cards {
        for other in checkpoint_other_tasks(&card.shown, &card.task_id) {
            if requests_by_task.contains_key(&other) || extra.contains_key(&other) {
                continue;
            }
            match task::get_task_decision_requests(rt, &other) {
                Ok(found) => {
                    extra.insert(other, found);
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        task = %other,
                        "resident card could not read a checkpoint decision"
                    );
                    extra.insert(other, Vec::new());
                }
            }
        }
    }
    requests_by_task.extend(extra);
    let mut mandates = Vec::new();
    for card in cards {
        let mut shown = card.shown;
        shown["open_decisions"] =
            open_decisions_json_for(&card.requests, &shown, &card.task_id, &requests_by_task);
        shown["cycle_authority"] = cycle_authority_json_for(&shown, &card.history);
        mandates.push(shown);
    }
    Ok(mandates)
}

/// Attach the card's `open_decisions` and `cycle_authority` to one
/// mandate's show payload, as `GET /api/residents/<id>` serves it. The
/// list card gets the same two fields from
/// [`list_resident_mandate_cards`], through the same projections.
/// A failed read degrades only its field to `null` with a warning, so the
/// card can fall back to the grant requests the show payload already carries.
pub fn attach_resident_card_fields(rt: &OrbitRuntime, shown: &mut Value) {
    if !shown.is_object() {
        return;
    }
    let Some(task_id) = shown
        .get("task_id")
        .and_then(Value::as_str)
        .filter(|task_id| !task_id.is_empty())
        .map(str::to_owned)
    else {
        return;
    };
    let open_decisions = card_open_decisions(rt, &task_id, shown);
    let cycle_authority = card_cycle_authority(rt.stored(), &task_id, shown);
    shown["open_decisions"] = open_decisions;
    shown["cycle_authority"] = cycle_authority;
}

/// The single card's `open_decisions`. A failed read of the mandate's own
/// decisions is `null`; a failed read of another task's checkpoint decision
/// drops only that task's entries.
fn card_open_decisions(rt: &OrbitRuntime, task_id: &str, shown: &Value) -> Value {
    let own = match task::list_decision_requests(rt, None, Some(task_id), false) {
        Ok(own) => own,
        Err(error) => {
            tracing::warn!(%error, %task_id, "resident card could not list open decisions");
            return Value::Null;
        }
    };
    let mut others: BTreeMap<String, Vec<orbit_types::task::DecisionRequest>> = BTreeMap::new();
    for other in checkpoint_other_tasks(shown, task_id) {
        match task::list_decision_requests(rt, None, Some(&other), false) {
            Ok(found) => {
                others.insert(other, found);
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    task = %other,
                    "resident card could not read a checkpoint decision"
                );
                others.insert(other, Vec::new());
            }
        }
    }
    open_decisions_json_for(&own, shown, task_id, &others)
}

/// The single card's `cycle_authority`. The history is read only when the
/// card names a cycle; a failed read is `null`.
fn card_cycle_authority(rt: &Stored, task_id: &str, shown: &Value) -> Value {
    if card_cycle_target(shown).is_none() {
        return Value::Null;
    }
    match task::get_task_history(rt, task_id) {
        Ok(history) => cycle_authority_json_for(shown, &history),
        Err(error) => {
            tracing::warn!(%error, %task_id, "resident card could not read cycle authority");
            Value::Null
        }
    }
}

/// The tasks tagged `resident`, newest first, selected from the task
/// index by tag. On a large workspace the full metadata listing was
/// most of a resident list read (ORB-26324), and only the mandates are
/// needed. Callers still keep only the exact tag.
pub(super) fn list_resident_task_metadata(rt: &Stored) -> Result<Vec<Task>, OrbitError> {
    task::list_task_metadata_with_any_tag(rt, &BTreeSet::from([RESIDENT_TAG.to_string()]))
}

/// `orbit.resident.list`: every task tagged `resident` with a valid
/// `resident/mandate.json` artifact, ended ones only with `include_ended`,
/// plus this workspace's configured seat status when present.
pub fn list_resident_mandates(rt: &OrbitRuntime, include_ended: bool) -> Result<Value, OrbitError> {
    super::seat::ResidentSeats(rt).finish_pending_seat_control()?;
    let now = chrono::Utc::now();
    let cycle_routine_disabled = resident_cycle_routine_disabled(rt);
    let mut rows = Vec::new();
    for task in list_resident_task_metadata(rt.stored())? {
        if !task.tags.iter().any(|tag| tag == RESIDENT_TAG) {
            continue;
        }
        if !include_ended && resident_mandate_ended(task.status) {
            continue;
        }
        let row = task::get_task_row(rt.stored(), &task.id)?;
        let (view, _requests) = resident_view_in(rt, row.task, &row.history, &row.comments, now)?;
        if view.mandate.is_err() {
            continue;
        }
        let (state, reason) = view.state();
        let stall = resident_stall_in(
            rt.base(),
            &view,
            &row.comments,
            now,
            cycle_routine_disabled.as_deref(),
        );
        let effective = view.effective();
        let mandate = view.mandate.as_ref().ok();
        rows.push(json!({
            "task_id": view.task.id,
            "seat": mandate.and_then(|mandate| mandate.seat.clone()),
            "title": view.task.title,
            "status": view.task.status,
            "state": state,
            "state_reason": reason,
            "goal": mandate.map(|mandate| mandate.goal.clone()),
            "deadline": mandate.and_then(|mandate| mandate.deadline),
            "rights": effective.rights,
            "workspaces": effective.workspaces,
            "authority_revision": view.authority.as_ref().ok().map(|authority| authority.revision),
            "open_requests": view.open_requests.len(),
            "cycle_routine_disabled": cycle_routine_disabled.is_some(),
            "cycle_routine_name": cycle_routine_disabled,
            "stalled": stall.is_some(),
            "stalled_reason": stall.map(|stall| stall.reason),
        }));
    }
    let seats: Vec<Value> = super::seat::ResidentSeats(rt)
        .workspace_seat_status(now)?
        .into_iter()
        .map(|seat| json!(seat))
        .collect();
    Ok(json!({ "count": rows.len(), "mandates": rows, "seats": seats }))
}

fn status_line_notice_json(notice: &Notice) -> Value {
    json!({
        "notice_id": notice.id,
        "title": notice.title,
        "body": notice.body,
        "posted_at": notice.updated_at,
        "expires_at": notice.expires_at,
        "status": notice.status,
        "stale": notice.status != orbit_types::record::EffectiveStatus::Open,
    })
}

// The first ending event in the current terminal spell is the stop time.
// A later archive of an already stopped mandate does not stop it again.
fn resident_ended_at(
    view: &ResidentView,
    history: &[TaskHistoryEntry],
) -> Option<chrono::DateTime<chrono::Utc>> {
    if view.state().0 != ResidentMandateState::Ended {
        return None;
    }
    let stop_at = view.control.as_ref().ok().and_then(|control| {
        control.last.as_ref().and_then(|(entry, at)| {
            (entry.action == control::ResidentControlAction::Stop).then_some(*at)
        })
    });
    let mut terminal_at = None;
    for entry in history {
        if let Some(to) = entry.to_status {
            if resident_mandate_ended(to) {
                if terminal_at.is_none() {
                    terminal_at = Some(entry.at);
                }
            } else {
                terminal_at = None;
            }
        }
    }
    match (stop_at, terminal_at) {
        (Some(stop), Some(terminal)) => Some(stop.min(terminal)),
        (Some(at), None) | (None, Some(at)) => Some(at),
        (None, None) => None,
    }
}

fn resident_show_json(
    view: &ResidentView,
    comments: &[TaskComment],
    history: &[TaskHistoryEntry],
    stall: Option<due::ResidentStall>,
    cycle_routine_disabled: Option<String>,
    status_line: Value,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Value, OrbitError> {
    let latest_checkpoint_pair = comments.iter().rev().find_map(|comment| {
        match ResidentComment::parse(&comment.message).ok()? {
            ResidentComment::Checkpoint(record) if record.mandate == view.task.id.as_str() => {
                Some((
                    view::to_json(&ResidentComment::Checkpoint(record)),
                    comment.at,
                ))
            }
            _ => None,
        }
    });
    let latest_checkpoint_at = latest_checkpoint_pair.as_ref().map(|(_, at)| at.to_owned());
    let latest_checkpoint = latest_checkpoint_pair.map(|(checkpoint, _)| checkpoint);
    let live_cycle = cycle::live_cycle_from_history(history)?.filter(|live| live.expires_at > now);
    let (state, reason) = view.state();
    let mut value = json!({
        "task_id": view.task.id,
        "seat": view.mandate.as_ref().ok().and_then(|mandate| mandate.seat.clone()),
        "control": view::control_json(view),
        "cycle_routine_disabled": cycle_routine_disabled.is_some(),
        "cycle_routine_name": cycle_routine_disabled,
        "stalled": stall.is_some(),
        "stalled_reason": stall.map(|stall| stall.reason),
        "title": view.task.title,
        "status": view.task.status,
        "latest_checkpoint": latest_checkpoint,
        "latest_checkpoint_at": latest_checkpoint_at,
        "status_line": status_line,
        "live_cycle": live_cycle,
        "state": state,
        "ended_at": resident_ended_at(view, history),
        "mandate": view.mandate.as_ref().ok().map(view::to_json),
        "effective_authority": view::to_json(&view.effective()),
        "authority": view.authority.as_ref().ok().map(view::to_json),
        "open_requests": view
            .open_requests
            .iter()
            .map(decision_request_json)
            .collect::<Vec<_>>(),
    });
    if let Some(reason) = reason {
        value["state_reason"] = json!(reason);
    }
    if let Err(error) = &view.mandate {
        value["mandate_error"] = json!(error);
    }
    if let Err(error) = &view.authority {
        value["authority_error"] = json!(format!("authority_unavailable: {error}"));
    }
    Ok(value)
}

fn checkpoint_other_tasks(shown: &Value, task_id: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some(rows) = shown
        .get("latest_checkpoint")
        .and_then(|checkpoint| checkpoint.get("requests"))
        .and_then(Value::as_array)
    else {
        return out;
    };
    for row in rows {
        if row
            .get("decision_request")
            .and_then(Value::as_str)
            .is_none_or(|id| id.is_empty())
        {
            continue;
        }
        if let Some(other) = row
            .get("task")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && *id != task_id)
            && !out.iter().any(|id: &String| id == other)
        {
            out.push(other.to_string());
        }
    }
    out
}

/// The card's `open_decisions`: the mandate's own open decisions, then the
/// open checkpoint decisions that live on other tasks. Each group is sorted by
/// `(raised_at, id)`, and an id appears once. `others` maps task ids to their
/// decision requests; the mandate's own task is never looked up there.
fn open_decisions_json_for(
    own: &[orbit_types::task::DecisionRequest],
    shown: &Value,
    task_id: &str,
    others: &BTreeMap<String, Vec<orbit_types::task::DecisionRequest>>,
) -> Value {
    let mut seen = BTreeSet::new();
    let mut values = Vec::new();
    let mut open: Vec<_> = own
        .iter()
        .filter(|request| request.state == DecisionRequestState::Open)
        .collect();
    open.sort_by(|a, b| (a.raised_at, &a.id).cmp(&(b.raised_at, &b.id)));
    for request in open {
        if seen.insert(request.id.clone()) {
            push_card_decision(&mut values, request);
        }
    }
    // Checkpoint decisions on other tasks, grouped by task.
    let mut wanted: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Some(rows) = shown
        .get("latest_checkpoint")
        .and_then(|checkpoint| checkpoint.get("requests"))
        .and_then(Value::as_array)
    {
        for row in rows {
            let Some(decision_id) = row
                .get("decision_request")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            let Some(other_task) = row
                .get("task")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty() && *id != task_id)
            else {
                continue;
            };
            if seen.contains(decision_id) {
                continue;
            }
            let ids = wanted.entry(other_task.to_string()).or_default();
            if !ids.iter().any(|id| id == decision_id) {
                ids.push(decision_id.to_string());
            }
        }
    }
    for (other_task, decision_ids) in &wanted {
        let Some(found) = others.get(other_task) else {
            continue;
        };
        // The card lists open decisions only; a checkpoint request that has
        // since closed must not reappear on it.
        let mut matched: Vec<_> = found
            .iter()
            .filter(|request| {
                request.state == DecisionRequestState::Open
                    && decision_ids.iter().any(|id| id == &request.id)
            })
            .collect();
        matched.sort_by(|a, b| (a.raised_at, &a.id).cmp(&(b.raised_at, &b.id)));
        for request in matched {
            if seen.insert(request.id.clone()) {
                push_card_decision(&mut values, request);
            }
        }
    }
    Value::Array(values)
}

/// Push one decision as the card renders it. A decision that cannot be
/// serialized is skipped with a warning, so `open_decisions` never holds a
/// stray `null`.
fn push_card_decision(values: &mut Vec<Value>, request: &orbit_types::task::DecisionRequest) {
    match serde_json::to_value(request) {
        Ok(value) => values.push(value),
        Err(error) => {
            tracing::warn!(
                %error,
                decision = %request.id,
                "resident card skipped a decision it could not render"
            );
        }
    }
}

/// The cycle a card's `cycle_authority` describes: the live cycle when one is
/// running (`true`), otherwise the latest checkpoint's cycle (`false`).
fn card_cycle_target(shown: &Value) -> Option<(String, bool)> {
    if let Some(cycle) = shown
        .get("live_cycle")
        .and_then(|live| live.get("cycle"))
        .and_then(Value::as_str)
        .filter(|cycle| !cycle.is_empty())
    {
        return Some((cycle.to_string(), true));
    }
    let cycle = shown
        .get("latest_checkpoint")
        .and_then(|checkpoint| checkpoint.get("cycle"))
        .and_then(Value::as_str)
        .filter(|cycle| !cycle.is_empty())?;
    Some((cycle.to_string(), false))
}

fn cycle_authority_json_for(shown: &Value, history: &[TaskHistoryEntry]) -> Value {
    let Some((target, live)) = card_cycle_target(shown) else {
        return Value::Null;
    };
    if let Some(grant) = history.iter().rev().find_map(|entry| {
        if entry.event != RESIDENT_CYCLE_GRANTED_EVENT {
            return None;
        }
        let grant = serde_json::from_str::<ResidentCycleGrant>(entry.note.as_deref()?).ok()?;
        (grant.cycle == target).then_some(grant)
    }) {
        let rights: Vec<&str> = grant
            .rights
            .iter()
            .copied()
            .map(ResidentRight::as_str)
            .collect();
        let mut body = Map::new();
        body.insert("cycle".into(), json!(grant.cycle));
        body.insert("live".into(), json!(live));
        body.insert("rights".into(), json!(rights));
        body.insert("workspaces".into(), json!(grant.workspaces));
        body.insert("observe_only".into(), json!(grant.observe_only));
        if let Some(narrowed_by) = &grant.narrowed_by {
            body.insert("narrowed_by".into(), json!(narrowed_by));
        }
        return Value::Object(body);
    }
    if live {
        return Value::Null;
    }
    let Some(checkpoint) = shown.get("latest_checkpoint") else {
        return Value::Null;
    };
    if checkpoint.get("cycle").and_then(Value::as_str) != Some(target.as_str()) {
        return Value::Null;
    }
    let Some(authority) = checkpoint
        .get("authority")
        .filter(|value| value.is_object())
    else {
        return Value::Null;
    };
    let rights = authority
        .get("rights")
        .filter(|value| value.is_array())
        .cloned()
        .unwrap_or_else(|| json!([]));
    let mut body = Map::new();
    body.insert("cycle".into(), json!(target));
    body.insert("live".into(), json!(false));
    body.insert("rights".into(), rights);
    body.insert(
        "observe_only".into(),
        json!(
            authority
                .get("observe_only")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        ),
    );
    if let Some(narrowed_by) = authority.get("narrowed_by").and_then(Value::as_str) {
        body.insert("narrowed_by".into(), json!(narrowed_by));
    }
    body.insert("reported".into(), json!(true));
    Value::Object(body)
}

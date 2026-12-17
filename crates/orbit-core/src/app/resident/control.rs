//! The manager channel's writes: `orbit.resident.control` changes whether a
//! mandate fires, and `orbit.resident.relay` puts a human's words in front of
//! it verbatim.
//!
//! Control state lives in the assignment's history as
//! `resident_control` entries, each naming the action, the state it left,
//! the caller and the reason. Every action narrows or restores firing under
//! the existing authority; none can widen it. `resume`, `release` and `wake`
//! make the mandate due on the next tick (the cadence floor still applies),
//! and a relay is a wake event because its comment changes the wake digest.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    RESIDENT_TAG, ResidentAnswer, ResidentAnswerRelay, ResidentAnswerSource, ResidentComment,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::cycle::live_cycle_from_history;
use super::due::checkpoints;
use super::{ResidentMandateState, resident_mandate_ended, resident_mandate_from_artifact};
use crate::app::task;
use crate::app::task::{TaskNoticePort, TaskRecordUpdateParams, TaskRecords, TaskUpdateParams};
use crate::runtime::Run;
use crate::runtime::Stored;

/// History event recording one control action on a mandate.
pub(crate) const RESIDENT_CONTROL_EVENT: &str = "resident_control";

/// Longest relayed quote, in characters.
const RELAY_MAX_QUOTE_CHARS: usize = 4000;

/// One control action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResidentControlAction {
    /// Stop new cycles until `resume`.
    Pause,
    /// Restore firing after `pause`.
    Resume,
    /// End the mandate; the assignment moves to review once no cycle is live.
    Stop,
    /// Make an active mandate due on the next tick despite its heartbeat.
    Wake,
    /// A person takes over: nothing fires until `release`.
    Takeover,
    /// Hand the mandate back after `takeover`.
    Release,
}

impl ResidentControlAction {
    /// Parse a wire name.
    pub fn parse(name: &str) -> Option<Self> {
        serde_json::from_value(Value::String(name.trim().to_string())).ok()
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Stop => "stop",
            Self::Wake => "wake",
            Self::Takeover => "takeover",
            Self::Release => "release",
        }
    }

    /// Whether the action makes the mandate due on the next tick.
    fn wakes(self) -> bool {
        matches!(self, Self::Resume | Self::Wake | Self::Release)
    }
}

/// Whether a mandate may fire, as its control actions left it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResidentControlState {
    /// Fires when due.
    #[default]
    Active,
    /// Paused: no new cycle.
    Paused,
    /// Taken over by a person: no cycle fires.
    TakenOver,
    /// Stopped: the mandate has ended.
    Ended,
}

impl ResidentControlState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::TakenOver => "taken_over",
            Self::Ended => "ended",
        }
    }
}

/// Why a `resident_control` stop ended a mandate automatically, when it was
/// not an operator or manager stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResidentStopCause {
    /// The mandate passed its configured deadline.
    Deadline,
}

/// One `resident_control` history entry's note.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ResidentControlEntry {
    pub(crate) action: ResidentControlAction,
    pub(crate) state: ResidentControlState,
    pub(crate) reason: String,
    pub(crate) by: String,
    /// The process actor was explicitly typed as human when this entry was
    /// written. Older history and system-authored controls default to false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) human_actor: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) status_request: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) by_session: Option<String>,
    /// Seat-control decision that wrote this entry. A replay of that decision
    /// appends nothing when the id is already in history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) decision_id: Option<String>,
    /// Typed cause when an automated system action stopped the mandate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) stop_cause: Option<ResidentStopCause>,
}

/// The folded control record.
#[derive(Debug, Clone, Default)]
pub(crate) struct ResidentControl {
    pub(crate) state: ResidentControlState,
    /// The latest entry and when it was written.
    pub(crate) last: Option<(ResidentControlEntry, DateTime<Utc>)>,
    /// The latest waking action (`resume`, `wake`, `release`) and its time.
    pub(crate) last_wake: Option<(ResidentControlEntry, DateTime<Utc>)>,
    /// The latest waking action that requested a status checkpoint, and
    /// its time. Retained separately from `last_wake` so a later waking
    /// action without the flag does not overwrite an unconsumed request.
    pub(crate) last_status_request_wake: Option<(ResidentControlEntry, DateTime<Utc>)>,
}

impl ResidentControl {
    /// The waking action written after `since` (the last cycle start), if
    /// one is pending: the next cycle consumes it.
    pub(crate) fn pending_wake(
        &self,
        since: Option<DateTime<Utc>>,
    ) -> Option<&(ResidentControlEntry, DateTime<Utc>)> {
        self.last_wake
            .as_ref()
            .filter(|(_, at)| since.is_none_or(|since| *at > since))
    }

    /// Whether a status request written after `since` (the last cycle
    /// start) is still pending: the next cycle consumes it, so a request
    /// at or before `since` no longer counts.
    pub(crate) fn pending_status_request(&self, since: Option<DateTime<Utc>>) -> bool {
        self.last_status_request_wake
            .as_ref()
            .is_some_and(|(_, at)| since.is_none_or(|since| *at > since))
    }
}

/// Who a manager-channel write is from, as the tool layer knows it.
#[derive(Debug, Clone, Default)]
pub struct ResidentChannelCaller {
    /// Agent identity the call carried.
    pub agent: Option<String>,
    /// Model the call carried.
    pub model: Option<String>,
    /// Orchestrator crew the session acts for.
    pub orchestrator: Option<String>,
}

/// One `orbit.resident.control` call.
#[derive(Debug, Clone)]
pub struct ResidentControlParams {
    /// The mandate's assignment task.
    pub task_id: String,
    /// What to do.
    pub action: ResidentControlAction,
    /// Why, recorded with the action.
    pub reason: String,
    /// With `wake`: the cycle checkpoints even when idle.
    pub status_request: bool,
    /// The session acting or taking over.
    pub by_session: Option<String>,
}

/// One `orbit.resident.relay` call.
#[derive(Debug, Clone)]
pub struct ResidentRelayParams {
    /// The mandate's assignment task.
    pub task_id: String,
    /// The human's words, verbatim.
    pub quote: String,
    /// Where the words came from.
    pub source: Value,
    /// The resident request or decision request this answers.
    pub request_id: Option<String>,
    /// The resident decision this direction reverses.
    pub reverses: Option<String>,
}

/// A seat-control decision's mandate write, replayed with the writer and
/// time recorded when the decision was committed.
pub(crate) struct RecordedMandateControl {
    pub(crate) task_id: String,
    pub(crate) action: ResidentControlAction,
    pub(crate) reason: String,
    pub(crate) writer: String,
    pub(crate) human_actor: bool,
    pub(crate) by_session: Option<String>,
    pub(crate) decision_id: String,
    pub(crate) at: DateTime<Utc>,
}

impl super::seat::ResidentSeats<'_> {
    /// Append the mandate history for `recorded` when that decision id is not
    /// already present. A second call updates nothing except the status line,
    /// which is replaced with the same control either way.
    ///
    /// Returns the mandate state the history already holds when a direct
    /// control written after the decision overtook it, so the caller settles
    /// the seat to that state; `None` when the decision's own entry stands.
    pub(super) fn replay_recorded_mandate(
        &self,
        recorded: &RecordedMandateControl,
    ) -> Result<Option<ResidentControlState>, OrbitError> {
        let rt = self.0;
        let mut entry_for_line = None;
        let mut overtaken = None;
        rt.stored()
            .stores()
            .tasks()
            .with_task_write_lock(&recorded.task_id, &mut || {
                let history = task::get_task_history(rt.stored(), &recorded.task_id)?;
                let task = task::get_task(rt.stored(), &recorded.task_id)?;
                let control =
                    resident_control_from_history(&history).map_err(OrbitError::Execution)?;
                let from = if resident_mandate_ended(task.status) {
                    ResidentControlState::Ended
                } else {
                    control.state
                };
                if let Some((index, existing)) =
                    control_entry_for_decision(&history, &recorded.decision_id)?
                {
                    // A direct state control appended after this decision's
                    // history entry overtakes it: settle the seat to the newer
                    // mandate state without overwriting the newer status line.
                    if has_state_control(&history[index + 1..])? {
                        overtaken = Some(from);
                    } else if !resident_mandate_ended(task.status) {
                        entry_for_line = Some(existing);
                    }
                    return Ok(());
                }
                // A direct control written after the decision committed is
                // newer, whatever state it left: appending the older entry
                // would fold over it, even when the states happen to allow it
                // (a direct resume then pause leaves the mandate paused again).
                if newer_state_control_after(&history, recorded.at)? {
                    overtaken = Some(from);
                    return Ok(());
                }
                // A direct mandate control or task completion can overtake a
                // committed seat decision before its history is appended. The
                // seat effect still belongs to the decision, but replay must
                // not undo or duplicate the newer mandate state.
                if matches!(
                    (recorded.action, from),
                    (
                        ResidentControlAction::Pause,
                        ResidentControlState::Paused
                            | ResidentControlState::Ended
                            | ResidentControlState::TakenOver
                    ) | (
                        ResidentControlAction::Resume,
                        ResidentControlState::Active
                            | ResidentControlState::Ended
                            | ResidentControlState::TakenOver
                    )
                ) {
                    return Ok(());
                }
                let to = transition(recorded.action, from).map_err(|reason| {
                    OrbitError::Execution(format!(
                        "resident seat control {} cannot replay: {reason}",
                        recorded.decision_id
                    ))
                })?;
                let entry = ResidentControlEntry {
                    action: recorded.action,
                    state: to,
                    reason: recorded.reason.clone(),
                    by: recorded.writer.clone(),
                    human_actor: recorded.human_actor,
                    status_request: false,
                    by_session: recorded.by_session.clone(),
                    decision_id: Some(recorded.decision_id.clone()),
                    stop_cause: None,
                };
                let note = serde_json::to_string(&entry).map_err(|error| {
                    OrbitError::Execution(format!("serialize control: {error}"))
                })?;
                rt.stored().stores().task_records().update(
                    &recorded.task_id,
                    TaskRecordUpdateParams {
                        actor: recorded.writer.clone(),
                        append_history: vec![
                            TaskHistoryEntry::new(
                                recorded.at,
                                recorded.writer.clone(),
                                RESIDENT_CONTROL_EVENT,
                            )
                            .with_note(Some(note)),
                        ],
                        ..Default::default()
                    },
                )?;
                entry_for_line = Some(entry);
                Ok(())
            })?;
        if let Some(entry) = entry_for_line {
            leave_resident_control_line(rt, &recorded.task_id, &entry);
        }
        Ok(overtaken)
    }
}

/// The session a control records: the id trimmed, or none when blank.
fn recorded_session(by_session: Option<&str>) -> Option<&str> {
    by_session
        .map(str::trim)
        .filter(|session| !session.is_empty())
}

/// Read current manager control, rather than the admitted cycle's
/// frozen grant. Callers coupling this to a write hold the task lock.
pub(crate) fn resident_control_state(
    rt: &Stored,
    task_id: &str,
) -> Result<ResidentControlState, OrbitError> {
    let history = task::get_task_history(rt, task_id)?;
    resident_control_from_history(&history)
        .map(|control| control.state)
        .map_err(OrbitError::Execution)
}

/// `orbit.resident.control`: pause, resume, stop, wake, take over or
/// release a mandate. Each action is one history entry with the caller.
pub fn control_resident(
    rt: &Run,
    caller: &ResidentChannelCaller,
    params: ResidentControlParams,
) -> Result<Value, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let reason = params.reason.trim().to_string();
    if reason.is_empty() {
        return Err(invalid("`reason` must not be empty"));
    }
    if params.status_request && params.action != ResidentControlAction::Wake {
        return Err(invalid("`status_request` applies only to `wake`"));
    }
    let task_id = params.task_id.trim().to_string();
    if matches!(
        task::get_task(rt.stored(), &task_id),
        Err(OrbitError::NotFound { .. } | OrbitError::InvalidInput(_))
    ) && let Some((seat_rt, seat, _settings)) =
        super::seat::ResidentSeats(rt).resolve_seat_target(&task_id)?
    {
        let by_session = recorded_session(params.by_session.as_deref());
        return match params.action {
            ResidentControlAction::Pause => {
                super::seat::ResidentSeats(&seat_rt).pause_seat(caller, &seat, &reason, by_session)
            }
            ResidentControlAction::Resume => {
                super::seat::ResidentSeats(&seat_rt).resume_seat(caller, &seat, &reason, by_session)
            }
            other => Err(invalid(format!(
                "only `pause` and `resume` accept a seat (`{}`); pass a mandate task id for `{}`",
                seat.seat,
                other.as_str()
            ))),
        };
    }
    let writer = rt
        .base()
        .actor()
        .resolve_write_label(caller.agent.as_deref(), caller.model.as_deref())?;
    let mut written = None;
    rt.stored().stores()
            .tasks()
            .with_task_write_lock(&task_id, &mut || {
                let task = task::get_task(rt.stored(), &task_id)?;
                if !task.tags.iter().any(|tag| tag == RESIDENT_TAG) {
                    return Err(invalid(format!(
                        "task {task_id} is not a resident mandate: tag it `{RESIDENT_TAG}`"
                    )));
                }
                let history = task::get_task_history(rt.stored(), &task_id)?;
                let control =
                    resident_control_from_history(&history).map_err(OrbitError::Execution)?;
                let from = if resident_mandate_ended(task.status) {
                    ResidentControlState::Ended
                } else {
                    control.state
                };
                if from != ResidentControlState::Ended
                    && params.action != ResidentControlAction::Stop
                    && let Err(reason) = resident_mandate_from_artifact(rt, &task_id)?
                {
                    return Err(OrbitError::PolicyDenied(format!(
                        "resident_control_refused: `{}` does not apply to an invalid mandate (the mandate is not usable: {reason}) (task {task_id})",
                        params.action.as_str()
                    )));
                }
                let to = transition(params.action, from).map_err(|reason| {
                    OrbitError::PolicyDenied(format!(
                        "resident_control_refused: {reason} (task {task_id})"
                    ))
                })?;
                let entry = ResidentControlEntry {
                    action: params.action,
                    state: to,
                    reason: reason.clone(),
                    by: writer.clone(),
                    human_actor: rt.base().actor().kind == crate::runtime::context::ActorKind::Human
                        && !orbit_types::identity::is_automation_actor(&writer),
                    status_request: params.status_request,
                    by_session: recorded_session(params.by_session.as_deref())
                        .map(str::to_string),
                    decision_id: None,
                    stop_cause: None,
                };
                let note = serde_json::to_string(&entry).map_err(|error| {
                    OrbitError::Execution(format!("serialize control: {error}"))
                })?;
                let at = Utc::now();
                rt.stored().stores().task_records().update(
                    &task_id,
                    TaskRecordUpdateParams {
                        actor: writer.clone(),
                        append_history: vec![
                            TaskHistoryEntry::new(at, writer.clone(), RESIDENT_CONTROL_EVENT)
                                .with_note(Some(note)),
                        ],
                        ..Default::default()
                    },
                )?;
                if entry.action == ResidentControlAction::Stop {
                    super::ConsensusLeader(rt).release(&task_id)?;
                }
                written = Some((entry, at));
                Ok(())
            })?;
    let (entry, at) = written.ok_or_else(|| {
        OrbitError::Execution(format!("the control on task {task_id} was not recorded"))
    })?;
    let mut value = json!({
        "task_id": task_id,
        "action": entry.action,
        "state": entry.state,
        "effective_at": at,
        "by": entry.by,
    });
    leave_resident_control_line(rt, &task_id, &entry);
    if entry.action == ResidentControlAction::Stop {
        if let Ok(Ok(mandate)) = resident_mandate_from_artifact(rt, &task_id)
            && let Some(seat) = mandate.seat.as_deref()
        {
            super::seat::ResidentSeats(rt).clear_fill_error(seat);
        }
        value["handoff"] = json!(hand_off_stopped_resident(rt, &task_id)?);
    }
    Ok(value)
}

/// End every mandate in this workspace whose deadline has passed, with
/// reason `deadline` recorded as a `resident_control` stop in its
/// history, and settle its assignment's handoff. This is the
/// owner-side enforcement the sweep clock runs every tick, so a
/// deadline ends a mandate even when its cycle routine is disabled and
/// no cycle ever evaluates it. Idempotent: an ended, handed-off or
/// invalid mandate, and one whose deadline is still ahead, is left
/// alone. Returns the task ids this call expired. A mandate with a
/// live cycle is still ended here; its assignment settles when
/// that cycle finalizes (or is found dead), through the same handoff a
/// manager's stop uses.
pub fn expire_resident_mandates_past_deadline(
    rt: &Run,
    now: DateTime<Utc>,
) -> Result<Vec<String>, OrbitError> {
    if rt.base().role().is_replica() {
        return Ok(Vec::new());
    }
    rt.stored().ensure_coordination_task_write_permitted()?;
    let mut expired = Vec::new();
    for task in task::list_task_metadata(rt.stored())? {
        if !task.tags.iter().any(|tag| tag == RESIDENT_TAG)
            || resident_mandate_ended(task.status)
            || task.status == TaskStatus::Review
        {
            continue;
        }
        let task_id = task.id.to_string();
        let history = task::get_task_history(rt.stored(), &task_id)?;
        let view = super::read::resident_view(rt, task, &history)?;
        if view.state().0 == ResidentMandateState::Ended {
            // Already ended (by an earlier deadline tick, or a stop)
            // but not yet in review: its cycle was live, or the move
            // was refused. Retrying the handoff here settles it
            // without needing a cycle to run again.
            hand_off_stopped_resident_at(rt, &task_id, now)?;
            continue;
        }
        if matches!(
            view.state().0,
            ResidentMandateState::HandedOff | ResidentMandateState::Invalid
        ) {
            continue;
        }
        let Ok(mandate) = &view.mandate else {
            continue;
        };
        if mandate.deadline.is_none_or(|deadline| deadline > now) {
            continue;
        }
        if record_resident_deadline_stop(rt, &task_id, now)? {
            hand_off_stopped_resident_at(rt, &task_id, now)?;
            expired.push(task_id);
        }
    }
    Ok(expired)
}

/// Write the deadline stop for one mandate under its write lock,
/// re-checking inside the lock that it is still live and past its
/// deadline. Returns whether this call wrote the stop.
pub(super) fn record_resident_deadline_stop(
    rt: &Run,
    task_id: &str,
    now: DateTime<Utc>,
) -> Result<bool, OrbitError> {
    let mut wrote = false;
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(task_id, &mut || {
            let task = task::get_task(rt.stored(), task_id)?;
            if resident_mandate_ended(task.status) || task.status == TaskStatus::Review {
                return Ok(());
            }
            let history = task::get_task_history(rt.stored(), task_id)?;
            let view = super::read::resident_view(rt, task, &history)?;
            if matches!(
                view.state().0,
                ResidentMandateState::Ended
                    | ResidentMandateState::HandedOff
                    | ResidentMandateState::Invalid
            ) {
                return Ok(());
            }
            let Ok(mandate) = &view.mandate else {
                return Ok(());
            };
            let Some(deadline) = mandate.deadline.filter(|current| *current <= now) else {
                return Ok(());
            };
            let entry = ResidentControlEntry {
                action: ResidentControlAction::Stop,
                state: ResidentControlState::Ended,
                reason: format!(
                    "deadline: the mandate deadline {} has passed",
                    deadline.to_rfc3339()
                ),
                by: "system".into(),
                human_actor: false,
                status_request: false,
                by_session: None,
                decision_id: None,
                stop_cause: Some(ResidentStopCause::Deadline),
            };
            let note = serde_json::to_string(&entry)
                .map_err(|error| OrbitError::Execution(format!("serialize control: {error}")))?;
            rt.stored().stores().task_records().update(
                task_id,
                TaskRecordUpdateParams {
                    actor: "system".into(),
                    append_history: vec![
                        TaskHistoryEntry::new(now, "system", RESIDENT_CONTROL_EVENT)
                            .with_note(Some(note)),
                    ],
                    ..Default::default()
                },
            )?;
            super::ConsensusLeader(rt).release(task_id)?;
            wrote = true;
            Ok(())
        })?;
    if wrote {
        leave_resident_control_line(
            rt,
            task_id,
            &ResidentControlEntry {
                action: ResidentControlAction::Stop,
                state: ResidentControlState::Ended,
                reason: "the mandate deadline has passed".into(),
                by: "system".into(),
                human_actor: false,
                status_request: false,
                by_session: None,
                decision_id: None,
                stop_cause: Some(ResidentStopCause::Deadline),
            },
        );
    }
    Ok(wrote)
}

/// Replace the mandate's status line with what a control action left:
/// a paused, taken-over or stopped mandate says so instead of keeping
/// its last cycle's words, and a resumed one says a cycle is due. `wake`
/// changes no state and leaves the line alone. Best effort: the control
/// is already recorded, so a refused line is logged, never raised.
fn leave_resident_control_line(rt: &Run, task_id: &str, entry: &ResidentControlEntry) {
    use ResidentControlAction as A;
    let (state, lasting) = match entry.action {
        A::Pause => ("Paused", true),
        A::Takeover => ("Taken over", true),
        A::Stop => ("Stopped", true),
        A::Resume => ("Resumed", false),
        A::Release => ("Released", false),
        A::Wake => return,
    };
    let title = format!("{state} by {}", entry.by);
    let body = if lasting {
        format!("{}. No cycle runs.", entry.reason.trim_end_matches('.'))
    } else {
        format!(
            "{}. The next cycle is due.",
            entry.reason.trim_end_matches('.')
        )
    };
    if let Err(error) =
        crate::app::notice::post_resident_control_line(rt, task_id, &title, &body, lasting)
    {
        tracing::warn!(task = task_id, %error, "failed to leave the resident's status line");
    }
    if entry.action == A::Stop {
        crate::app::port::TaskNotice(rt.stored())
            .close_resident_status_line_for_ended_mandate(task_id);
    }
}

/// Settle a stopped mandate's assignment with a synthesized
/// handoff, unless a cycle is still live (its finalize does it then).
/// A live cycle that has died is closed here instead: its synthesized
/// `incomplete` checkpoint is written and its live entry cleared, so
/// retrying this handoff recovers a stop whose cycle never finalized.
/// Returns what happened: `archived`, `review`, `cycle_live`, `already`,
/// `not_stopped` or `refused: <why>` when the lifecycle does not allow
/// the move. An assignment still `proposed` is walked through
/// `in-progress`, so a stop always settles it.
pub(crate) fn hand_off_stopped_resident(rt: &Run, task_id: &str) -> Result<String, OrbitError> {
    hand_off_stopped_resident_at(rt, task_id, Utc::now())
}

pub(crate) fn hand_off_stopped_resident_at(
    rt: &Run,
    task_id: &str,
    now: DateTime<Utc>,
) -> Result<String, OrbitError> {
    let task = task::get_task(rt.stored(), task_id)?;
    if task.status == TaskStatus::Review || resident_mandate_ended(task.status) {
        super::ConsensusLeader(rt).release(task_id)?;
        return Ok("already".into());
    }
    let history = task::get_task_history(rt.stored(), task_id)?;
    let control = resident_control_from_history(&history).map_err(OrbitError::Execution)?;
    let Some((entry, at)) = control
        .last
        .filter(|(entry, _)| entry.action == ResidentControlAction::Stop)
    else {
        return Ok("not_stopped".into());
    };
    if let Some(live) = live_cycle_from_history(&history)? {
        if !super::due::resident_cycle_dead(rt, &live, now)? {
            return Ok("cycle_live".into());
        }
        // The live cycle died before its finalizer could hand off:
        // close it here, with its synthesized final checkpoint, so a
        // later retry of this handoff recovers the stopped assignment
        // instead of relying on a finalizer that will never run.
        super::step::synthesize_resident_checkpoint(
            rt,
            task_id,
            &live,
            "unknown: the stopped cycle died before finalization (process killed or lease expired)",
            None,
        )?;
        super::cycle::clear_resident_live_cycle(rt, task_id, &live.cycle)?;
    }
    let comments = task::get_task_comments(rt.stored(), task_id)?;
    let recorded = checkpoints(task_id, &comments);
    let routine_shift_end = super::seat::is_deadline_stop(&entry)
        && recorded
            .last()
            .is_none_or(|checkpoint| checkpoint.outcome != "incomplete")
        && resident_mandate_from_artifact(rt, task_id)?.is_ok_and(|mandate| mandate.seat.is_some())
        && !super::shift_handoff::ShiftHandoffs(rt)
            .requests(task_id, &comments)?
            .iter()
            .any(super::shift_handoff::ShiftRequest::is_open_blocker);
    // An incomplete synthetic checkpoint carries no observations. Keep the
    // last checkpoint that actually recorded state, if one exists.
    let last = recorded.iter().rev().find(|checkpoint| {
        checkpoint.outcome != "incomplete"
            || !checkpoint.notes.trim().is_empty()
            || !checkpoint.requests.is_empty()
    });
    let state = match last {
        Some(checkpoint) => {
            let blockers = checkpoint
                .requests
                .iter()
                .filter(|request| request.blocking)
                .map(|request| {
                    format!(
                        "- {} (task {}, decision {})",
                        request.id, request.task, request.decision_request
                    )
                })
                .collect::<Vec<_>>();
            format!(
                "Last recorded workload (cycle {}): {}\nBlockers recorded in that checkpoint: {}",
                checkpoint.cycle,
                if checkpoint.notes.trim().is_empty() {
                    "No workload notes recorded."
                } else {
                    checkpoint.notes.trim()
                },
                if blockers.is_empty() {
                    "None recorded.".to_string()
                } else {
                    format!("\n{}", blockers.join("\n"))
                }
            )
        }
        None => "No workload or blocker state was recorded in a checkpoint.".to_string(),
    };
    let summary = format!(
        "Resident stopped by {} at {}: {}\n\nNo further cycle runs. {state}",
        entry.by,
        at.to_rfc3339(),
        entry.reason
    );
    let handoff = if routine_shift_end {
        super::assignment::AssignmentHandoff::Archive
    } else {
        super::assignment::AssignmentHandoff::Review
    };
    super::assignment::settle_resident_assignment(rt, task_id, handoff, Some(summary))
}

/// `orbit.resident.relay`: write one `resident.answer` comment carrying
/// the human's words verbatim, with provenance and the relaying session.
pub fn relay_to_resident(
    rt: &Run,
    caller: &ResidentChannelCaller,
    params: ResidentRelayParams,
) -> Result<Value, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    if params.quote.trim().is_empty() {
        return Err(invalid("`quote` must not be empty"));
    }
    if params.quote.chars().count() > RELAY_MAX_QUOTE_CHARS {
        return Err(invalid(format!(
            "`quote` must be at most {RELAY_MAX_QUOTE_CHARS} characters"
        )));
    }
    let source: ResidentAnswerSource =
        serde_json::from_value(params.source.clone()).map_err(|error| {
            invalid(format!(
                "`source` must be {{human, via, session?, said_at}} and nothing else: {error}"
            ))
        })?;
    let task_id = params.task_id.trim().to_string();
    let task = task::get_task(rt.stored(), &task_id)?;
    if !task.tags.iter().any(|tag| tag == RESIDENT_TAG) {
        return Err(invalid(format!(
            "task {task_id} is not a resident mandate: tag it `{RESIDENT_TAG}`"
        )));
    }
    let history = task::get_task_history(rt.stored(), &task_id)?;
    let view = super::read::resident_view(rt, task, &history)?;
    if view.state().0 == super::ResidentMandateState::Ended {
        return Err(OrbitError::PolicyDenied(format!(
            "task {task_id}'s mandate has ended, so it takes no relay"
        )));
    }
    let writer = rt
        .base()
        .actor()
        .resolve_write_label(caller.agent.as_deref(), caller.model.as_deref())?;
    let relayed_by = ResidentAnswerRelay {
        crew: caller
            .orchestrator
            .clone()
            .or_else(|| caller.agent.clone())
            .filter(|crew| !crew.trim().is_empty())
            .unwrap_or_else(|| writer.clone()),
        model: caller
            .model
            .clone()
            .filter(|model| !model.trim().is_empty())
            .unwrap_or_else(|| "none".into()),
    };
    let record = ResidentComment::Answer(ResidentAnswer {
        schema: 1,
        mandate: task_id.clone(),
        request_id: params.request_id,
        reverses: params.reverses,
        quote: params.quote,
        source,
        relayed_by: Some(relayed_by),
    });
    let message = serde_json::to_string(&record)
        .map_err(|error| OrbitError::Execution(format!("serialize relay: {error}")))?;
    ResidentComment::parse(&message).map_err(|error| invalid(error.to_string()))?;
    task::update_task_with_identity(
        rt,
        &task_id,
        TaskUpdateParams {
            comment: Some(message.clone()),
            ..Default::default()
        },
        caller.agent.clone(),
        caller.model.clone(),
    )?;
    // Comments carry no ids: name the written one by its position.
    let comments = task::get_task_comments(rt.stored(), &task_id)?;
    let comment = comments
        .iter()
        .enumerate()
        .rev()
        .find(|(_, comment)| comment.message == message)
        .map(|(index, comment)| json!({"index": index + 1, "at": comment.at, "by": comment.by}));
    Ok(json!({
        "task_id": task_id,
        "comment": comment,
        "answer": record,
    }))
}

fn control_entry_for_decision(
    history: &[TaskHistoryEntry],
    decision_id: &str,
) -> Result<Option<(usize, ResidentControlEntry)>, OrbitError> {
    for (index, entry) in history.iter().enumerate() {
        if entry.event != RESIDENT_CONTROL_EVENT {
            continue;
        }
        let note: ResidentControlEntry =
            serde_json::from_str(entry.note.as_deref().unwrap_or_default()).map_err(|error| {
                OrbitError::Execution(format!(
                    "the resident control record is unreadable: {error}"
                ))
            })?;
        if note.decision_id.as_deref() == Some(decision_id) {
            return Ok(Some((index, note)));
        }
    }
    Ok(None)
}

/// Whether `entries` contains a control that changes mandate state.
/// A wake only makes an active mandate due, so it never overtakes a decision.
fn has_state_control(entries: &[TaskHistoryEntry]) -> Result<bool, OrbitError> {
    for entry in entries
        .iter()
        .filter(|entry| entry.event == RESIDENT_CONTROL_EVENT)
    {
        let note: ResidentControlEntry =
            serde_json::from_str(entry.note.as_deref().unwrap_or_default()).map_err(|error| {
                OrbitError::Execution(format!(
                    "the resident control record is unreadable: {error}"
                ))
            })?;
        if note.action != ResidentControlAction::Wake {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a control that changes mandate state was written after `at`.
/// A wake only makes an active mandate due, so it never overtakes a decision.
fn newer_state_control_after(
    history: &[TaskHistoryEntry],
    at: DateTime<Utc>,
) -> Result<bool, OrbitError> {
    for entry in history
        .iter()
        .filter(|entry| entry.event == RESIDENT_CONTROL_EVENT && entry.at > at)
    {
        let note: ResidentControlEntry =
            serde_json::from_str(entry.note.as_deref().unwrap_or_default()).map_err(|error| {
                OrbitError::Execution(format!(
                    "the resident control record is unreadable: {error}"
                ))
            })?;
        if note.action != ResidentControlAction::Wake {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Fold the control entries in a history. An unreadable entry is an error:
/// a record only core writes must not silently resume firing.
pub(crate) fn resident_control_from_history(
    history: &[TaskHistoryEntry],
) -> Result<ResidentControl, String> {
    let mut control = ResidentControl::default();
    for entry in history
        .iter()
        .filter(|entry| entry.event == RESIDENT_CONTROL_EVENT)
    {
        let note: ResidentControlEntry =
            serde_json::from_str(entry.note.as_deref().unwrap_or_default())
                .map_err(|error| format!("the resident control record is unreadable: {error}"))?;
        control.state = note.state;
        if note.action.wakes() {
            if note.status_request {
                control.last_status_request_wake = Some((note.clone(), entry.at));
            }
            control.last_wake = Some((note.clone(), entry.at));
        }
        control.last = Some((note, entry.at));
    }
    Ok(control)
}

/// The state `action` leaves from `from`, or why it does not apply.
fn transition(
    action: ResidentControlAction,
    from: ResidentControlState,
) -> Result<ResidentControlState, String> {
    use ResidentControlAction as A;
    use ResidentControlState as S;
    let to = match (action, from) {
        (_, S::Ended) => return Err("the mandate has ended".into()),
        (A::Pause, S::Active) => S::Paused,
        (A::Resume, S::Paused) => S::Active,
        (A::Stop, _) => S::Ended,
        (A::Wake, S::Active) => S::Active,
        (A::Takeover, S::Active | S::Paused) => S::TakenOver,
        (A::Release, S::TakenOver) => S::Active,
        (action, from) => {
            return Err(format!(
                "`{}` does not apply to a {} mandate",
                action.as_str(),
                from.as_str()
            ));
        }
    };
    Ok(to)
}

fn invalid(message: impl Into<String>) -> OrbitError {
    OrbitError::InvalidInput(message.into())
}

//! When a mandate is due: its wake items, cadence and live-cycle state.
//!
//! The wake items are what a cycle reacts to, one keyed state each: the
//! mandate and its authority revision; the assignment's settled decision
//! requests; one hash over the tasks the mandate's `watch` names (ids and
//! tags), where any change counts; each task the last checkpoint acted on
//! and each still-open task earlier cycles acted on, by state class, review
//! decision and settled decision requests only; each open incident or
//! maintenance notice in scope; the assignment's non-resident comments; and up
//! to 50 qualifying attention conditions in covered workspaces that have stood
//! for the 10-minute hold (`attention:<kind>:<subject>`, valued by fingerprint).
//! Observe records them in the cycle's grant, finalize records the state of
//! the tasks the cycle acted on, and the next due check compares item by
//! item, so run churn, edits and the resident's own actions on tasks it
//! acted on do not wake it.
//!
//! A mandate is due when such a qualifying change happened since the last
//! checkpoint's observation, its planned next wake (clamped between the
//! floor and the heartbeat) or its heartbeat came, its deadline passed since
//! the last cycle, no model cycle started for its `sweep_minutes` (when
//! set), it never cycled, its last cycle died, or a manager's
//! `wake`, `resume` or `release` came after the last cycle started; and only
//! once the cadence floor since the last cycle start allows it and no cycle
//! is live. A mandate is stalled when it has not checkpointed for twice its
//! heartbeat, or its last three checkpoints are all `incomplete`.

use chrono::{DateTime, Duration, Utc};
use orbit_common::{NotFoundKind, OrbitError};
use orbit_runtime::Stored;
use orbit_types::identity::RecordActorKind;
use orbit_types::record::{EffectiveStatus, Notice, NoticeKind, NoticeScope};
use orbit_types::task::{Task, TaskComment, TaskHistoryEntry, is_human_attributed_task_actor};
use orbit_types::workflow::{
    RESIDENT_CONTINUITY_REBUILT_EVENT, RESIDENT_CYCLE_GRANTED_EVENT, RESIDENT_WAKE_SETTLED_EVENT,
    ResidentCheckpoint, ResidentComment, ResidentContinuityNote, ResidentCycleChange,
    ResidentCycleGrant, ResidentLiveCycle, ResidentMandate, ResidentWakeSettled,
    resident_authority_revision,
};
use serde_json::json;
use std::collections::BTreeSet;

use super::ResidentEffectiveAuthority;
use super::cycle::{cycle_lease_holds, live_cycle_from_history};
use super::wake::{
    CONDITION_BASELINE_EVENT, ConditionBaseline, ResidentTaskWakeItem, ResidentWakeItemKey,
    ResidentWakeObservation, settled_decisions,
};
use super::would_wake::{ConditionWakeBrief, QualifyingAttention};
use crate::app::notice::list_notices;
use crate::app::notice::{NoticeListFilter, NoticeStatusFilter};
use crate::app::run::RunOwnerLiveness;
use crate::app::run::run_owner_liveness;
use crate::app::run::show_job_run;
use crate::app::task;
use crate::runtime::Base;
use crate::runtime::Run;
use crate::runtime::record_actor::is_human_label;

/// Most watched tasks one digest reads.
const MAX_WATCHED_TASKS: usize = 200;

/// Consecutive `incomplete` checkpoints that make a mandate stalled.
const STALLED_INCOMPLETE_RUN: usize = 3;

/// One started cycle, as the assignment's history records it.
#[derive(Debug, Clone)]
pub(crate) struct StartedCycle {
    pub(crate) live: ResidentLiveCycle,
    pub(crate) at: DateTime<Utc>,
    /// When a later `Cleared` or replacement `Started` closed the cycle,
    /// clamped to `live.expires_at`.
    pub(crate) ended_at: Option<DateTime<Utc>>,
}

impl StartedCycle {
    /// End of this cycle's active interval: its clear or replacement time when
    /// earlier than `live.expires_at`, otherwise `live.expires_at`.
    pub(crate) fn active_until(&self) -> DateTime<Utc> {
        self.ended_at.map_or(self.live.expires_at, |ended| {
            ended.min(self.live.expires_at)
        })
    }
}

/// Whether a mandate is due, and the facts the cycle steps reuse.
#[derive(Debug, Clone)]
pub(crate) struct ResidentDue {
    pub(crate) mandate: ResidentMandate,
    /// `sha256:<hex>` over the wake items.
    pub(crate) digest: String,
    /// What a cycle reacts to, one keyed state each; observe records them
    /// in the grant as the next due check's baseline.
    pub(super) wake_observation: ResidentWakeObservation,
    /// Exact equality with the previous checkpoint baseline, when available.
    pub(crate) baseline_unchanged: bool,
    /// Why a cycle would wake; empty when it would not.
    pub(crate) reasons: Vec<String>,
    /// Why a due mandate may not cycle yet (`cycle_live`, `cadence_floor`).
    pub(crate) withheld: Option<String>,
    /// The last cycle started, whether or not it is still live.
    pub(crate) last_cycle: Option<StartedCycle>,
    /// The published live cycle when its run stopped or its lease expired.
    pub(crate) dead_cycle: Option<ResidentLiveCycle>,
    /// Since when the mandate has been waiting for its next cycle.
    pub(crate) episode_start: DateTime<Utc>,
    /// Maintenance notices open in the mandate's scope (ids), or
    /// `notices_unreadable` when they could not be read.
    pub(crate) maintenance: Vec<String>,
    /// The notices in scope, for the brief.
    pub(crate) notices: Vec<Notice>,
    /// When the pending manager wake (`wake`, `resume`, `release`) was
    /// written, if one is pending.
    pub(crate) wake_at: Option<DateTime<Utc>>,
    /// The single cache-only qualifying attention read taken by this due check,
    /// reused by would-wake auditing and sweep checks. `None` when the read
    /// failed.
    pub(super) qualifying_attention: Option<QualifyingAttention>,
    /// Changed held condition items for the cycle brief, capped at 50 by
    /// severity with the count of the rest.
    pub(super) condition_items: ConditionWakeBrief,
}

impl ResidentDue {
    /// The scheduler member fingerprint: the last cycle it follows and what
    /// made it due (a manager wake, the heartbeat, the planned next wake, a
    /// qualifying change, or else the digest), so each cycle is its own
    /// member episode.
    pub(crate) fn fingerprint(&self) -> String {
        let after = self
            .last_cycle
            .as_ref()
            .map_or("none", |cycle| cycle.live.cycle.as_str());
        let why = if let Some(at) = self.wake_at {
            format!("wake:{}", at.to_rfc3339())
        } else if self.reasons.iter().any(|reason| reason == "heartbeat") {
            "heartbeat".to_string()
        } else if self.reasons.iter().any(|reason| reason == "sweep") {
            "sweep".to_string()
        } else if self.reasons.iter().any(|reason| reason == "next_wake") {
            "next_wake".to_string()
        } else if self.reasons.iter().any(|reason| reason == "digest_changed") {
            // Not the digest: churn that does not qualify still moves it,
            // and must not retire a member a qualifying change admitted.
            "changed".to_string()
        } else {
            self.digest.clone()
        };
        format!("after:{after}|{why}")
    }
}

/// Why an active mandate is stalled, and since when.
#[derive(Debug, Clone)]
pub(crate) struct ResidentStall {
    pub(crate) reason: String,
    pub(crate) since: DateTime<Utc>,
    pub(crate) last_checkpoint_at: Option<DateTime<Utc>>,
}

/// Whether `notice` reaches a mandate covering `workspaces`.
fn notice_in_scope(_rt: &Base, notice: &Notice, workspaces: &BTreeSet<String>) -> bool {
    notice.scope == NoticeScope::Global
        || workspaces.contains(&notice.workspace.id)
        || workspaces.contains(&notice.workspace.name)
}

/// The notices in a mandate's scope (this workspace, the mandate's
/// workspaces homed on this owner, and global ones), any state. The
/// owner-wide listing is unbounded: a list limit applies before the scope
/// filter, so retained notices of unrelated workspaces would otherwise
/// displace the mandate's own. The scope and retention window bound it.
pub(super) fn resident_notices(
    rt: &Stored,
    mandate: &ResidentMandate,
) -> Result<Vec<Notice>, OrbitError> {
    let mut workspaces: BTreeSet<String> = mandate.workspaces.iter().cloned().collect();
    workspaces.insert(rt.base().workspace_id()?);
    let listing = list_notices(
        rt,
        &NoticeListFilter {
            status: NoticeStatusFilter::All,
            all_workspaces: true,
            limit: None,
            ..Default::default()
        },
    )?;
    Ok(listing
        .notices
        .into_iter()
        .filter(|notice| notice_in_scope(rt.base(), notice, &workspaces))
        .collect())
}

/// The tasks whose changes wake the mandate, capped.
pub(super) fn resident_watched_tasks(
    rt: &Stored,
    mandate: &ResidentMandate,
    last: Option<&ResidentCheckpoint>,
) -> Result<Vec<Task>, OrbitError> {
    let mut ids: BTreeSet<String> = mandate.watch.tasks.iter().cloned().collect();
    if let Some(last) = last {
        ids.extend(last.actions.iter().map(|action| action.subject.clone()));
    }
    let mut tasks = resident_watch_tag_tasks(rt, &mandate.watch.tags)?;
    for task in &tasks {
        ids.remove(task.id.as_str());
    }
    for id in ids {
        // A subject may name a run or a missing task; it simply does not count.
        if let Ok(task) = task::get_task(rt, &id) {
            tasks.push(task);
        }
    }
    tasks.sort_by(|left, right| left.id.cmp(&right.id));
    tasks.dedup_by(|left, right| left.id == right.id);
    tasks.truncate(MAX_WATCHED_TASKS);
    Ok(tasks)
}

/// The tasks whose state feeds the wake items, each with whether the
/// mandate's `watch` names it (by id or tag): explicitly watched tasks
/// first, then the last checkpoint's subjects, then the still-open tasks
/// `baseline` carried from earlier cycles; capped.
pub(super) fn resident_wake_tasks(
    rt: &Stored,
    mandate: &ResidentMandate,
    last: Option<&ResidentCheckpoint>,
    baseline: Option<&ResidentWakeObservation>,
    inherited: &[&str],
) -> Result<Vec<(Task, bool)>, OrbitError> {
    let mut ids: BTreeSet<String> = mandate.watch.tasks.iter().cloned().collect();
    let mut explicit = resident_watch_tag_tasks(rt, &mandate.watch.tags)?;
    for task in &explicit {
        ids.remove(task.id.as_str());
    }
    for id in ids {
        // A subject may name a run or a missing task; it simply does not count.
        if let Ok(task) = task::get_task(rt, &id) {
            explicit.push(task);
        }
    }
    explicit.sort_by(|left, right| left.id.cmp(&right.id));
    explicit.dedup_by(|left, right| left.id == right.id);
    let mut seen: BTreeSet<String> = explicit.iter().map(|task| task.id.to_string()).collect();
    let mut tasks: Vec<(Task, bool)> = explicit.into_iter().map(|task| (task, true)).collect();
    let subjects: BTreeSet<String> = last
        .map(|last| {
            last.actions
                .iter()
                .map(|action| action.subject.clone())
                .collect()
        })
        .unwrap_or_default();
    let carried: BTreeSet<String> = baseline
        .into_iter()
        .flat_map(ResidentWakeObservation::tasks)
        .filter(|(_, class)| !class.is_closed())
        .map(|(id, _)| id.to_owned())
        .collect();
    for id in subjects
        .iter()
        .map(String::as_str)
        .chain(inherited.iter().copied())
        .chain(carried.iter().map(String::as_str))
    {
        if tasks.len() >= MAX_WATCHED_TASKS {
            break;
        }
        if !seen.insert(id.to_owned()) {
            continue;
        }
        if let Ok(task) = task::get_task(rt, id) {
            tasks.push((task, false));
        }
    }
    tasks.truncate(MAX_WATCHED_TASKS);
    Ok(tasks)
}

/// Workspace tasks carrying at least one exact tag in `tags`, skipping the
/// metadata scan when `tags` is empty.
pub(super) fn resident_watch_tag_tasks(
    stored: &Stored,
    tags: &[String],
) -> Result<Vec<Task>, OrbitError> {
    if tags.is_empty() {
        return Ok(Vec::new());
    }
    Ok(stored
        .task()
        .metadata()?
        .into_iter()
        .filter(|task| task.tags.iter().any(|tag| tags.contains(tag)))
        .collect())
}

/// One watched task's wake item: its state class, review decision and
/// settled decision requests, plus `updated_at` when the mandate watches
/// it explicitly (every change to an explicitly watched task wakes).
fn resident_task_wake_item(
    rt: &Run,
    task: &Task,
    updated_at: Option<DateTime<Utc>>,
) -> Result<ResidentTaskWakeItem, OrbitError> {
    let requests = task::get_task_decision_requests(rt, task.id.as_str())?;
    Ok(ResidentTaskWakeItem::new(
        task.status,
        task.pr_status.as_deref(),
        updated_at,
        &requests,
    ))
}

/// The baseline the next due check compares against: the items observe
/// recorded for `cycle`, overlaid with the state finalize recorded for
/// the tasks that cycle acted on. `None` for a grant written before
/// items were recorded.
pub(super) fn resident_wake_baseline(
    history: &[TaskHistoryEntry],
    cycle: &str,
) -> Option<ResidentWakeObservation> {
    let mut observation =
        ResidentWakeObservation::from_legacy(cycle_grant(history, cycle)?.wake_items?);
    if let Some(snapshot) = history
        .iter()
        .rev()
        .filter(|entry| entry.event == CONDITION_BASELINE_EVENT)
        .filter_map(|entry| serde_json::from_str::<ConditionBaseline>(entry.note.as_deref()?).ok())
        .find(|snapshot| snapshot.cycle == cycle)
    {
        observation.set_condition_baseline(snapshot.items);
    }
    if let Some(settled) = history
        .iter()
        .rev()
        .filter(|entry| entry.event == RESIDENT_WAKE_SETTLED_EVENT)
        .filter_map(|entry| {
            serde_json::from_str::<ResidentWakeSettled>(entry.note.as_deref()?).ok()
        })
        .find(|settled| settled.cycle == cycle)
    {
        observation.overlay(ResidentWakeObservation::from_legacy(settled.items));
    }
    Some(observation)
}

/// Record, for `cycle`'s finished checkpoint, the state of the tasks it
/// acted on, so the resident's own actions never wake its next cycle.
pub(crate) fn record_resident_wake_settled(
    rt: &Run,
    task_id: &str,
    cycle: &str,
) -> Result<(), OrbitError> {
    let comments = task::get_task_comments(rt.stored(), task_id)?;
    let Some(checkpoint) = checkpoints(task_id, &comments)
        .into_iter()
        .rev()
        .find(|checkpoint| checkpoint.cycle == cycle)
    else {
        return Ok(());
    };
    let Ok(mandate) = super::resident_mandate_from_artifact(rt.host(), task_id)? else {
        return Ok(());
    };
    let subjects: BTreeSet<&str> = checkpoint
        .actions
        .iter()
        .map(|action| action.subject.as_str())
        .collect();
    let mut observation = ResidentWakeObservation::default();
    for id in subjects {
        let Ok(task) = task::get_task(rt.stored(), id) else {
            continue;
        };
        // A task `watch` names is part of the `watch` hash, which keeps
        // what observe saw.
        if mandate.watch.tasks.iter().any(|watched| watched == id)
            || task.tags.iter().any(|tag| mandate.watch.tags.contains(tag))
        {
            continue;
        }
        observation.insert_task(id.to_owned(), resident_task_wake_item(rt, &task, None)?);
    }
    if observation.is_empty() {
        return Ok(());
    }
    let note = serde_json::to_string(&ResidentWakeSettled {
        cycle: cycle.to_string(),
        items: observation.to_legacy(),
    })
    .map_err(|error| OrbitError::Execution(format!("serialize wake items: {error}")))?;
    super::step::append_resident_history(rt.stored(), task_id, RESIDENT_WAKE_SETTLED_EVENT, note)
}

/// Whether the live cycle's run can no longer act: its lease expired, or
/// its run is terminal and its owner stopped, or the run is gone. Any
/// other lookup failure is an error, so the cycle stays live for this
/// tick instead of being taken over beside a run that may still act.
pub(crate) fn resident_cycle_dead(
    rt: &Run,
    live: &ResidentLiveCycle,
    now: DateTime<Utc>,
) -> Result<bool, OrbitError> {
    if !cycle_lease_holds(live, now) {
        return Ok(true);
    }
    match show_job_run(rt, &live.run_id) {
        Ok(run) => {
            Ok(run.state.is_terminal() && run_owner_liveness(&run) == RunOwnerLiveness::Stopped)
        }
        Err(OrbitError::NotFound {
            kind: NotFoundKind::JobRun,
            ..
        }) => Ok(true),
        Err(error) => Err(error),
    }
}

/// The due state of an active mandate at `now`.
pub(crate) fn resident_due(
    rt: &Run,
    task: &Task,
    mandate: ResidentMandate,
    effective: &ResidentEffectiveAuthority,
    history: &[TaskHistoryEntry],
    now: DateTime<Utc>,
) -> Result<ResidentDue, OrbitError> {
    let comments = task::get_task_comments(rt.stored(), &task.id)?;
    let checkpoints = checkpoints(&task.id, &comments);
    let last = checkpoints.last();
    let cycles = started_cycles(history);
    let last_cycle = cycles.last().cloned();
    let live = live_cycle_from_history(history)?;

    let previous =
        super::shift_handoff::ShiftHandoffs(rt).previous_shift(task, mandate.seat.as_deref())?;
    let inherited = previous
        .as_ref()
        .map(|shift| shift.acted_on())
        .unwrap_or_default();
    let baseline = last.and_then(|last| resident_wake_baseline(history, &last.cycle));
    let watched = resident_wake_tasks(rt.stored(), &mandate, last, baseline.as_ref(), &inherited)?;
    let (notices, notice_error) = match resident_notices(rt.stored(), &mandate) {
        Ok(notices) => (notices, None),
        Err(error) => (Vec::new(), Some(error.to_string())),
    };
    let maintenance: Vec<String> = if notice_error.is_some() {
        vec!["notices_unreadable".into()]
    } else {
        notices
            .iter()
            .filter(|notice| {
                notice.kind == NoticeKind::Maintenance && notice.status == EffectiveStatus::Open
            })
            .map(|notice| notice.id.clone())
            .collect()
    };
    let mut wake_observation = ResidentWakeObservation::default();
    wake_observation.insert(ResidentWakeItemKey::Mandate, digest_of(&json!(mandate)));
    wake_observation.insert(
        ResidentWakeItemKey::Authority,
        resident_authority_revision(history).to_string(),
    );
    wake_observation.insert(
        ResidentWakeItemKey::Assignment,
        settled_decisions(&task::get_task_decision_requests(rt, &task.id)?),
    );
    if let (Some(seat), Some(previous)) = (&mandate.seat, previous) {
        let answers: Vec<_> = previous
            .requests
            .iter()
            .filter_map(|request| {
                request
                    .answer
                    .as_ref()
                    .map(|answer| (&request.reference, answer))
            })
            .collect();
        wake_observation.insert(
            ResidentWakeItemKey::ShiftAnswers(seat.trim().to_owned()),
            digest_of(&json!(answers)),
        );
    }
    // Tasks `watch` names never leave the set, so one hash keeps the
    // grant small; any change to one of them wakes.
    let mut explicit_items = Vec::new();
    for (watched_task, explicit) in &watched {
        let item = resident_task_wake_item(
            rt,
            watched_task,
            explicit.then_some(watched_task.updated_at),
        )?;
        if *explicit {
            explicit_items.push(json!([watched_task.id, item.to_legacy()]));
        } else {
            wake_observation.insert_task(watched_task.id.clone(), item);
        }
    }
    wake_observation.insert(
        ResidentWakeItemKey::Watch,
        digest_of(&json!(explicit_items)),
    );
    // Info notices stay in the brief but never wake: only a warn, incident
    // or maintenance notice opening or clearing is a state the mandate
    // acts on. Only open ones are items, so clearing one removes its key.
    // Residents' own notices are left out: a status line changes every
    // cycle and lapses by design, and a cycle's own warn is not news to
    // it, so counting either would wake the mandate at its cadence floor.
    for notice in notices.iter().filter(|notice| {
        notice.kind != NoticeKind::Info
            && notice.status == EffectiveStatus::Open
            && !notice
                .dedupe_key
                .starts_with(orbit_types::record::RESIDENT_NOTICE_KEY_PREFIX)
            && notice.author.task_id.as_deref() != Some(task.id.as_ref())
    }) {
        wake_observation.insert(
            ResidentWakeItemKey::Notice(notice.id.clone()),
            "open".into(),
        );
    }
    if notice_error.is_some() {
        wake_observation.insert(ResidentWakeItemKey::Notices, "unreadable".into());
    }
    wake_observation.insert(
        ResidentWakeItemKey::Comments,
        digest_of(&json!(wake_comments(&comments, &cycles))),
    );
    let qualifying_attention =
        match super::would_wake::ResidentWouldWake(rt).qualifying_attention_at(effective, now) {
            Ok(attention) => Some(attention),
            Err(error) => {
                tracing::warn!(
                    task = %task.id,
                    %error,
                    "resident due check could not read qualifying attention"
                );
                None
            }
        };
    // A failed read shows no items and cannot clear a condition: it carries
    // the baseline's held conditions forward like an incomplete one.
    let condition_items = super::would_wake::apply_condition_wakes(
        qualifying_attention
            .as_ref()
            .map_or(&[][..], |attention| attention.items.as_slice()),
        qualifying_attention
            .as_ref()
            .is_some_and(|attention| attention.complete),
        baseline.as_ref(),
        now,
        &mut wake_observation,
    );
    let digest = digest_of(&json!(wake_observation.to_legacy()));

    let mut reasons = Vec::new();
    let mut withheld = None;
    let mut dead_cycle = None;
    if let Some(live) = live {
        if resident_cycle_dead(rt, &live, now)? {
            reasons.push(format!("recovery:{}", live.cycle));
            dead_cycle = Some(live);
        } else {
            withheld = Some("cycle_live".to_string());
        }
    }
    let changed = match (last, &baseline) {
        (Some(_), Some(baseline)) => wake_observation.changed_since(baseline),
        (Some(last), None) => last.wake.digest != digest,
        (None, _) => last_cycle.is_some(),
    };
    if last.is_none() && last_cycle.is_none() {
        reasons.push("first_cycle".into());
    } else if changed {
        reasons.push("digest_changed".into());
    }
    let since = last_cycle
        .as_ref()
        .map_or(task.created_at, |cycle| cycle.at);
    if now - since >= Duration::minutes(i64::from(mandate.cadence.heartbeat_minutes)) {
        reasons.push("heartbeat".into());
    }
    if let Some(sweep) = mandate.cadence.sweep_minutes {
        let model_since =
            last_model_cycle_at(&cycles, &checkpoints, history).unwrap_or(task.created_at);
        if now - model_since >= Duration::minutes(i64::from(sweep)) {
            reasons.push("sweep".into());
        }
    }
    if let Some(cycle) = &last_cycle {
        let planned = planned_wake_at(&mandate, cycle, last);
        let heartbeat_at =
            cycle.at + Duration::minutes(i64::from(mandate.cadence.heartbeat_minutes));
        if now >= planned && planned < heartbeat_at {
            reasons.push("next_wake".into());
        }
    }
    let control =
        super::control::resident_control_from_history(history).map_err(OrbitError::Execution)?;
    let last_cycle_at = last_cycle.as_ref().map(|cycle| cycle.at);
    let pending_wake = control.pending_wake(last_cycle_at).cloned();
    if pending_wake.is_some() {
        reasons.push("wake".into());
        if control.pending_status_request(last_cycle_at) {
            reasons.push("status_request".into());
        }
    }
    if let Some(deadline) = mandate.deadline
        && deadline <= now
        && last_cycle.as_ref().is_none_or(|cycle| cycle.at < deadline)
    {
        reasons.push("deadline".into());
    }
    if withheld.is_none()
        && !reasons.is_empty()
        && let Some(cycle) = &last_cycle
        && now - cycle.at < Duration::minutes(i64::from(mandate.cadence.floor_minutes))
    {
        withheld = Some("cadence_floor".into());
    }
    let baseline_unchanged = baseline
        .as_ref()
        .is_some_and(|baseline| baseline.same_items_as(&wake_observation));
    // Preserve the last sweep's complete attention digest across non-sweep
    // cycles so the next coinciding sweep compares against it.
    if let Some(attention) = baseline
        .as_ref()
        .and_then(ResidentWakeObservation::attention)
    {
        wake_observation.set_attention(attention.to_string());
    }
    Ok(ResidentDue {
        mandate,
        digest,
        wake_observation,
        baseline_unchanged,
        reasons,
        withheld,
        last_cycle,
        dead_cycle,
        episode_start: since,
        maintenance,
        notices,
        wake_at: pending_wake.map(|(_, at)| at),
        qualifying_attention,
        condition_items,
    })
}

/// Every cycle start the history records, oldest first, with its end time
/// when a later `Cleared` or replacement `Started` closed its live interval.
pub(crate) fn started_cycles(history: &[TaskHistoryEntry]) -> Vec<StartedCycle> {
    let mut cycles: Vec<StartedCycle> = Vec::new();
    for entry in history {
        match ResidentCycleChange::from_entry(entry) {
            Some(Ok(ResidentCycleChange::Started(live))) => {
                if let Some(previous) = cycles.last_mut().filter(|cycle| cycle.ended_at.is_none()) {
                    previous.ended_at = Some(entry.at.min(previous.live.expires_at));
                }
                cycles.push(StartedCycle {
                    live,
                    at: entry.at,
                    ended_at: None,
                });
            }
            Some(Ok(ResidentCycleChange::Cleared)) => {
                if let Some(previous) = cycles.last_mut().filter(|cycle| cycle.ended_at.is_none()) {
                    previous.ended_at = Some(entry.at.min(previous.live.expires_at));
                }
            }
            None | Some(Err(_)) => {}
        }
    }
    cycles
}

/// Use explicit launch records for new cycles; older cycles retain their
/// historical checkpoint-based interpretation for persisted compatibility.
// compat-until: 2027-01-03 (e90565f2cb43)
fn last_model_cycle_at(
    cycles: &[StartedCycle],
    checkpoints: &[ResidentCheckpoint],
    history: &[TaskHistoryEntry],
) -> Option<DateTime<Utc>> {
    cycles
        .iter()
        .filter_map(|cycle| {
            let matches =
                |entry: &&TaskHistoryEntry| entry.note.as_deref() == Some(&cycle.live.cycle);
            if history
                .iter()
                .filter(|entry| entry.event == "resident_model_launch_tracked")
                .any(|entry| matches(&entry))
            {
                history
                    .iter()
                    .filter(|entry| entry.event == "resident_model_launched")
                    .filter(matches)
                    .map(|entry| entry.at)
                    .max()
            } else if checkpoints.iter().any(|checkpoint| {
                checkpoint.cycle == cycle.live.cycle && checkpoint.outcome == "unchanged"
            }) {
                None
            } else {
                Some(cycle.at)
            }
        })
        .max()
}

/// The grant recorded for `cycle`, if observe recorded one.
pub(crate) fn cycle_grant(history: &[TaskHistoryEntry], cycle: &str) -> Option<ResidentCycleGrant> {
    history
        .iter()
        .rev()
        .filter(|entry| entry.event == RESIDENT_CYCLE_GRANTED_EVENT)
        .filter_map(|entry| serde_json::from_str::<ResidentCycleGrant>(entry.note.as_deref()?).ok())
        .find(|grant| grant.cycle == cycle)
}

/// Why `cycle` fell back to `continuity: rebuilt` after the provider could
/// not resume its conversation, if it did.
pub(crate) fn continuity_rebuild_reason(
    history: &[TaskHistoryEntry],
    cycle: &str,
) -> Option<String> {
    history
        .iter()
        .filter(|entry| entry.event == RESIDENT_CONTINUITY_REBUILT_EVENT)
        .filter_map(|entry| entry.note.as_deref())
        .map(ResidentContinuityNote::parse)
        .find(|note| note.cycle == cycle)
        .map(|note| note.reason)
}

/// Whether `cycle` fell back to `continuity: rebuilt` after an expired or
/// unresumable conversation reference.
pub(crate) fn continuity_rebuilt(history: &[TaskHistoryEntry], cycle: &str) -> bool {
    continuity_rebuild_reason(history, cycle).is_some()
}

/// The provider conversation `cycle` of a `prefer` mandate resumes, or the
/// reason it rebuilds from the brief instead. The newest conversation a
/// run recorded wins; a checkpoint's own `conversation_ref` is the fallback
/// for mandates whose runs recorded none.
pub(crate) fn resumable_conversation(
    mandate: &orbit_types::workflow::ResidentMandate,
    crew_can_resume: bool,
    history: &[TaskHistoryEntry],
    checkpoints: &[ResidentCheckpoint],
    cycle: &str,
) -> Result<String, String> {
    use orbit_types::workflow::{
        CONTINUITY_REASON_CREW_CHANGED, CONTINUITY_REASON_NO_SAVED_CONVERSATION,
        CONTINUITY_REASON_PROVIDER_CANNOT_RESUME, RESIDENT_CONVERSATION_REF_EVENT,
        ResidentConversationNote,
    };
    if let Some(reason) = continuity_rebuild_reason(history, cycle) {
        return Err(reason);
    }
    // The newest event wins: a rebuild after the newest recorded conversation
    // means that conversation was rejected, and no later cycle recorded a new
    // one (a fresh fallback may emit no ID), so it must not be retried.
    let mut recorded = None;
    let mut rebuilt_cycle = None;
    for entry in history.iter().rev() {
        if entry.event == RESIDENT_CONVERSATION_REF_EVENT {
            let note = entry
                .note
                .as_deref()
                .and_then(|note| serde_json::from_str::<ResidentConversationNote>(note).ok());
            if let Some(note) = note.filter(|note| note.cycle != cycle) {
                recorded = Some((note.crew, note.reference));
                break;
            }
        } else if entry.event == RESIDENT_CONTINUITY_REBUILT_EVENT {
            let note = entry.note.as_deref().map(ResidentContinuityNote::parse);
            if let Some(note) = note.filter(|note| note.cycle != cycle) {
                rebuilt_cycle = Some(note.cycle);
                break;
            }
        }
    }
    let saved = recorded.or_else(|| {
        let last = checkpoints
            .iter()
            .rev()
            .find(|c| c.outcome != "unchanged")?;
        // A checkpoint older than the rebuild may carry the rejected reference.
        if rebuilt_cycle.is_some_and(|rebuilt| last.cycle != rebuilt) {
            return None;
        }
        Some((last.crew.clone(), last.conversation_ref.clone()?))
    });
    // With no saved reference, a crew that cannot resume names its limit: the
    // missing record is only the cause for a crew that could have resumed.
    let saved = saved.filter(|(_, reference)| !reference.trim().is_empty());
    let Some((crew, reference)) = saved else {
        let reason = if crew_can_resume {
            CONTINUITY_REASON_NO_SAVED_CONVERSATION
        } else {
            CONTINUITY_REASON_PROVIDER_CANNOT_RESUME
        };
        return Err(reason.into());
    };
    let reference = reference.trim();
    if crew != mandate.crew {
        return Err(CONTINUITY_REASON_CREW_CHANGED.into());
    }
    if !crew_can_resume {
        return Err(CONTINUITY_REASON_PROVIDER_CANNOT_RESUME.into());
    }
    Ok(reference.to_string())
}

/// The mandate's checkpoints with their comment timestamps, oldest first.
pub(crate) fn checkpoints_with_times(
    task_id: &str,
    comments: &[TaskComment],
) -> Vec<(DateTime<Utc>, ResidentCheckpoint)> {
    comments
        .iter()
        .filter_map(|comment| checkpoint_with_time(task_id, comment))
        .collect()
}

/// The last matching checkpoint in comment order, scanning from the end.
pub(crate) fn latest_checkpoint_with_time(
    task_id: &str,
    comments: &[TaskComment],
) -> Option<(DateTime<Utc>, ResidentCheckpoint)> {
    comments
        .iter()
        .rev()
        .find_map(|comment| checkpoint_with_time(task_id, comment))
}

pub(in crate::app::resident) fn checkpoint_with_time(
    task_id: &str,
    comment: &TaskComment,
) -> Option<(DateTime<Utc>, ResidentCheckpoint)> {
    match ResidentComment::parse(&comment.message).ok()? {
        ResidentComment::Checkpoint(record) if record.mandate == task_id => {
            Some((comment.at, *record))
        }
        _ => None,
    }
}

/// The mandate's checkpoints, oldest first.
pub(crate) fn checkpoints(task_id: &str, comments: &[TaskComment]) -> Vec<ResidentCheckpoint> {
    checkpoints_with_times(task_id, comments)
        .into_iter()
        .map(|(_, checkpoint)| checkpoint)
        .collect()
}

/// Whether a mandate is stalled at `now`: no checkpoint (or, never having
/// checkpointed, no first one since the task was created) for twice its
/// heartbeat, or its last three checkpoints all `incomplete`. Callers ask
/// only for an active mandate: a paused or taken-over one is meant to wait.
pub(crate) fn resident_stall(
    task: &Task,
    mandate: &ResidentMandate,
    comments: &[TaskComment],
    now: DateTime<Utc>,
) -> Option<ResidentStall> {
    let written: Vec<(DateTime<Utc>, String)> = checkpoints_with_times(task.id.as_str(), comments)
        .into_iter()
        .map(|(at, record)| (at, record.outcome))
        .collect();
    let last_checkpoint_at = written.last().map(|(at, _)| *at);
    let tail: Vec<&(DateTime<Utc>, String)> =
        written.iter().rev().take(STALLED_INCOMPLETE_RUN).collect();
    if tail.len() == STALLED_INCOMPLETE_RUN
        && tail.iter().all(|(_, outcome)| outcome == "incomplete")
    {
        return Some(ResidentStall {
            reason: format!("its last {STALLED_INCOMPLETE_RUN} cycles were all incomplete"),
            since: tail.last().map_or(now, |(at, _)| *at),
            last_checkpoint_at,
        });
    }
    let since = last_checkpoint_at.unwrap_or(task.created_at);
    let limit = Duration::minutes(2 * i64::from(mandate.cadence.heartbeat_minutes));
    (now - since >= limit).then(|| ResidentStall {
        reason: match last_checkpoint_at {
            Some(_) => format!(
                "no checkpoint for over twice its {}-minute heartbeat",
                mandate.cadence.heartbeat_minutes
            ),
            None => format!(
                "no first checkpoint within twice its {}-minute heartbeat",
                mandate.cadence.heartbeat_minutes
            ),
        },
        since,
        last_checkpoint_at,
    })
}

fn digest_of(value: &serde_json::Value) -> String {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    format!("sha256:{}", orbit_types::identity::sha256_hex(bytes))
}

/// Comments a cycle reacts to: everything but the resident's own
/// checkpoints, requests and cycle-run comments, and, while a cycle was
/// live (until it cleared, was replaced, or its lease expired), only
/// comments attested as a person's (so neither the live cycle's own writes
/// nor other programs wake the mandate).
fn wake_comments(comments: &[TaskComment], cycles: &[StartedCycle]) -> Vec<serde_json::Value> {
    comments
        .iter()
        .filter(|comment| {
            match ResidentComment::parse(&comment.message) {
                Ok(ResidentComment::Answer(_)) => return true,
                Ok(ResidentComment::Checkpoint(_) | ResidentComment::Request(_)) => return false,
                Err(_) => {}
            }
            if is_cycle_own_comment(comment, cycles) {
                return false;
            }
            let during_live_cycle = cycles
                .iter()
                .any(|cycle| comment.at >= cycle.at && comment.at <= cycle.active_until());
            !during_live_cycle || is_human_wake_comment(comment)
        })
        .map(|comment| {
            json!([
                comment.at,
                comment.by,
                orbit_types::identity::sha256_hex(comment.message.as_bytes())
            ])
        })
        .collect()
}

/// Whether `comment` was written by one of the mandate's own cycle runs.
fn is_cycle_own_comment(comment: &TaskComment, cycles: &[StartedCycle]) -> bool {
    comment
        .actor
        .as_deref()
        .and_then(|actor| actor.job_run_id.as_deref())
        .is_some_and(|run_id| cycles.iter().any(|cycle| cycle.live.run_id == run_id))
}

/// Whether `comment` is attested as a person's write rather than a cycle run,
/// agent session, automation routine or unidentified caller. Older records
/// without structured `actor` metadata fall back to [`is_human_label`].
fn is_human_wake_comment(comment: &TaskComment) -> bool {
    let by = comment.by.trim();
    match comment.actor.as_deref() {
        Some(actor) => {
            actor.actor_kind == RecordActorKind::Human
                && actor.job_run_id.is_none()
                && is_human_attributed_task_actor(by)
                && !matches!(by, "agent" | "workflow" | "unknown")
                && !(by.starts_with("human:") && !is_human_label(by))
        }
        None => is_human_label(by),
    }
}

/// When the mandate's next unprompted cycle is due after the last cycle
/// started at `started`: its last checkpoint's planned `next_wake`, clamped
/// between the floor and the heartbeat, or the heartbeat when the last
/// cycle left no checkpoint of its own or ended `incomplete` (a synthesized
/// or failed cycle's plan is not the resident's).
pub(super) fn planned_wake_at(
    mandate: &ResidentMandate,
    started: &StartedCycle,
    last: Option<&ResidentCheckpoint>,
) -> DateTime<Utc> {
    let floor = started.at + Duration::minutes(i64::from(mandate.cadence.floor_minutes));
    let heartbeat = started.at + Duration::minutes(i64::from(mandate.cadence.heartbeat_minutes));
    match last {
        Some(checkpoint)
            if checkpoint.cycle == started.live.cycle && checkpoint.outcome != "incomplete" =>
        {
            checkpoint
                .next_wake
                .not_before
                .clamp(floor, heartbeat.max(floor))
        }
        _ => heartbeat,
    }
}

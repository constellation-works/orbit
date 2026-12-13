//! Attribution and correlation of the source records behind the intervention count.

use chrono::{DateTime, Duration, Utc};
use orbit_types::identity::{RecordActor, RecordActorKind};
use orbit_types::task::{TaskComment, TaskDecision, TaskHistoryEntry, TaskWriteSurface};
use orbit_types::workflow::ResidentComment;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::window::DecisionAnswers;
use crate::app::resident::control::{
    RESIDENT_CONTROL_EVENT, ResidentControlAction, ResidentControlEntry,
};
use crate::app::task;

const REQUEUE_COMMENT_WINDOW: Duration = Duration::seconds(5);

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Attribution {
    Human,
    Relayed,
    OwnerCli,
    Agent,
    Automation,
    Uncertain,
}

#[derive(Serialize)]
struct Event {
    task_id: String,
    at: DateTime<Utc>,
    by: String,
    kind: String,
    attribution: Attribution,
    #[serde(skip_serializing_if = "Option::is_none")]
    actor: Option<Box<RecordActor>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    surface: Option<TaskWriteSurface>,
    #[serde(skip_serializing_if = "Option::is_none")]
    caller: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    history_event: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    related_event: Option<usize>,
}

impl Event {
    fn counts(&self) -> bool {
        self.related_event.is_none()
            && matches!(self.attribution, Attribution::Human | Attribution::Relayed)
    }
}

#[derive(Default)]
pub(super) struct Interventions {
    events: Vec<Event>,
}

impl Interventions {
    pub(super) fn times(&self) -> impl Iterator<Item = DateTime<Utc>> + '_ {
        self.events
            .iter()
            .filter(|event| event.counts())
            .map(|event| event.at)
    }

    pub(super) fn report(&self, active_days: f64) -> Value {
        let items: Vec<_> = self.events.iter().filter(|event| event.counts()).collect();
        let count = items.len();
        json!({
            "count": count,
            "total": count,
            "per_mandate": count,
            "per_mandate_day": count as f64 / active_days,
            "active_days": active_days,
            "items": items,
            "raw_event_count": self.events.len(),
            "raw_events": self.events,
        })
    }

    pub(super) fn record_task(
        &mut self,
        task_id: &str,
        comments: &[TaskComment],
        history: &[TaskHistoryEntry],
        (start, end): (DateTime<Utc>, DateTime<Utc>),
    ) {
        let answers = DecisionAnswers::from_history(history);
        let mut candidates: Vec<_> = comments
            .iter()
            .filter(|comment| (start..=end).contains(&comment.at))
            .filter_map(|comment| Candidate::comment(task_id, comment, &answers))
            .chain(
                history
                    .iter()
                    .filter(|entry| (start..=end).contains(&entry.at))
                    .filter_map(|entry| Candidate::history(task_id, entry, &answers)),
            )
            .collect();
        candidates.sort_by_key(|candidate| candidate.event.at);
        link_comments(&mut candidates);
        self.extend(Self {
            events: candidates
                .into_iter()
                .map(|candidate| candidate.event)
                .collect(),
        });
    }

    pub(super) fn extend(&mut self, other: Self) {
        let offset = self.events.len();
        self.events
            .extend(other.events.into_iter().map(|mut event| {
                if let Some(index) = &mut event.related_event {
                    *index += offset;
                }
                event
            }));
    }

    pub(super) fn sort_by_time(&mut self) {
        let mut ordered: Vec<_> = std::mem::take(&mut self.events)
            .into_iter()
            .enumerate()
            .collect();
        ordered.sort_by_key(|(_, event)| event.at);
        let mut positions = vec![0; ordered.len()];
        for (index, (old_index, _)) in ordered.iter().enumerate() {
            positions[*old_index] = index;
        }
        self.events = ordered
            .into_iter()
            .map(|(_, mut event)| {
                event.related_event = event.related_event.map(|index| positions[index]);
                event
            })
            .collect();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Link<'a> {
    Operation(&'a str),
    RequeueReason(&'a str),
}

struct Candidate<'a> {
    event: Event,
    link: Option<Link<'a>>,
}

impl<'a> Candidate<'a> {
    fn comment(task_id: &str, comment: &'a TaskComment, answers: &DecisionAnswers) -> Option<Self> {
        let (kind, link) = match ResidentComment::parse(&comment.message) {
            Ok(ResidentComment::Answer(answer)) if answer.request_id.is_none() => {
                ("unprompted_relay", None)
            }
            Ok(_) => return None,
            Err(_) if answers.is_answer_comment(comment) => return None,
            Err(_) => {
                let link = operation_link(comment.operation_id.as_deref()).or_else(|| {
                    if task::is_requeue_record(comment) {
                        return comment
                            .message
                            .split_once(": ")
                            .map(|(_, reason)| Link::RequeueReason(reason));
                    }
                    None
                });
                ("comment", link)
            }
        };
        let actor = comment.actor.as_deref();
        let surface = actor.and_then(|actor| actor.write_surface);
        let attribution = if kind == "unprompted_relay" {
            Attribution::Relayed
        } else {
            attribution(actor, surface)
        };
        Some(Self {
            event: Event {
                task_id: task_id.into(),
                at: comment.at,
                by: comment.by.clone(),
                kind: kind.into(),
                attribution,
                actor: comment.actor.clone(),
                surface,
                caller: actor.and_then(|actor| actor.write_caller.clone()),
                history_event: None,
                operation_id: comment.operation_id.clone(),
                related_event: None,
            },
            link,
        })
    }

    fn history(
        task_id: &str,
        entry: &'a TaskHistoryEntry,
        answers: &DecisionAnswers,
    ) -> Option<Self> {
        let control = if entry.event == RESIDENT_CONTROL_EVENT {
            let control: ResidentControlEntry =
                serde_json::from_str(entry.note.as_deref()?).ok()?;
            if !matches!(
                control.action,
                ResidentControlAction::Stop | ResidentControlAction::Takeover
            ) {
                return None;
            }
            Some(control)
        } else {
            None
        };
        let kind = match &control {
            Some(control) => control.action.as_str(),
            None => history_kind(entry, answers)?,
        };
        let link = operation_link(entry.operation_id.as_deref()).or_else(|| {
            (entry.event == "operator_requeued")
                .then_some(entry.note.as_deref()?)?
                .strip_prefix("requeued")?
                .split_once(": ")
                .map(|(_, reason)| Link::RequeueReason(reason))
        });
        let actor = entry.actor.as_deref();
        let surface = history_surface(entry);
        let attribution = match history_attribution(entry) {
            Attribution::Uncertain
                if surface.is_none()
                    && actor.is_none_or(|actor| {
                        matches!(
                            actor.actor_kind,
                            RecordActorKind::Human | RecordActorKind::Unknown
                        )
                    })
                    && control.is_some_and(|control| {
                        control.human_actor && control.by == entry.by && control.by != "unknown"
                    }) =>
            {
                Attribution::Human
            }
            attribution => attribution,
        };
        Some(Self {
            event: Event {
                task_id: task_id.into(),
                at: entry.at,
                by: entry.by.clone(),
                kind: kind.into(),
                attribution,
                actor: entry.actor.clone(),
                surface,
                caller: entry
                    .caller
                    .clone()
                    .or_else(|| actor.and_then(|actor| actor.write_caller.clone())),
                history_event: Some(entry.event.clone()),
                operation_id: entry.operation_id.clone(),
                related_event: None,
            },
            link,
        })
    }
}

fn history_kind<'a>(entry: &'a TaskHistoryEntry, answers: &DecisionAnswers) -> Option<&'a str> {
    if matches!(
        entry.event.as_str(),
        "created" | "decision_answered" | "decision_requested"
    ) || entry.event.starts_with("resident_")
        || answers.is_answer_effect(entry)
    {
        return None;
    }
    if ["requeue", "cancel", "stop", "takeover"]
        .iter()
        .any(|kind| entry.event.contains(kind))
    {
        return Some(&entry.event);
    }
    (entry.from_status.is_some() || entry.to_status.is_some()).then_some("status_change")
}

fn operation_link(operation_id: Option<&str>) -> Option<Link<'_>> {
    operation_id
        .filter(|id| !id.trim().is_empty())
        .map(Link::Operation)
}

fn history_surface(entry: &TaskHistoryEntry) -> Option<TaskWriteSurface> {
    entry
        .surface
        .or_else(|| entry.actor.as_ref()?.write_surface)
}

fn history_attribution(entry: &TaskHistoryEntry) -> Attribution {
    if matches!(entry.decision, Some(TaskDecision::DrainApproved { .. })) {
        return Attribution::Automation;
    }
    attribution(entry.actor.as_deref(), history_surface(entry))
}

pub(super) fn is_human_history(entry: &TaskHistoryEntry) -> bool {
    history_attribution(entry) == Attribution::Human
}

fn attribution(actor: Option<&RecordActor>, surface: Option<TaskWriteSurface>) -> Attribution {
    match (actor.map(|actor| actor.actor_kind), surface) {
        (Some(RecordActorKind::AgentSession | RecordActorKind::JobRun), _) => Attribution::Agent,
        (Some(RecordActorKind::Routine), _) => Attribution::Automation,
        (Some(RecordActorKind::Human), Some(TaskWriteSurface::Web)) => Attribution::Human,
        (_, Some(TaskWriteSurface::Cli)) => Attribution::OwnerCli,
        _ => Attribution::Uncertain,
    }
}

fn link_comments(candidates: &mut [Candidate<'_>]) {
    // The slice belongs to a single task. Match only a unique comment/action
    // pair, even when multiple decisions reuse the same requeue reason.
    let mut by_link: BTreeMap<_, (Vec<_>, Vec<_>)> = BTreeMap::new();
    for (index, candidate) in candidates.iter().enumerate() {
        if let Some(link) = candidate.link {
            let (comments, actions) = by_link
                .entry((candidate.event.by.as_str(), link))
                .or_default();
            if candidate.event.history_event.is_some() {
                actions.push(index);
            } else {
                comments.push(index);
            }
        }
    }
    let mut matches = vec![None; candidates.len()];
    let mut action_matches = vec![0; candidates.len()];
    for ((_, link), (comments, actions)) in by_link {
        for comment_index in comments {
            let comment = &candidates[comment_index].event;
            let nearby_actions = match link {
                Link::Operation(_) => &actions[..],
                Link::RequeueReason(_) => {
                    let closest =
                        actions.partition_point(|&index| candidates[index].event.at < comment.at);
                    let farthest = actions.partition_point(|&index| {
                        candidates[index].event.at - comment.at <= REQUEUE_COMMENT_WINDOW
                    });
                    &actions[closest..farthest]
                }
            };
            let mut matching_actions = nearby_actions
                .iter()
                .copied()
                .filter(|&index| compatible_writers(comment, &candidates[index].event));
            let Some(first) = matching_actions.next() else {
                continue;
            };
            action_matches[first] += 1;
            if let Some(second) = matching_actions.next() {
                action_matches[second] += 1;
                for index in matching_actions {
                    action_matches[index] += 1;
                }
            } else {
                matches[comment_index] = Some(first);
            }
        }
    }
    for (candidate, matched) in candidates.iter_mut().zip(matches) {
        candidate.event.related_event = matched.filter(|&index| action_matches[index] == 1);
    }
}

fn compatible_writers(comment: &Event, action: &Event) -> bool {
    (comment.attribution != Attribution::Human || action.attribution == Attribution::Human)
        && (comment.surface.is_none()
            || action.surface.is_none()
            || comment.surface == action.surface)
        && (comment.caller.is_none() || action.caller.is_none() || comment.caller == action.caller)
        && match (&comment.actor, &action.actor) {
            (Some(comment), Some(action)) => {
                comment.actor_kind == action.actor_kind
                    && comment.label == action.label
                    && comment.job_run_id == action.job_run_id
                    && comment.session_id == action.session_id
            }
            _ => true,
        }
}

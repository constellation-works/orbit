//! A landing stop that has stood thirty minutes asks the operator [ORB-34192].
//!
//! The owner pass ([`super::auto_land`]) records a [`LandingFollowUp`] when it
//! leaves a review pull request unmerged. This module turns a stop that still
//! stands into one decision request:
//!
//! - the code asks: every code but `completion_not_authorized`, whose merge
//!   was always the operator's and has its own approval gate;
//! - the pass first recorded a stop for the same pull request and head (for
//!   `ambiguous_delivery_pull_requests`, the same set of open pull requests)
//!   at least [`STALLED_REVIEW_AFTER`] ago: an admitted repair would have made
//!   the delivery live or pushed a new head, so a stop that old is one no
//!   automatic repair took;
//! - the stop is not a wait: `required_checks_failed` does not ask while the
//!   task holds a base hold for the head (`pr_auto_fix_base_red`, or a
//!   `ci_base_suspect` no later reclassification withdrew). Only the task's
//!   own holds are read: the base branch's check state needs a forge call the
//!   pass does not make, so a red base no hold records is not seen;
//! - no request was asked for the identity before.
//!
//! The request is an `agent_request` (an `act_request` once an option carries an
//! act) raised as `owner-landing` on a
//! human-crew holder task tagged [`LANDING_STOP_DECISION_TAG`], never on the
//! delivery task: an open request there would stop the owner pass from merging
//! a pull request that turns green. The holder's description carries what was
//! read and ends with the stop's identity line, so a pass that finds an open
//! holder with that line reuses it: a raise a decision cap refused, a crash
//! between filing and raising, and a request that expired all replay to the
//! same holder. The delivery task records one [`LANDING_STOP_ASKED_EVENT`]
//! entry per identity; with that entry and no open holder, the stop was
//! answered or cleared and is not asked again. A workspace lock serializes
//! the filing and the raise.
//!
//! Answering records the choice and completes the holder. Two options carry
//! an act that calls the guarded entry point itself, so every landing guard
//! still decides: the repair (`orbit.task.recover` `resume_delivery`) and the
//! discard (`orbit.task.recover` `requeue` with `discard_candidate`). "Finish
//! it by hand" and "Leave it" carry none. Each pass also reads every open
//! holder and archives it once its delivery task left `review`, its pull
//! request closed or its head moved; archiving supersedes the request bound
//! to the holder's revision.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{
    AgentDecisionOptionInput, DecisionGate, DecisionRequestState, Task, TaskHistoryEntry,
    TaskStatus,
};
use orbit_types::workflow::{
    CI_BASE_SUSPECT_EVENT, CI_BASE_SUSPECT_RECLASSIFIED_EVENT, CiBaseSuspectReclassification,
    CiBaseSuspectRecord, PR_AUTO_FIX_BASE_RED_EVENT, PR_AUTO_FIX_BUDGET, PrAutoFixBaseRed,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;

use super::auto_land::{
    AMBIGUOUS_DELIVERY_CODE, AUTO_LAND_ACTOR, COMPLETION_NOT_AUTHORIZED_CODE,
    LANDING_FOLLOW_UP_EVENT, LandingFollowUp,
};
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::{
    AgentDecisionRaise, TaskAddParams, TaskRecordUpdateParams, TaskRecords, TaskRunReadPort,
    TaskUpdateParams, has_execution_plan, in_progress_transition_requires_plan,
};
use crate::runtime::Run;
use crate::runtime::task_pr_forge::TaskPrForge;

/// How long a review delivery's stop must stand before it counts as stalled:
/// the age at which a conflict or failed checks become a stalled review
/// delivery in attention, and a landing stop asks.
pub(crate) const STALLED_REVIEW_AFTER: chrono::Duration = chrono::Duration::minutes(30);

/// History event on the delivery task recording that a landing stop asked.
/// The note is a [`LandingStopAsked`].
pub const LANDING_STOP_ASKED_EVENT: &str = "landing_stop_asked";

/// Tag on the human-crew task that holds a landing stop's decision request.
pub const LANDING_STOP_DECISION_TAG: &str = "landing-stop-decision";

/// Leads the line of a holder's description that carries the stop identity.
const IDENTITY_PREFIX: &str = "Stop identity: ";

/// The record a landing stop that asked leaves on its delivery task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingStopAsked {
    /// The stop identity: delivery task, pull request (or the sorted open
    /// set, for an ambiguity) and head.
    pub identity: String,
    /// The follow-up code the stop asked under.
    pub code: String,
    /// The human-crew task holding the request.
    pub holder: String,
    /// The request raised on it; absent while a decision cap refuses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

impl LandingStopAsked {
    /// The delivery task's update recording this ask, while it is in review.
    fn history_update(&self) -> Result<TaskRecordUpdateParams, OrbitError> {
        let note = serde_json::to_string(self)
            .map_err(|error| OrbitError::Execution(format!("landing stop ask: {error}")))?;
        Ok(TaskRecordUpdateParams {
            actor: AUTO_LAND_ACTOR.to_string(),
            append_history: vec![
                TaskHistoryEntry::new(Utc::now(), AUTO_LAND_ACTOR, LANDING_STOP_ASKED_EVENT)
                    .with_note(Some(note)),
            ],
            expected_status: Some(vec![TaskStatus::Review]),
            ..Default::default()
        })
    }
}

/// An open landing-stop request on a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenLandingStopRequest {
    /// The human-crew holder task.
    pub(crate) holder: String,
    /// The open decision request raised on it.
    pub(crate) request_id: String,
}

/// Reads the landing stops the owner pass has asked about.
pub(crate) struct LandingStops<'a>(pub(crate) &'a Run);

impl LandingStops<'_> {
    /// The open landing-stop request that covers pull request `number`, if any.
    /// A holder is archived once its head moves, so an open one with an open
    /// request is for the pull request's current head.
    pub(crate) fn open_request_for_pull(
        &self,
        number: u64,
    ) -> Result<Option<OpenLandingStopRequest>, OrbitError> {
        for listed in task::list_task_metadata_with_any_tag(self.0.stored(), &holder_tag())? {
            if listed.status.is_terminal() {
                continue;
            }
            let holder = task::get_task(self.0.stored(), &listed.id)?;
            let covers = parse_identity(&holder.description)
                .is_some_and(|identity| identity.pulls.contains(&number));
            if !covers {
                continue;
            }
            let open = task::get_task_decision_requests(self.0, &holder.id)?
                .into_iter()
                .find(|request| {
                    is_stop_gate(request.gate) && request.state == DecisionRequestState::Open
                });
            if let Some(request) = open {
                return Ok(Some(OpenLandingStopRequest {
                    holder: holder.id,
                    request_id: request.id,
                }));
            }
        }
        Ok(None)
    }
}

/// The delivery run whose stop the pass judged.
pub(super) struct StoppedDelivery<'a> {
    /// The completion-authorised run the pass acts on.
    pub(super) run_id: &'a str,
    /// It ended `held`, not `success`.
    pub(super) held: bool,
    /// It is a claimed follower's delivery, which operator source repair
    /// refuses.
    pub(super) claimed: bool,
}

/// A holder's stop, read back from its identity line.
struct HolderIdentity {
    task_id: String,
    pulls: Vec<u64>,
    head: Option<String>,
}

/// One stop: the pull requests and head it was judged at.
struct Stop<'a> {
    task: &'a Task,
    follow_up: &'a LandingFollowUp,
    /// One pull request, or every open one for an ambiguity, sorted.
    pulls: Vec<u64>,
    since: DateTime<Utc>,
    run_id: &'a str,
    held: bool,
    claimed: bool,
    repairs_spent: u32,
}

impl Stop<'_> {
    fn code(&self) -> &str {
        &self.follow_up.code
    }

    fn identity(&self) -> String {
        stop_identity(
            &self.task.id,
            &self.pulls,
            self.follow_up.head_sha.as_deref(),
        )
    }

    fn pull_requests(&self) -> String {
        self.pulls
            .iter()
            .map(|number| format!("#{number}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn head(&self) -> &str {
        self.follow_up.head_sha.as_deref().map_or("unknown", short)
    }

    fn repairs_left(&self) -> u32 {
        PR_AUTO_FIX_BUDGET.saturating_sub(self.repairs_spent)
    }

    /// A conflict or failed checks: the codes a repair answers.
    fn repairable(&self) -> bool {
        matches!(
            self.code(),
            "required_checks_failed" | "pull_request_conflicting"
        )
    }

    /// A repair the owner's own delivery run may take: repairable, a repair
    /// left and not a claimed follower's. Whether the task may take it is
    /// [`Self::plan_admits_repair`]'s question.
    fn repair_in_reach(&self) -> bool {
        self.repairable() && self.repairs_left() > 0 && !self.claimed
    }

    /// The plan check source repair admission applies to the task's lifecycle:
    /// a task not picked up from backlog or in-progress needs an execution plan.
    fn plan_admits_repair(&self) -> bool {
        !in_progress_transition_requires_plan(self.task.status)
            || has_execution_plan(&self.task.plan)
    }

    /// What stopped the landing, as one clause.
    fn reason(&self) -> &'static str {
        match self.code() {
            "required_checks_failed" => "required checks failed on its head",
            "pull_request_conflicting" => "it conflicts with its base",
            "publication_identity_changed" => {
                "it no longer matches the revision its delivery run published"
            }
            "review_not_settled" => "the required pre-landing review does not cover its head",
            "merge_refused" => "the forge refused to merge it",
            AMBIGUOUS_DELIVERY_CODE => "several open pull requests deliver the task",
            _ => "the owner landing could not merge it",
        }
    }

    /// The runbook's next step for the code, in a person's words.
    fn next_step(&self) -> String {
        let task = &self.task.id;
        match self.code() {
            "required_checks_failed" => "Fix PR on the dashboard, or repair it by hand.".into(),
            "pull_request_conflicting" => "Fix PR on the dashboard, or rebase it.".into(),
            "publication_identity_changed" => format!(
                "Check the new head, then discard the candidate with `orbit task update {task} \
                 --status backlog --discard-candidate`."
            ),
            "review_not_settled" => "Requeue the task for review.".into(),
            "merge_refused" => "Read the forge's reason and merge by hand.".into(),
            AMBIGUOUS_DELIVERY_CODE => "Close all but the pull request to land.".into(),
            _ => "Read the follow-up on the task and act on it.".into(),
        }
    }

    fn title(&self) -> String {
        if self.code() == AMBIGUOUS_DELIVERY_CODE {
            format!("Decide which pull request of {} lands", self.task.id)
        } else {
            format!(
                "Decide pull request #{} of {}, stopped at {}",
                self.follow_up.pull_request,
                self.task.id,
                self.head()
            )
        }
    }

    /// The question of the one request, within the raise's bound.
    fn question(&self) -> String {
        let subject = if self.code() == AMBIGUOUS_DELIVERY_CODE {
            format!(
                "The owner landing merges none of {}'s open pull requests ({})",
                self.task.id,
                self.pull_requests()
            )
        } else {
            format!(
                "The owner landing has not merged pull request #{} of {} at head {}: {}",
                self.follow_up.pull_request,
                self.task.id,
                self.head(),
                self.reason()
            )
        };
        let plan = if self.repair_withheld_for_plan() {
            format!(
                " Repair in place needs an execution plan, and {} has none.",
                self.task.id
            )
        } else {
            String::new()
        };
        format!(
            "{subject}. The stop has stood since {} and no automatic repair took it.{plan} What \
             should happen to it?",
            self.since.format("%Y-%m-%d %H:%MZ")
        )
    }

    /// Whether the repair is in reach but withheld because the task has no
    /// plan: the request then says so, and recommends another option.
    fn repair_withheld_for_plan(&self) -> bool {
        self.repair_in_reach() && !self.plan_admits_repair()
    }

    /// Spec §3: repair in place while a repair is left of a conflict or failed
    /// checks, for a held or succeeded owner-local run, and the task has the
    /// plan source repair admission requires; a claimed follower's delivery is
    /// finished by hand, as operator source repair refuses it. Otherwise
    /// discard for a moved publication, a spent budget or a repair withheld
    /// for want of a plan, and finish by hand for the rest. Leaving it is never
    /// recommended.
    fn options(&self) -> Vec<AgentDecisionOptionInput> {
        let task = &self.task.id;
        let repairable = self.repairable();
        let claimed_repair = repairable && self.claimed;
        let repair = self.repair_in_reach() && self.plan_admits_repair();
        let discard = !repair
            && !claimed_repair
            && (repairable || self.code() == "publication_identity_changed");
        let by_hand = !repair && !discard;
        let mut options = Vec::with_capacity(4);
        if repair {
            options.push(option(
                "Repair it in place",
                format!(
                    "Starts a source repair of the pull request; {} of its {PR_AUTO_FIX_BUDGET} \
                     repairs are left",
                    self.repairs_left()
                ),
                true,
                vec![self.repair_act()],
            ));
        }
        options.push(option(
            "Discard the candidate and run the task again",
            format!(
                "Requeue {task} discarding its candidate: the pull request closes and the next \
                 run implements fresh and publishes a new one"
            ),
            discard,
            vec![self.discard_act()],
        ));
        options.push(option(
            "Finish it by hand",
            self.next_step(),
            by_hand,
            Vec::new(),
        ));
        options.push(option(
            "Leave it",
            "Nothing changes; the stop stays listed in orbit attention".to_string(),
            false,
            Vec::new(),
        ));
        options
    }

    /// The repair's act: a source repair of the stopped delivery run, through
    /// the operator's `resume_delivery`, which keeps its own admission checks.
    fn repair_act(&self) -> serde_json::Value {
        json!({
            "kind": "orbit",
            "tool": "orbit.task.recover",
            "input": {
                "action": "resume_delivery",
                "id": self.task.id,
                "run_id": self.run_id,
                "diagnosis": format!(
                    "Landing stop `{}` on pull request #{} at head {}: {}.",
                    self.code(),
                    self.follow_up.pull_request,
                    self.head(),
                    self.reason()
                ),
            },
            "reason": format!(
                "The operator chose to repair the stopped landing of {}.",
                self.task.id
            ),
        })
    }

    /// The discard's act: the operator requeue that discards the candidate,
    /// closing its pull request, through the requeue's own admission checks.
    fn discard_act(&self) -> serde_json::Value {
        let reason = format!(
            "Landing stop `{}` on pull request #{} at head {}: {}.",
            self.code(),
            self.follow_up.pull_request,
            self.head(),
            self.reason()
        );
        json!({
            "kind": "orbit",
            "tool": "orbit.task.recover",
            "input": {
                "action": "requeue",
                "id": self.task.id,
                "discard_candidate": true,
                "reason": reason,
            },
            "reason": format!(
                "The operator chose to discard the candidate of {} and run it again.",
                self.task.id
            ),
        })
    }

    /// The human-crew task that holds the stop's request.
    fn holder(&self, crew: &str) -> TaskAddParams {
        task::decision_holder_params(
            self.title(),
            self.description(),
            LANDING_STOP_DECISION_TAG,
            &[&self.task.id],
            crew,
        )
    }

    fn description(&self) -> String {
        let run_end = if self.held { "held" } else { "succeeded" };
        let subject = if self.code() == AMBIGUOUS_DELIVERY_CODE {
            format!("- Pull requests: {}.", self.pull_requests())
        } else {
            format!(
                "- Pull request: #{} at head {}.",
                self.follow_up.pull_request,
                self.follow_up.head_sha.as_deref().unwrap_or("unknown")
            )
        };
        format!(
            "The owner landing left a review pull request of {task} unmerged, and the stop has \
             stood since {since}.\n\n\
             - Stop: `{code}`: {detail}\n\
             {subject}\n\
             - First recorded: {since}.\n\
             - Delivery run: {run}, which {run_end} with completion authority.\n\
             - Automatic repairs spent: {spent} of {PR_AUTO_FIX_BUDGET}.\n\
             - Next step: {next}\n\n\
             Answer the decision request on this task to record the choice. Repairing and \
             discarding run their call through its usual entry point, which refuses what its \
             guards refuse; finishing by hand and leaving it apply nothing. Orbit archives this \
             task when {task} leaves review, the pull request closes or its head moves.\n\n\
             {identity}",
            task = self.task.id,
            since = self
                .since
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            code = self.code(),
            detail = self.follow_up.detail,
            run = self.run_id,
            spent = self.repairs_spent,
            next = self.next_step(),
            identity = identity_line(&self.identity()),
        )
    }
}

/// Raise the stop's decision request when it has stood long enough and asks;
/// otherwise do nothing. Under the workspace lock, with the delivery task's
/// history read again: reuse the open holder carrying the stop's identity, or
/// file one when the stop never asked; raise its request when it holds none
/// open; and record the ask on the delivery task once.
pub(super) fn ask_when_stood(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    follow_up: &LandingFollowUp,
    pulls: &[u64],
    delivery: &StoppedDelivery<'_>,
) -> Result<(), OrbitError> {
    let Some(since) = stood_since(history, follow_up) else {
        return Ok(());
    };
    let mut pulls = pulls.to_vec();
    pulls.sort_unstable();
    pulls.dedup();
    let repairs_spent =
        TaskJob(rt).pr_repairs_spent(history, &follow_up.pull_request.to_string())?;
    let stop = Stop {
        task,
        follow_up,
        pulls,
        since,
        run_id: delivery.run_id,
        held: delivery.held,
        claimed: delivery.claimed,
        repairs_spent,
    };
    rt.stored().ensure_coordination_task_write_permitted()?;
    let identity = stop.identity();
    let lock_target = rt
        .base()
        .paths()
        .orbit_dir
        .join("tasks/landing-stop-decision");
    orbit_common::fs::io::with_exclusive_file_lock(
        &lock_target,
        "landing stop decision",
        || -> Result<(), OrbitError> {
            let history = task::get_task_history(rt.stored(), &task.id)?;
            let asked = recorded_ask(&history, &identity);
            let mut holder = None;
            for listed in task::list_task_metadata_with_any_tag(rt.stored(), &holder_tag())? {
                if listed.status.is_terminal() {
                    continue;
                }
                let listed = task::get_task(rt.stored(), &listed.id)?;
                if listed
                    .description
                    .lines()
                    .any(|line| line == identity_line(&identity))
                {
                    holder = Some(listed);
                    break;
                }
            }
            let holder = match (holder, &asked) {
                (Some(holder), _) => holder.id,
                // Answered, or cleared and archived: never asked again.
                (None, Some(_)) => return Ok(()),
                (None, None) => {
                    let Some(crew) =
                        task::decision_human_crew(rt.base().configured_crew_registry_projection())
                    else {
                        tracing::warn!(
                            target: "orbit.core.external_merge",
                            task_id = %task.id,
                            "no human crew is configured to hold the landing stop's decision"
                        );
                        return Ok(());
                    };
                    task::add_task(rt, stop.holder(&crew))?.id
                }
            };
            let open = task::get_task_decision_requests(rt, &holder)?
                .into_iter()
                .find(|request| {
                    is_stop_gate(request.gate) && request.state == DecisionRequestState::Open
                });
            let request_id = match open {
                Some(request) => Some(request.id),
                None => match task::raise_agent_decision_request(
                    rt,
                    AgentDecisionRaise {
                        task_id: holder.clone(),
                        question: stop.question(),
                        options: stop.options(),
                        topic: None,
                        filer: AUTO_LAND_ACTOR.to_string(),
                    },
                ) {
                    Ok(raised) => Some(raised.request.id),
                    Err(error) => {
                        tracing::warn!(
                            target: "orbit.core.external_merge",
                            task_id = %task.id,
                            holder = %holder,
                            error = %error,
                            "the landing stop's decision request is not raised yet"
                        );
                        None
                    }
                },
            };
            if asked.is_none() {
                let asked = LandingStopAsked {
                    identity,
                    code: stop.code().to_string(),
                    holder,
                    request_id,
                };
                rt.stored()
                    .stores()
                    .task_records()
                    .update(&task.id, asked.history_update()?)?;
            }
            Ok(())
        },
    )
}

/// When a stop that asks was first recorded, once it has stood
/// [`STALLED_REVIEW_AFTER`] and is not a wait. The follow-up this pass may
/// have just appended is not in `history`, so a stop first judged now has no
/// record yet and has not stood.
fn stood_since(history: &[TaskHistoryEntry], follow_up: &LandingFollowUp) -> Option<DateTime<Utc>> {
    if follow_up.code == COMPLETION_NOT_AUTHORIZED_CODE {
        return None;
    }
    let since = first_recorded(history, follow_up)?;
    if Utc::now() - since < STALLED_REVIEW_AFTER {
        return None;
    }
    if follow_up.code == "required_checks_failed"
        && let Some(head) = follow_up.head_sha.as_deref()
        && base_held(history, follow_up.pull_request, head)
    {
        return None;
    }
    Some(since)
}

/// When the pass first recorded a stop for this pull request and head, or,
/// for an ambiguity, for this set of open pull requests.
fn first_recorded(
    history: &[TaskHistoryEntry],
    follow_up: &LandingFollowUp,
) -> Option<DateTime<Utc>> {
    history
        .iter()
        .filter(|entry| entry.event == LANDING_FOLLOW_UP_EVENT)
        .filter(|entry| {
            entry
                .note
                .as_deref()
                .and_then(|note| serde_json::from_str::<LandingFollowUp>(note).ok())
                .is_some_and(|recorded| {
                    if follow_up.code == AMBIGUOUS_DELIVERY_CODE {
                        recorded.code == AMBIGUOUS_DELIVERY_CODE
                            && recorded.detail == follow_up.detail
                    } else {
                        recorded.code != AMBIGUOUS_DELIVERY_CODE
                            && recorded.pull_request == follow_up.pull_request
                            && recorded.head_sha == follow_up.head_sha
                    }
                })
        })
        .map(|entry| entry.at)
        .min()
}

/// Whether the task holds a base hold for `head`: a `pr_auto_fix_base_red`
/// record naming it, or a `ci_base_suspect` for it that no later
/// reclassification of the same check and signature withdrew.
fn base_held(history: &[TaskHistoryEntry], number: u64, head: &str) -> bool {
    let mut reclassified = Vec::<CiBaseSuspectReclassification>::new();
    for entry in history.iter().rev() {
        match entry.event.as_str() {
            PR_AUTO_FIX_BASE_RED_EVENT => {
                if PrAutoFixBaseRed::from_entry(entry).is_some_and(|hold| hold.failed_head == head)
                {
                    return true;
                }
            }
            CI_BASE_SUSPECT_RECLASSIFIED_EVENT => {
                if let Some(record) =
                    CiBaseSuspectReclassification::from_history_note(entry.note.as_deref())
                    && record.head == head
                    && record.pr_number.is_none_or(|found| found == number)
                {
                    reclassified.push(record);
                }
            }
            CI_BASE_SUSPECT_EVENT => {
                if let Some(record) = CiBaseSuspectRecord::from_history_note(entry.note.as_deref())
                    && record.head.as_deref() == Some(head)
                    && (record.pull_request_numbers().next().is_none()
                        || record.pull_request_numbers().any(|found| found == number))
                    && !reclassified.iter().any(|later| {
                        record.check.as_deref() == Some(&later.check)
                            && record.signature.as_deref() == Some(&later.signature)
                    })
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn option(
    label: &str,
    consequence: String,
    recommended: bool,
    acts: Vec<serde_json::Value>,
) -> AgentDecisionOptionInput {
    AgentDecisionOptionInput {
        label: label.to_string(),
        consequence,
        risk_tier: None,
        recommended,
        acts,
    }
}

/// The gates a stop's request is raised under: an `agent_request` until an
/// option carries an act, which makes it an `act_request`.
fn is_stop_gate(gate: DecisionGate) -> bool {
    matches!(gate, DecisionGate::AgentRequest | DecisionGate::ActRequest)
}

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// The identity of a stop: the delivery task, its pull requests and head.
fn stop_identity(task_id: &str, pulls: &[u64], head: Option<&str>) -> String {
    let pulls = pulls
        .iter()
        .map(|number| format!("#{number}"))
        .collect::<Vec<_>>()
        .join(",");
    format!("{task_id} {pulls} {}", head.unwrap_or("-"))
}

fn identity_line(identity: &str) -> String {
    format!("{IDENTITY_PREFIX}{identity}")
}

/// The parts of a holder's identity line: delivery task, pull requests, head.
fn parse_identity(description: &str) -> Option<HolderIdentity> {
    let identity = description
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(IDENTITY_PREFIX))?;
    let mut parts = identity.split(' ');
    let task_id = parts.next()?.to_string();
    let pulls = parts
        .next()?
        .split(',')
        .map(|number| number.trim_start_matches('#').parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    let head = parts.next().filter(|head| *head != "-").map(str::to_string);
    (!pulls.is_empty() && parts.next().is_none()).then_some(HolderIdentity {
        task_id,
        pulls,
        head,
    })
}

/// The holder tag, as the tag listing takes it.
fn holder_tag() -> BTreeSet<String> {
    BTreeSet::from([LANDING_STOP_DECISION_TAG.to_string()])
}

/// The ask recorded on the delivery task for `identity`.
fn recorded_ask(history: &[TaskHistoryEntry], identity: &str) -> Option<LandingStopAsked> {
    history
        .iter()
        .filter(|entry| entry.event == LANDING_STOP_ASKED_EVENT)
        .filter_map(|entry| serde_json::from_str::<LandingStopAsked>(entry.note.as_deref()?).ok())
        .find(|asked| asked.identity == identity)
}

/// Archive every open holder whose stop has ended: its delivery task left
/// `review`, its pull request closed, or its head moved. A holder whose
/// delivery is still in review costs one forge read. A holder that cannot be
/// judged is logged and kept.
pub(super) fn close_ended_holders(rt: &Run) -> Result<(), OrbitError> {
    let repo_root = rt.base().paths().repo_root.clone();
    for listed in task::list_task_metadata_with_any_tag(rt.stored(), &holder_tag())? {
        if listed.status.is_terminal() {
            continue;
        }
        let holder = task::get_task(rt.stored(), &listed.id)?;
        let Some(identity) = parse_identity(&holder.description) else {
            continue;
        };
        let delivery = task::get_task(rt.stored(), &identity.task_id);
        match ended(&identity, delivery, rt.host().task_pr_forge(), &repo_root) {
            Ok(Some(reason)) => {
                if let Err(error) = task::update_task_as_system(
                    rt,
                    &holder.id,
                    TaskUpdateParams {
                        comment: Some(format!("The landing stop ended: {reason}.")),
                        status: Some(TaskStatus::Archived),
                        ..Default::default()
                    },
                    None,
                ) {
                    tracing::warn!(
                        target: "orbit.core.external_merge",
                        task_id = %holder.id,
                        error = %error,
                        "could not archive an ended landing stop's holder"
                    );
                }
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(
                target: "orbit.core.external_merge",
                task_id = %holder.id,
                error = %error,
                "could not judge a landing stop's holder"
            ),
        }
    }
    Ok(())
}

/// Why the stop `identity` names has ended, given its delivery task as read,
/// or `None` while it stands or cannot be read.
fn ended(
    identity: &HolderIdentity,
    delivery: Result<Task, OrbitError>,
    forge: &dyn TaskPrForge,
    repo_root: &Path,
) -> Result<Option<String>, OrbitError> {
    let task_id = &identity.task_id;
    let delivery = match delivery {
        Ok(delivery) => delivery,
        Err(OrbitError::NotFound {
            kind: orbit_common::NotFoundKind::Task,
            ..
        }) => {
            return Ok(Some(format!("{task_id} no longer exists")));
        }
        Err(error) => return Err(error),
    };
    if delivery.status != TaskStatus::Review {
        return Ok(Some(format!(
            "{task_id} left review and is {}",
            delivery.status
        )));
    }
    match (identity.pulls.as_slice(), identity.head.as_deref()) {
        ([number], Some(head)) => match forge.pull_request_blockers(repo_root, *number) {
            Ok(None) => Ok(Some(format!("pull request #{number} is no longer open"))),
            Ok(Some(blockers)) if blockers.head_sha != head => Ok(Some(format!(
                "pull request #{number} moved from head {} to {}",
                short(head),
                short(&blockers.head_sha)
            ))),
            Ok(Some(_)) | Err(OrbitError::PullRequestMergeabilityUnknown { .. }) => Ok(None),
            Err(error) => Err(error),
        },
        _ => {
            let open = forge
                .open_pull_requests(repo_root)?
                .into_iter()
                .map(|pull| pull.number)
                .collect::<BTreeSet<_>>();
            Ok(identity
                .pulls
                .iter()
                .find(|number| !open.contains(number))
                .map(|number| format!("pull request #{number} is no longer open")))
        }
    }
}

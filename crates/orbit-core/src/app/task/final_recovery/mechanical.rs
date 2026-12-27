//! The mechanical recoveries final recovery applies itself before it asks a
//! human anything:
//!
//! - **resume_run**: resume the blocking run from its checkpoints through
//!   [`TaskDispatchPort::resume_failed_run`], the path `orbit job resume` takes.
//!   At most once per run.
//! - **rerun_ci**: re-request the checks that failed on the task's pull
//!   request at the head the agent inspected, through the runtime's
//!   [`TaskPrForge`](crate::runtime::task_pr_forge::TaskPrForge), then requeue
//!   the task so its next run continues the publication. At most once per
//!   head. A failure the base-red path already owns is left to it.
//! - **friction_reported**: link an existing friction record, or file one
//!   during the task, and escalate with the exact human action.
//!
//! Resumes and CI-rerun requeues count in the [`FinalRecoveryRequeueBound`]
//! every requeue shares. Every precondition is checked before the recovery
//! acts. A refused step changes nothing and escalates with the refusal as its
//! reason, so the card says why the automatic step did not run.

use chrono::Utc;
use orbit_common::governance::friction::normalize_title;
use orbit_store::contract::FrictionAddParams;
use orbit_types::record::FrictionStatus;
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    CI_BASE_SUSPECT_EVENT, CiBaseSuspectRecord, FinalRecoveryAct, PR_AUTO_FIX_BASE_RED_EVENT,
    PrAutoFixBaseRed,
};

use super::plan::{Plan, RaisedDecision};
use super::publication::unresumable_publication;
use super::request::{FinalRecoveryOutcome, FinalRecoveryRequest, FinalRecoveryRequeueBound};
use super::requeue_count::recent_requeues;
use super::{
    FINAL_RECOVERY_CI_RERUN_EVENT, FINAL_RECOVERY_REQUEUED_EVENT, FINAL_RECOVERY_RESUMED_EVENT,
};
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::TaskDispatchPort;
use crate::app::task::blocked_recovery::{
    BLOCKED_TASK_TRIAGE_RESUMED_EVENT, BlockSource, blocking_run_of,
};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::stored::friction::FrictionReach;
use crate::runtime::stored::friction::store_for;

/// Events that may own an inherited failure within the current block episode.
const BASE_RED_EVENTS: [&str; 2] = [PR_AUTO_FIX_BASE_RED_EVENT, CI_BASE_SUSPECT_EVENT];

/// Tags whose tasks only an operator requeues.
const OPERATOR_ONLY_TAGS: [&str; 2] = ["security", "security-review"];

/// What a step produced: its plan, or why it did not run.
type Step = Result<Plan, String>;

/// The friction a `friction_reported` decision names.
pub(super) enum FrictionRef<'a> {
    /// An existing record, by id.
    Existing(&'a str),
    /// A new record, filed during the task.
    File { title: &'a str, body: &'a str },
}

/// The shared requeue bound's count before one more requeue or resume,
/// refused when unreadable (fail closed) or exhausted.
pub(in crate::app::task) fn mechanical_bound(
    rt: &Stored,
    task: &Task,
    step: &str,
) -> Result<(usize, FinalRecoveryRequeueBound), String> {
    let bound = request_bound();
    let recent = recent_requeues(rt, &task.id, bound.window).map_err(|error| {
        format!("{step} refused: the shared requeue count cannot be read ({error})")
    })?;
    if recent >= bound.max_requeues {
        return Err(format!(
            "{step} refused: the task was already requeued or resumed {recent} time(s) in the \
             last {} hour(s) (limit {} per {} hour(s), shared with every requeue)",
            bound.window.num_hours(),
            bound.max_requeues,
            bound.window.num_hours()
        ));
    }
    Ok((recent, bound))
}

/// `resume_run`: resume the blocking run once, readmitting the task.
pub(super) fn plan_resume_run(
    rt: &Run,
    task: &Task,
    request: &FinalRecoveryRequest,
    header: &str,
    run_id: &str,
    reason: &str,
) -> Plan {
    let attempt = || -> Step {
        const STEP: &str = "resume_run";
        let history = task::get_task_history(rt.stored(), &task.id).map_err(|e| e.to_string())?;
        let blocking = blocking_run_of(task, &history);
        if blocking.as_deref() != Some(run_id) && request.run_id != run_id {
            return Err(format!(
                "{STEP} refused: run {run_id} is not the run that blocked the task ({})",
                blocking.as_deref().unwrap_or("none recorded")
            ));
        }
        if let Some(reason) = operator_only_requeue(rt.stored(), task) {
            return Err(format!("{STEP} refused: {reason}"));
        }
        let marker = format!("source_run_id={run_id}");
        if history.iter().any(|entry| {
            matches!(
                entry.event.as_str(),
                FINAL_RECOVERY_RESUMED_EVENT | BLOCKED_TASK_TRIAGE_RESUMED_EVENT
            ) && entry
                .note
                .as_deref()
                .is_some_and(|note| note.split_whitespace().any(|field| field == marker))
        }) {
            return Err(format!(
                "{STEP} refused: run {run_id} was already resumed once; a second resume \
                 repeats the same failure"
            ));
        }
        let (recent, bound) = mechanical_bound(rt.stored(), task, STEP)?;
        // The resume path validates resumability before it inserts a run or
        // readmits the task, so its refusal changes nothing either.
        let resumed_run_id = TaskJob(rt)
            .resume_failed_run(run_id, Some("final-recovery"), None)
            .map_err(|error| format!("{STEP} refused: {error}"))?;
        Ok(Plan {
            status: task.status,
            event: FINAL_RECOVERY_RESUMED_EVENT,
            note: String::new(),
            comment: format!(
                "{header} outcome=requeued requeue={} of {} per {} hour(s)\n\
                 resumed_run_id: {}\nreason: {}",
                recent + 1,
                bound.max_requeues,
                bound.window.num_hours(),
                resumed_run_id,
                reason.trim()
            ),
            execution_summary: None,
            outcome: FinalRecoveryOutcome::Requeued,
            infra: None,
            readmitted: true,
            history: vec![system_entry(
                FINAL_RECOVERY_RESUMED_EVENT,
                format!("source_run_id={run_id} resumed_run_id={resumed_run_id}"),
            )],
            raise: None,
        })
    };
    attempt().unwrap_or_else(|refusal| refused_step(request, header, "resume_run", refusal))
}

/// `rerun_ci`: re-request the failed required checks at `head_sha`, once
/// per head, and requeue the task. The check read does not wait on
/// GitHub mergeability: `UNKNOWN` still carries the failed checks.
pub(super) fn plan_rerun_ci(
    rt: &Run,
    task: &Task,
    request: &FinalRecoveryRequest,
    header: &str,
    head_sha: &str,
    reason: &str,
    interrupted_publication: bool,
) -> Plan {
    let attempt = || -> Step {
        const STEP: &str = "rerun_ci";
        if let Some(reason) = operator_only_requeue(rt.stored(), task) {
            return Err(format!("{STEP} refused: {reason}"));
        }
        // Before any forge effect: a requeue whose publication the next
        // run cannot resume escalates for a discard instead.
        if let Some(plan) =
            unresumable_publication(rt, task, request, header, STEP, interrupted_publication)
                .map_err(|error| {
                    format!(
                        "{STEP} refused: the publication's source identity cannot be read ({error})"
                    )
                })?
        {
            return Ok(plan);
        }
        let history = task::get_task_history(rt.stored(), &task.id).map_err(|e| e.to_string())?;
        let marker = format!("head={head_sha}");
        if history.iter().any(|entry| {
            entry.event == FINAL_RECOVERY_CI_RERUN_EVENT
                && entry
                    .note
                    .as_deref()
                    .is_some_and(|note| note.split_whitespace().any(|field| field == marker))
        }) {
            return Err(format!(
                "{STEP} refused: the failed checks of head {head_sha} were already re-run \
                 once"
            ));
        }
        let (recent, bound) = mechanical_bound(rt.stored(), task, STEP)?;
        let number = task
            .github_pr_number()
            .and_then(|number| number.parse::<u64>().ok())
            .ok_or_else(|| format!("{STEP} refused: the task records no pull request"))?;
        let repo_root = &rt.base().paths().repo_root;
        let forge = rt.host().task_pr_forge();
        let blockers = forge
            .pull_request_required_checks(repo_root, number)
            .map_err(|error| {
                format!(
                    "{STEP} refused: the checks of pull request #{number} cannot be read \
                     ({error})"
                )
            })?
            .ok_or_else(|| {
                format!(
                    "{STEP} refused: pull request #{number} is not open, or the forge cannot \
                     report it"
                )
            })?;
        if blockers.head_sha != head_sha {
            return Err(format!(
                "{STEP} refused: pull request #{number} moved to head {}, not the inspected \
                 head {head_sha}",
                blockers.head_sha
            ));
        }
        if history
            .iter()
            .filter(|entry| {
                entry.event == orbit_types::workflow::PR_CANDIDATE_WORKFLOW_FAILED_EVENT
            })
            .filter_map(|entry| entry.note.as_deref())
            .filter_map(|note| {
                serde_json::from_str::<orbit_types::workflow::PrInfrastructureEvidence>(note).ok()
            })
            .any(|evidence| {
                evidence.head_sha == head_sha
                    && evidence
                        .failed_workflow_run()
                        .is_some_and(|failure| failure.candidate_owned)
            })
        {
            return Err(format!(
                "{STEP} refused: head {head_sha} has a candidate-owned workflow failure before any jobs were created; repair the workflow instead of rerunning CI"
            ));
        }
        if blockers.failed_required_checks.is_empty() {
            return Err(format!(
                "{STEP} refused: no required check failed on head {head_sha} of #{number}"
            ));
        }
        if let Some(event) = base_red_owner(&history, head_sha) {
            return Err(format!(
                "{STEP} refused: `{event}` records head {head_sha}'s failure as inherited \
                 from the base, which the base-red path resolves"
            ));
        }
        let rerun = forge
            .rerun_failed_checks(repo_root, number, head_sha)
            .map_err(|error| format!("{STEP} refused: {error}"))?;
        let failed = blockers.failed_required_checks.join(", ");
        let requested = rerun
            .requested
            .iter()
            .map(|(id, name)| format!("{name} (run {id})"))
            .collect::<Vec<_>>()
            .join(", ");
        let detail = match &rerun.uncertain {
            Some((id, name, error)) => format!(
                "request outcome uncertain: {name} (run {id}): {error}; inspect the workflow \
                 before retrying"
            ),
            None => "all requests acknowledged".to_string(),
        };
        Ok(Plan {
            status: orbit_types::task::TaskStatus::Backlog,
            event: FINAL_RECOVERY_REQUEUED_EVENT,
            note: format!(
                "final recovery (run_id={}): requested reruns for failed checks ({failed}) on \
                 head {head_sha} of pull request #{number}",
                request.run_id
            ),
            comment: format!(
                "{header} outcome=requeued requeue={} of {} per {} hour(s)\n\
                 repair: requested reruns for failed checks ({failed}) on head {head_sha} of \
                 pull request #{number}; {}\nacknowledged: {requested}\n{detail}",
                recent + 1,
                bound.max_requeues,
                bound.window.num_hours(),
                reason.trim()
            ),
            execution_summary: None,
            outcome: FinalRecoveryOutcome::Requeued,
            infra: None,
            readmitted: false,
            history: vec![system_entry(
                FINAL_RECOVERY_CI_RERUN_EVENT,
                format!(
                    "head={head_sha} pr={number} requested={}",
                    rerun.requested.len()
                ),
            )],
            raise: None,
        })
    };
    attempt().unwrap_or_else(|refusal| refused_step(request, header, "rerun_ci", refusal))
}

/// `friction_reported`: link or file the friction, then block the task
/// for the exact human action.
pub(super) fn plan_friction_reported(
    rt: &Host,
    task: &Task,
    request: &FinalRecoveryRequest,
    header: &str,
    friction: FrictionRef<'_>,
    action: (Option<FinalRecoveryAct>, &str),
    summary: Option<&str>,
) -> Plan {
    let attempt = || -> Step {
        const STEP: &str = "friction_reported";
        let store = store_for(rt.stored()).map_err(|error| format!("{STEP} refused: {error}"))?;
        let (record, filed) = match friction {
            FrictionRef::Existing(reference) => {
                // The task's own workspace only: a report elsewhere answers
                // like a missing one, so a canonical ID reveals nothing.
                let resolved = rt
                    .stored()
                    .resolve_friction_reference(reference, FrictionReach::Workspace)
                    .map_err(|error| format!("{STEP} refused: {error}"))?;
                (
                    store
                        .show(&resolved.friction_id)
                        .map_err(|error| format!("{STEP} refused: {error}"))?
                        .ok_or_else(|| {
                            format!("{STEP} refused: no friction record {reference} exists")
                        })?
                        .record,
                    false,
                )
            }
            FrictionRef::File { title, body } => (
                store
                    .add(FrictionAddParams {
                        actor: Some(Box::new(rt.automated_record_actor(None))),
                        model: "final-recovery".to_string(),
                        title: Some(
                            normalize_title(title)
                                .map_err(|error| format!("{STEP} refused: {error}"))?,
                        ),
                        body: body.to_string(),
                        tags: Vec::new(),
                        status: FrictionStatus::Open,
                        during_task: Some(task.id.clone()),
                        applicable_workspace_ids: Vec::new(),
                        created_at: Utc::now(),
                    })
                    .map_err(|error| format!("{STEP} refused: {error}"))?
                    .record,
                true,
            ),
        };
        let title = record.title.as_deref().unwrap_or("untitled");
        let diagnosis = format!(
            "Orbit defect recorded as friction {} ({title}){}",
            record.id,
            if filed {
                ", filed by final recovery"
            } else {
                ""
            }
        );
        let (act, human_action) = action;
        let summary = summary.map(str::to_string).unwrap_or_else(|| {
            format!("A fault in Orbit itself stopped this task. It is recorded as \"{title}\".")
        });
        Ok(Plan::escalated_with_decision(
            request,
            header,
            &diagnosis,
            "",
            None,
            RaisedDecision::asking_action(&summary, act, human_action).with_finding(&diagnosis),
        ))
    };
    attempt().unwrap_or_else(|refusal| refused_step(request, header, "friction_reported", refusal))
}

/// Why only an operator may requeue `task`, when only one may: a security
/// tag, or a run another machine executed whose evidence this owner cannot
/// read.
pub(in crate::app::task) fn operator_only_requeue(runtime: &Stored, task: &Task) -> Option<String> {
    if let Some(tag) = task
        .tags
        .iter()
        .find(|tag| OPERATOR_ONLY_TAGS.contains(&tag.as_str()))
    {
        return Some(format!(
            "requeue refused: the task is tagged `{tag}`, which only an operator requeues"
        ));
    }
    if !runtime.task_run_is_local(task) {
        let machine = task
            .job_run_machine
            .as_ref()
            .map_or("another machine", |location| location.machine_id.as_str());
        return Some(format!(
            "requeue refused: the blocking run executed on `{machine}`, not this host, so its \
             evidence cannot be read here"
        ));
    }
    None
}

/// The escalation a refused step records: nothing else changed.
fn refused_step(request: &FinalRecoveryRequest, header: &str, step: &str, refusal: String) -> Plan {
    let summary = match step {
        "resume_run" => "Orbit wanted to resume the stopped run, but that is not possible.",
        "rerun_ci" => "Orbit wanted to run the failed checks again, but that is not possible.",
        _ => "Orbit found a fault in itself, but could not record it.",
    };
    Plan::escalated_with_decision(
        request,
        header,
        &refusal,
        "",
        Some(refusal.clone()),
        RaisedDecision::asking_action(
            summary,
            Some(FinalRecoveryAct::Reversible),
            "The details give the reason. Decide whether the task should be tried again.",
        )
        .with_finding(&refusal)
        .with_route(format!(
            "The automatic `{step}` did not apply. Read the reason, then requeue the task or \
             move it by hand."
        )),
    )
}

fn request_bound() -> FinalRecoveryRequeueBound {
    FinalRecoveryRequeueBound::default()
}

/// A system history entry with `note`, stamped now.
fn system_entry(event: &str, note: String) -> TaskHistoryEntry {
    TaskHistoryEntry::new(Utc::now(), SYSTEM_ACTOR_LABEL, event.to_string()).with_note(Some(note))
}

/// The part of `history` that is the task's current block episode, when an
/// automation-recorded run failure blocked it and the run recorded a failure
/// as inherited from the base (`pr_auto_fix_base_red`, `ci_base_suspect`).
///
/// The episode starts after the task's last move to a status other than
/// `blocked`, so a base-red entry from an earlier run says nothing about this
/// block, and an operator's block or a review rejection never qualifies. The
/// caller compares the recorded head with the pull request's current head
/// through [`base_red_owner`].
pub(in crate::app::task) fn base_red_block_episode(
    history: &[TaskHistoryEntry],
) -> Option<&[TaskHistoryEntry]> {
    let start = history
        .iter()
        .rposition(|entry| {
            entry
                .to_status
                .is_some_and(|status| status != TaskStatus::Blocked)
        })
        .map_or(0, |index| index + 1);
    let episode = &history[start..];
    let blocked_by_run_failure = episode
        .iter()
        .find(|entry| entry.to_status == Some(TaskStatus::Blocked))
        .is_some_and(|entry| BlockSource::of(entry).is_some());
    (blocked_by_run_failure
        && episode
            .iter()
            .any(|entry| BASE_RED_EVENTS.contains(&entry.event.as_str())))
    .then_some(episode)
}

/// The base-red event in `history` that records `head`'s failure as
/// inherited from the base, if any.
pub(in crate::app::task) fn base_red_owner(
    history: &[TaskHistoryEntry],
    head: &str,
) -> Option<&'static str> {
    if history
        .iter()
        .filter_map(PrAutoFixBaseRed::from_entry)
        .any(|record| record.failed_head == head)
    {
        return Some(PR_AUTO_FIX_BASE_RED_EVENT);
    }
    history
        .iter()
        .filter(|entry| entry.event == CI_BASE_SUSPECT_EVENT)
        .filter_map(|entry| CiBaseSuspectRecord::from_history_note(entry.note.as_deref()))
        .any(|record| record.head.as_deref() == Some(head))
        .then_some(CI_BASE_SUSPECT_EVENT)
}

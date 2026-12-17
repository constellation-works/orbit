//! Admitting a resident cycle's call against its recorded grant.

use chrono::Utc;
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_common::protocol::tool_input::optional_csv_or_string_list_alias;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{DecisionGate, NO_AUTO_APPROVE_TAG, NO_DRAIN_TAG, Task, TaskStatus};
use orbit_types::workflow::{ConsensusList, RESIDENT_CYCLE_JOB, ResidentCycleGrant, ResidentRight};
use serde_json::Value;
use std::collections::BTreeSet;

use super::RESIDENT_CHECKPOINT_TOOL;
use super::action::{ResidentActionTicket, open_resident_action};
use super::scope::{
    ResidentCall, ResidentCallAdmission, ResidentCallClass, canonical_workspace_ids,
    covered_workspaces_from_grant, resident_cycle_home_target, resident_workspace_ids,
};
use crate::app::resident::cycle::live_cycle_from_history;
use crate::app::resident::due::cycle_grant;
use crate::app::resident::shortfall::ACCEPT_SHORTFALL_FIELD;
use crate::app::task;
use crate::app::task::pilot::auto_approval_opted_out;
use crate::runtime::{Host, Run, Stored};

/// Friction update is the one resident write a cycle may also call through
/// another covered workspace's runtime on the same host.
const RESIDENT_FRICTION_UPDATE_TOOL: &str = "orbit.friction.update";

/// The refusal of a resident's move to `done` while the task's PR is open.
const RESIDENT_DONE_PR_OPEN: &str = "resident_done_pr_open";

/// Admit the call before dispatch. Only the authenticated resident broker may
/// substitute a cycle's grant for operator authority.
pub(crate) fn admit_resident_cycle_call(
    rt: &Run,
    run_id: Option<&str>,
    brokered_resident: bool,
    tool: &str,
    class: ResidentCallClass,
    input: &Value,
    consensus_input: Option<&Value>,
) -> Result<ResidentCallAdmission, OrbitError> {
    let right_gated = crate::runtime::authorization::is_resident_cycle_right_gated_operation(tool);
    // The registry's pipeline invoke gate already requires a host-authorized
    // child admission for every non-brokered managed caller. An auto-task write
    // is held to a resident cycle's grant by `check_resident_cycle_grant` alone,
    // so an ordinary managed run keeps the auto-task authority it had before.
    let cycle_scoped_auto_task = matches!(tool, "orbit.auto_task.add" | "orbit.auto_task.update");
    if right_gated
        && run_id.is_some()
        && !brokered_resident
        && tool != "orbit.pipeline.invoke"
        && !cycle_scoped_auto_task
    {
        return Err(OrbitError::CapabilityDenied(format!(
            "a managed run may call '{tool}' only through its resident cycle's broker"
        )));
    }
    let admission = check_resident_cycle_grant(
        rt,
        run_id,
        brokered_resident,
        class,
        ResidentCall {
            tool,
            input,
            consensus_input,
        },
    )?;
    if right_gated && brokered_resident && matches!(admission, ResidentCallAdmission::Proceed) {
        return Err(OrbitError::CapabilityDenied(format!(
            "the resident cycle did not admit '{tool}'"
        )));
    }
    Ok(admission)
}

fn check_resident_cycle_grant(
    rt: &Run,
    run_id: Option<&str>,
    brokered_resident: bool,
    class: ResidentCallClass,
    call: ResidentCall<'_>,
) -> Result<ResidentCallAdmission, OrbitError> {
    let tool = call.tool;
    let Some(run_id) = run_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(ResidentCallAdmission::Proceed);
    };
    let run = match crate::app::run::show_job_run_observed(rt.stored(), run_id) {
        Ok(run) => run,
        Err(error) => {
            // Only a run that does not exist is not a resident cycle.
            // Any other lookup failure leaves the call unverified, so
            // a write fails closed instead of bypassing the guard.
            if matches!(
                error,
                OrbitError::NotFound {
                    kind: NotFoundKind::JobRun,
                    ..
                }
            ) {
                if class == ResidentCallClass::Read {
                    return Ok(ResidentCallAdmission::Proceed);
                }
                let Some(target) = resident_cycle_home_target(rt.stored(), run_id) else {
                    return Ok(ResidentCallAdmission::Proceed);
                };
                if tool != RESIDENT_FRICTION_UPDATE_TOOL
                    && (!brokered_resident
                        || crate::runtime::authorization::resident_workspace_write_right(tool)
                            .is_none())
                {
                    return Err(refused(
                        "resident_scope_refused",
                        "a resident cycle writes only through its mandate's own workspace",
                    ));
                }
                let mut home = rt
                    .stored()
                    .workspace_catalog()
                    .ok_or_else(|| {
                        refused(
                            "resident_lookup_refused",
                            format!("missing workspace catalog for resident cycle run `{run_id}`"),
                        )
                    })?
                    .open(&target)
                    .map_err(|error| {
                        refused(
                            "resident_lookup_refused",
                            format!("could not verify the resident cycle run `{run_id}`: {error}"),
                        )
                    })?;
                if home.workspace_catalog().is_none()
                    && let Some(catalog) = rt.stored().workspace_catalog()
                {
                    home = home.with_workspace_catalog(catalog.clone());
                }
                let home = Run::open(home)?;
                return check_resident_cycle_grant_for(&home, rt, run_id, class, call, true);
            }
            if class == ResidentCallClass::Read {
                return Ok(ResidentCallAdmission::Proceed);
            }
            return Err(refused(
                "resident_lookup_refused",
                format!("could not verify the resident cycle run `{run_id}`: {error}"),
            ));
        }
    };
    if run.job_id != RESIDENT_CYCLE_JOB || class == ResidentCallClass::Read {
        return Ok(ResidentCallAdmission::Proceed);
    }
    if !brokered_resident
        && matches!(
            class,
            ResidentCallClass::Gated(
                ResidentRight::Jobs | ResidentRight::Config | ResidentRight::AutoTask
            )
        )
    {
        return Err(OrbitError::CapabilityDenied(format!(
            "a resident cycle may call '{tool}' only through its broker"
        )));
    }
    check_resident_cycle_grant_for(rt, rt, run_id, class, call, false)
}

fn check_resident_cycle_grant_for(
    rt: &Run,
    target: &Run,
    run_id: &str,
    class: ResidentCallClass,
    call: ResidentCall<'_>,
    cross_workspace: bool,
) -> Result<ResidentCallAdmission, OrbitError> {
    let ResidentCall { tool, input, .. } = call;
    let task_id = crate::app::notice::resident_cycle_mandate_of_run(rt.stored(), run_id)?;
    let history = task::get_task_history(rt.stored(), &task_id)?;
    let grant = live_cycle_from_history(&history)?
        .filter(|live| live.run_id == run_id && live.expires_at > Utc::now())
        .and_then(|live| cycle_grant(&history, &live.cycle))
        .ok_or_else(|| {
            refused(
                "resident_cycle_stale",
                "this run holds no live resident cycle; it may only read",
            )
        })?;
    let allowed =
        covered_workspaces_from_grant(rt.stored(), canonical_workspace_ids(rt.base())?, &grant);
    if cross_workspace {
        let target_ids = canonical_workspace_ids(target.base())?;
        if target_ids.is_disjoint(&allowed) {
            let target_label = target.base().workspace_label();
            return Err(refused(
                "resident_scope_refused",
                format!("workspace `{target_label}` is outside the resident mandate's authority"),
            ));
        }
    }
    ensure_named_workspaces_in_scope(rt.stored(), &allowed, input)?;
    // A grant is frozen at admission, but the deadline remains effective
    // during a live cycle, including when it is subsequently shortened.
    if matches!(
        class,
        ResidentCallClass::Gated(_)
            | ResidentCallClass::PromoteTask
            | ResidentCallClass::CompleteTask
            | ResidentCallClass::ArchiveTask
    ) {
        let mandate = crate::app::resident::resident_mandate_from_artifact(rt, &task_id)?
            .map_err(OrbitError::InvalidInput)?;
        if mandate
            .deadline
            .is_some_and(|deadline| deadline <= Utc::now())
        {
            return Err(refused(
                "resident_right_refused",
                format!("`{tool}` is unavailable after the mandate deadline"),
            ));
        }
    }
    let reader_answer = tool == DecisionVerb::Answer.tool_name()
        && crate::app::resident::reader::is_reader_answer(input);
    let consensus_raise = tool == DecisionVerb::Raise.tool_name()
        && optional_csv_or_string_list_alias(input, &["gate"])?.is_some_and(|gates| {
            gates
                .iter()
                .any(|gate| gate == DecisionGate::ConsensusDecision.as_str())
        });
    if consensus_raise && (grant.observe_only || cross_workspace) {
        return Err(refused(
            "consensus_decision_refused",
            "a consensus decision is raised through an active home cycle",
        ));
    }
    if reader_answer && (grant.observe_only || cross_workspace) {
        return Err(refused(
            "consensus_reader_refused",
            "a reader answers through its active home cycle",
        ));
    }
    match class {
        ResidentCallClass::Read | ResidentCallClass::Open => {}
        ResidentCallClass::Gated(ResidentRight::AnswerTriage) if reader_answer => {}
        ResidentCallClass::Handoff => {
            return Err(refused(
                "resident_handoff_by_checkpoint",
                format!(
                    "a cycle does not move tasks to review; checkpoint with outcome `handoff` and finalize moves assignment {task_id}"
                ),
            ));
        }
        ResidentCallClass::Gated(right) => {
            require_right(&grant, tool, right)?;
            if right == ResidentRight::Jobs {
                crate::app::run::validate_resident_job_call(target.host(), tool, input)?;
            }
            if right == ResidentRight::Config {
                crate::app::resident::ResidentConfigCalls(target.base()).validate(input)?;
            }
        }
        ResidentCallClass::PromoteTask => {
            let has_promote = grant.rights.contains(&ResidentRight::Promote);
            let has_promote_held = grant.rights.contains(&ResidentRight::PromoteHeld);
            if !has_promote && !has_promote_held {
                require_right(&grant, tool, ResidentRight::Promote)?;
            } else if !(has_promote && has_promote_held)
                && let Some(id) = subject_of(input)
                && let Ok(target) = task::get_task(rt.stored(), &id)
            {
                let held =
                    target.status == TaskStatus::Proposed && auto_approval_opted_out(&target.tags);
                if held {
                    require_right(&grant, tool, ResidentRight::PromoteHeld)?;
                } else {
                    require_right(&grant, tool, ResidentRight::Promote)?;
                }
            }
        }
        ResidentCallClass::CompleteTask => {
            // The task write's locked audit judges the hold, the landing and
            // each acceptance; this refuses a call its grant cannot make.
            let accepts = input
                .get(ACCEPT_SHORTFALL_FIELD)
                .is_some_and(|value| !value.is_null());
            let right = if accepts {
                ResidentRight::AcceptShortfall
            } else {
                ResidentRight::Merge
            };
            require_right(&grant, tool, right)?;
            refuse_done_with_open_pull_request(rt.host(), input)?;
        }
        ResidentCallClass::ArchiveTask => {
            // The task write's locked audit judges the task and the evidence.
            require_right(&grant, tool, ResidentRight::ArchiveSuperseded)?;
            crate::app::resident::archive::refuse_archive_with_open_pull_request(rt.host(), input)?;
        }
        ResidentCallClass::Refused => {
            return Err(refused(
                "resident_tool_refused",
                format!("a resident cycle may not call `{tool}`"),
            ));
        }
    }
    // Classify after rights checks: a call the mandate's rights do not cover
    // gets the rights refusal, never a hold. A decision answer is classified
    // with its request's gate, which the floor reads.
    let mut derived = Vec::new();
    if tool == DecisionVerb::Answer.tool_name()
        && let Some(note) = input.get("note").and_then(Value::as_str)
    {
        crate::app::resident::BlindSeats(rt.host()).check_text([("note", note)])?;
    }
    if reader_answer {
        derived.push((
            "gate",
            crate::app::resident::ConsensusReader(rt)
                .request_gate(input["id"].as_str().unwrap_or_default())?
                .as_str()
                .to_string(),
        ));
    } else if tool == DecisionVerb::Answer.tool_name()
        && let Some(id) = input
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        && let Ok(Some(request)) = task::get_decision_request(rt, id)
    {
        derived.push(("gate", request.gate.as_str().to_string()));
    }
    let consensus = crate::app::resident::classify::classify_resident_write(
        rt.base().consensus_settings(),
        tool,
        input,
        &derived,
    );
    if reader_answer
        && consensus
            .as_ref()
            .is_some_and(|classified| classified.list != ConsensusList::NoApproval)
    {
        return Err(refused(
            "consensus_reader_refused",
            "policy requires approval for this decision answer",
        ));
    }
    if !reader_answer
        && tool != RESIDENT_CHECKPOINT_TOOL
        && let Some(ref classified) = consensus
        && classified.list != ConsensusList::NoApproval
    {
        return crate::app::resident::consensus_hold::ConsensusHold(rt).admit_held_call(
            &task_id,
            &grant,
            call,
            crate::app::resident::consensus_hold::ConsensusHold(target),
            cross_workspace,
            classified.clone(),
        );
    }
    open_resident_action(
        rt,
        &task_id,
        &grant,
        call,
        &history,
        cross_workspace,
        consensus,
    )
}

/// Check the resident's approval authority on the same locked snapshot
/// the update will write. Return the audit text for a held approval, whose
/// pilot assessment `assess_held` certifies under the same lock.
pub(in crate::app::resident) fn resident_task_update_audit(
    ticket: &ResidentActionTicket,
    task: &Task,
    status: Option<TaskStatus>,
    tags: Option<&[String]>,
    assess_held: &dyn Fn(&Task) -> Result<String, OrbitError>,
) -> Result<Option<String>, OrbitError> {
    let grant = ticket.update_grant.as_deref().ok_or_else(|| {
        OrbitError::Execution("resident task update is missing its admission grant".into())
    })?;
    let approval_tags = [NO_AUTO_APPROVE_TAG, NO_DRAIN_TAG];
    let held = task.status == TaskStatus::Proposed && auto_approval_opted_out(&task.tags);
    if held
        && (status == Some(TaskStatus::InProgress)
            || tags.is_some_and(|tags| {
                approval_tags.iter().any(|tag| {
                    task.tags.iter().any(|stored| stored == tag)
                        && !tags.iter().any(|requested| requested.trim() == *tag)
                })
            }))
    {
        return Err(refused(
            "resident_held_promotion_refused",
            "a held proposal requires approval before starting and keeps its approval opt-out",
        ));
    }
    if status != Some(TaskStatus::Backlog) {
        return Ok(None);
    }
    let tool = TaskVerb::Update.tool_name();
    if !held {
        require_right(grant, tool, ResidentRight::Promote)?;
        return Ok(None);
    }
    require_right(grant, tool, ResidentRight::PromoteHeld)?;
    let assessment = assess_held(task)?;
    Ok(Some(format!(
        "Approved after task-pilot assessment {assessment} using the `promote_held` grant for resident action {}.",
        ticket.row.key,
    )))
}

/// A task whose delivery has not landed is not done: refuse the move while
/// a pull request recorded for it is open. A forge that cannot answer
/// refuses too. An unknown task is the update's own error to report.
fn refuse_done_with_open_pull_request(rt: &Host, input: &Value) -> Result<(), OrbitError> {
    let Some(id) = subject_of(input) else {
        return Ok(());
    };
    let task = match task::get_task(rt.stored(), &id) {
        Ok(task) => task,
        Err(OrbitError::NotFound { .. }) => return Ok(()),
        Err(error) => return Err(error),
    };
    let open = crate::app::task::open_recorded_pull_requests(rt, &task).map_err(|error| {
        refused(
            "resident_lookup_refused",
            format!("could not verify that task `{id}` has no open pull request: {error}"),
        )
    })?;
    match open.as_slice() {
        [] => Ok(()),
        open => Err(refused(
            RESIDENT_DONE_PR_OPEN,
            format!(
                "task `{id}` still has open pull requests {open:?}; land it with \
                     `orbit.workflow` action `land` instead of marking it done"
            ),
        )),
    }
}

pub(super) fn ensure_named_workspaces_in_scope(
    rt: &Stored,
    allowed: &BTreeSet<String>,
    input: &Value,
) -> Result<(), OrbitError> {
    for selector in named_workspaces(input) {
        let resolved = resident_workspace_ids(rt, &selector);
        if resolved.is_empty() || resolved.is_disjoint(allowed) {
            return Err(refused(
                "resident_scope_refused",
                format!("workspace `{selector}` is outside the resident mandate's authority"),
            ));
        }
    }
    Ok(())
}

pub(in crate::app::resident) fn subject_of(input: &Value) -> Option<String> {
    ["id", "task_id", "run_id", "job_name"]
        .into_iter()
        .find_map(|key| input.get(key).and_then(Value::as_str))
        .map(str::to_string)
}

/// The workspaces a call's input names.
fn named_workspaces(input: &Value) -> Vec<String> {
    let mut named = Vec::new();
    for key in ["workspace", "workspaces"] {
        match input.get(key) {
            Some(Value::String(value)) if !value.trim().is_empty() => {
                named.push(value.trim().to_string());
            }
            Some(Value::Array(values)) => named.extend(
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
            ),
            _ => {}
        }
    }
    named
}

pub(in crate::app::resident) fn refused(code: &str, detail: impl std::fmt::Display) -> OrbitError {
    OrbitError::PolicyDenied(format!("{code}: {detail}"))
}

/// Refuse a right-gated write the grant does not hold the right for.
pub(in crate::app::resident) fn require_right(
    grant: &ResidentCycleGrant,
    tool: &str,
    right: ResidentRight,
) -> Result<(), OrbitError> {
    if grant.rights.contains(&right) {
        return Ok(());
    }
    let why = grant
        .narrowed_by
        .as_deref()
        .map(|cause| format!(" (observe-only: {cause})"))
        .unwrap_or_default();
    Err(refused(
        "resident_right_refused",
        format!("`{tool}` needs the `{}` right{why}", right.as_str()),
    ))
}

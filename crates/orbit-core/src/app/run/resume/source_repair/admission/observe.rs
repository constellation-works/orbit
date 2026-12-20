use super::*;
use crate::app::run::resume::source_repair::inline_publication;

pub(in crate::app::run::resume::source_repair) fn source_repair_event(
    rt: &Run,
    task: &str,
    event: &str,
    value: Value,
) -> Result<(), OrbitError> {
    append_source_repair_history_entry(rt, task, event, value.to_string(), None)
}

pub(super) fn source_repair_decision_event(
    rt: &Run,
    task: &str,
    event: &str,
    note: String,
    decision: orbit_types::task::TaskDecision,
) -> Result<(), OrbitError> {
    append_source_repair_history_entry(rt, task, event, note, Some(decision))
}

fn append_source_repair_history_entry(
    rt: &Run,
    task: &str,
    event: &str,
    note: String,
    decision: Option<orbit_types::task::TaskDecision>,
) -> Result<(), OrbitError> {
    rt.engine_host().apply_task_automation_update(
        task,
        TaskAutomationUpdate {
            append_history: vec![
                TaskHistoryEntry::new(Utc::now(), "system", event)
                    .with_note(Some(note))
                    .with_decision(decision),
            ],
            ..Default::default()
        },
    )
}

pub(in crate::app::run::resume::source_repair) fn source_repair_definition(
    rt: &Host,
    source: &JobRun,
) -> Result<JobV2, OrbitError> {
    let mut job = match crate::app::run::read_run_definition_snapshot(rt.base(), &source.run_id)? {
        Some((job, _)) => job,
        None => crate::app::run::load_v2_job_asset_by_name(rt, &source.job_id)?.1,
    };
    if !job.holds_task_delivery() {
        return Err(refuse("source definition is not a task delivery"));
    }
    orbit_engine::resolve_job_catalog_refs_for_execution(
        &mut job,
        &rt.v2_activity_catalog()
            .map_err(|e| refuse(e.to_string()))?,
    )
    .map_err(|e| refuse(e.to_string()))?;
    Ok(job)
}

pub(in crate::app::run::resume::source_repair) fn observe_source_repair(
    rt: &Run,
    source_id: &str,
    task_id: &str,
    reserved: bool,
    adopt_retained: bool,
    allow_base_only_merge: bool,
) -> Result<(JobRun, Task, SourceRepairBinding), OrbitError> {
    let source = crate::app::run::get_job_run_backend(rt.stored(), source_id)?
        .ok_or_else(|| refuse("source run missing"))?;
    let task = task::get_task(rt.stored(), task_id)?;
    let local = rt
        .stored()
        .automation_machine_identity()
        .ok_or_else(|| refuse("local machine identity unavailable"))?;
    if !repairable_published_source(rt.host(), &source, task_id)?
        || source.finished_at.is_none()
        || source.job_id != workflow::TASK_PR_PIPELINE_JOB
        || run_owner_liveness(&source) != RunOwnerLiveness::Stopped
    {
        return Err(refuse(
            "requires a conclusively stopped task PR pipeline in held, successful, cancelled or final-recovery-settled failed state",
        ));
    }
    if source
        .executed_on
        .as_ref()
        .is_none_or(|origin| origin.machine_id != local)
        || task
            .job_run_machine
            .as_ref()
            .is_none_or(|origin| origin.machine_id != local)
        || rt
            .stored()
            .stores()
            .jobs()
            .local_pull_for_run(source_id)?
            .is_some()
        || !task::resolve_task_execution_claims(rt.stored(), task_id)?.is_empty()
        || source.input.as_ref().is_none_or(|input| {
            is_claimed_run(input)
                || carried_task_ids(input) != BTreeSet::from([task_id.to_string()])
        })
    {
        return Err(refuse(
            "requires the exact owner-local single-task run; foreign, rebound and claimed deliveries are refused",
        ));
    }
    if source.state == JobRunState::Success && task.job_run_id.as_deref() != Some(source_id) {
        return Err(refuse(
            "successful publication is superseded by a newer task binding",
        ));
    }
    let mut held_retry_lineage = None;
    if source.state == JobRunState::Held {
        if task.job_run_id.as_deref() != Some(source_id) {
            held_retry_lineage = held_completion_retry_lineage(rt.stored(), &source, &task, None)?;
            if held_retry_lineage.is_none() {
                return Err(refuse("held publication is no longer the task's bound run"));
            }
        }
        require_current_requeue_source(
            rt.stored(),
            &task,
            &source,
            source_id,
            &task::get_task_history(rt.stored(), task_id)?,
        )?;
    } else if task.job_run_id.as_deref() == Some(source_id)
        && !(source.state == JobRunState::Failed
            && crate::app::run::read_run_state(rt.stored(), source_id)?
                .as_ref()
                .is_some_and(inline_publication::kept_inline_publication))
    {
        // When a held completion-retry successor (such as an out-of-run
        // auto-fix hold) follows the bound publisher, that held successor owns
        // source repair; refuse the bound run with the same direction
        // `require_current_requeue_source` gives.
        let newest = rt
            .stored()
            .stores()
            .jobs()
            .list_job_runs_filtered(&JobRunQuery {
                job_id: Some(workflow::TASK_PR_PIPELINE_JOB.into()),
                task_id: Some(task.id.clone()),
                limit: Some(1),
                include_steps: false,
                ..Default::default()
            })?;
        if let Some(listed) = newest
            .first()
            .filter(|run| run.run_id != source_id && run.state == JobRunState::Held)
            && let Some(held) = crate::app::run::get_job_run_backend(rt.stored(), &listed.run_id)?
            && (held.retry_source_run_id.as_deref() == Some(source_id)
                || held_completion_retry_lineage(rt.stored(), &held, &task, Some(source_id))?
                    .is_some())
        {
            require_current_requeue_source(
                rt.stored(),
                &task,
                &source,
                source_id,
                &task::get_task_history(rt.stored(), task_id)?,
            )?;
        }
    }
    // A generic resume leaves the task bound to the checkpoint owner, so a
    // resumed source is that owner's continuation. Any other binding,
    // including one naming the resumed run itself, grants it nothing.
    let resumed_owner =
        resumed_recovery(rt.host(), &source, task_id)?.map(|resumed| resumed.owner.run_id);
    if resumed_owner.is_some() && task.job_run_id != resumed_owner {
        return Err(refuse(
            "a resumed source's task must remain bound to its original checkpoint owner",
        ));
    }
    let state = crate::app::run::read_run_state(rt.stored(), source_id)?
        .ok_or_else(|| refuse("source checkpoints missing"))?;
    let inline =
        source.state == JobRunState::Failed && inline_publication::kept_inline_publication(&state);
    let superseded = if inline {
        Some(observe_inline_repair_lineage(
            rt,
            &source,
            &task,
            None,
            adopt_retained,
        )?)
    } else if resumed_owner.is_none()
        && held_retry_lineage.is_none()
        && task.job_run_id.as_deref() != Some(source_id)
    {
        Some(observe_source_successor(rt, &source, &task, None)?)
    } else {
        None
    };
    refuse_active_task_deliveries(rt.stored().stores().jobs(), task_id, Some(source_id))?;
    if task.status != TaskStatus::Review
        && !(reserved && task.status == TaskStatus::InProgress)
        && !(superseded.is_some()
            && matches!(
                task.status,
                TaskStatus::InProgress | TaskStatus::Blocked | TaskStatus::Backlog
            ))
        && !matches!(
            (source.state, task.status),
            (
                JobRunState::Failed,
                TaskStatus::Backlog | TaskStatus::Blocked
            ) | (JobRunState::Held, TaskStatus::Blocked)
        )
    {
        return Err(refuse(
            "task status does not allow source repair for this run; inspect the task's current status and run binding",
        ));
    }
    let (source, task, mut binding) = match held_retry_lineage.as_deref() {
        Some(lineage) => {
            observe_held_retry_source(rt, source, task, lineage, allow_base_only_merge)?
        }
        None => observe_published_source(
            rt,
            source,
            task,
            PublicationMode::Explicit {
                allow_base_only_merge,
            },
            None,
        )?,
    };
    if binding.base_only_merge.is_some()
        && superseded.is_none()
        && held_retry_lineage.is_none()
        && !inline
    {
        refuse_unacknowledged_newer_deliveries(
            rt.stored().stores().jobs(),
            &source,
            task_id,
            None,
        )?;
    }
    binding.superseded = superseded;
    if adopt_retained {
        binding.retained_patch = Some(observe_retained_patch(rt.host(), &source, &binding)?.0);
    }
    Ok((source, task, binding))
}

pub(in crate::app::run::resume::source_repair) fn history(
    runtime: &Stored,
    task: &str,
) -> Result<Vec<SourceRepairAdmission>, OrbitError> {
    orbit_types::workflow::source_repair_authorizations(&task::get_task_history(runtime, task)?)
        .map_err(|error| refuse(format!("unreadable repair reservation: {error}")))
}

//! The owner's published candidate and its authenticated publication
//! binding.

use orbit_types::workflow;
use orbit_types::workflow::is_claimed_run;

use super::source_checks::{adoptable_published_source, parse_preserved};
use super::{PUBLISHED_OWNER_REQUEUED_EVENT, PreservedPublication};
use super::{
    footprint_held_adopted_source, owner_source_identity, owner_source_identity_with,
    published_source_through_footprint_hold,
};
use crate::app::run::get_job_run_backend;
use crate::app::run::read_run_state;
use crate::app::run::resume::source_repair::admission::hold_operator_source_repair_refusal;
use crate::app::run::resume::source_repair::adoption::admitted_repair_crew;
use crate::app::run::resume::source_repair::adoption::admitted_task_matches_lineage;
use crate::app::run::resume::source_repair::adoption::task_matches_preserved_publication;
use crate::app::run::resume::source_repair::observation::authenticated_checkpoint;
use crate::app::run::resume::source_repair::successor::PUBLICATION_KEYS;
use crate::app::run::resume::source_repair::successor::SUCCESSOR_CHAIN_WINDOW;
use crate::app::run::resume::source_repair::*;
use crate::app::task;
use crate::app::task::FinalRecoveryOutcome;
use crate::app::task::RetainedCandidate;
use crate::runtime::Host;
use crate::runtime::Run;

/// Maximum `retry_source_run_id` hops walked from an executing resume run
/// back to the adopting owner run bound on the task.
const MAX_ADOPTION_LINEAGE_HOPS: usize = 64;

pub(crate) fn owner_published_candidate(
    rt: &Run,
    task_id: &str,
    source_id: Option<&str>,
) -> Result<Option<SourceRepairBinding>, OrbitError> {
    resolve_owner_published_candidate(rt, task_id, source_id)
        .map_err(hold_operator_source_repair_refusal)
}

/// Publication authority is the successful host adoption, never a caller's input.
pub(crate) fn owner_publication_binding(
    rt: &Host,
    run_id: &str,
) -> Result<Option<SourceRepairBinding>, OrbitError> {
    read_owner_publication_binding(rt, run_id, true)
}

pub(crate) fn read_owner_publication_binding(
    rt: &Host,
    run_id: &str,
    active: bool,
) -> Result<Option<SourceRepairBinding>, OrbitError> {
    read_owner_publication_binding_with(rt, run_id, active, false, None)
}

pub(crate) fn read_owner_publication_binding_with(
    rt: &Host,
    run_id: &str,
    active: bool,
    observational: bool,
    history: Option<&[TaskHistoryEntry]>,
) -> Result<Option<SourceRepairBinding>, OrbitError> {
    read_publication_binding(rt, run_id, active, observational, history, false)
}

pub(super) fn read_publication_binding_for_settlement(
    rt: &Host,
    run_id: &str,
) -> Result<Option<SourceRepairBinding>, OrbitError> {
    read_publication_binding(rt, run_id, false, false, None, true)
}

fn read_publication_binding(
    rt: &Host,
    run_id: &str,
    active: bool,
    observational: bool,
    history: Option<&[TaskHistoryEntry]>,
    settling: bool,
) -> Result<Option<SourceRepairBinding>, OrbitError> {
    let Some(run) = get_job_run_backend(rt.stored(), run_id)? else {
        return Ok(None);
    };
    let Some(state) = read_run_state(rt.stored(), run_id)? else {
        return Ok(None);
    };
    let Some(output) = state.pipeline.get("resume_candidate") else {
        return Ok(None);
    };
    let Some(raw) = output.get("published_binding") else {
        return Ok(None);
    };
    let binding: SourceRepairBinding =
        serde_json::from_value(raw.clone()).map_err(|e| refuse(e.to_string()))?;
    let task = if observational {
        task::observe_task(rt.stored(), &binding.task_id)?
    } else {
        task::get_task(rt.stored(), &binding.task_id)?
    };
    if settling {
        super::requeue::source_identity_for_settlement(rt.stored(), &run, &task)?;
    } else {
        owner_source_identity_with(rt.stored(), &run, &task, observational)?;
    }
    let job = source_repair_definition(rt, &run)?;
    if !authenticated_adoption_checkpoint(&job, &state, &run, output)?
        || (active
            && (!matches!(run.state, JobRunState::Pending | JobRunState::Running)
                || !matches!(task.status, TaskStatus::InProgress | TaskStatus::Review)))
    {
        return Err(refuse("published adoption authority changed"));
    }
    let (owner, lineage) = if active {
        let (owner, lineage) =
            resolve_active_adoption_owner(rt, &run, &state, &task, output, observational)?;
        (Some(owner), lineage)
    } else {
        (None, vec![run_id.to_string()])
    };
    if let Some(owner) = &owner {
        // This run's (or its retry lineage's) commit may widen the task's
        // selectors to files the adopted candidate changed (an auto-fix repair
        // the task did not declare); only those system widenings are set aside.
        let entries = task::given_or_read_history(rt.stored(), &task.id, history)?;
        let lineage_refs: Vec<&str> = lineage.iter().map(String::as_str).collect();
        if !admitted_task_matches_lineage(
            &task,
            &entries,
            &lineage_refs,
            owner.created_at,
            &binding.task_digest,
            owner.created_at,
            admitted_repair_crew(owner),
        )? {
            return Err(refuse("published adoption authority changed"));
        }
    }
    if binding.schema_version != 1
        || lineage.iter().any(|id| id == &binding.source_run_id)
        || output["phase"] != "candidate_resume"
        || !matches!(
            output["outcome"].as_str(),
            Some("resumed_carried" | "resumed_repaired")
        )
        || output["source_branch"] != binding.branch
        || output["source_sha"] != binding.candidate_head()
        || output["base_sha"] != state.pipeline["worktree"]["base_sha"]
        || output["prior_pull_request_head"] != binding.branch
        || output["reused_branch"] != binding.branch
        || output["reused_head_sha"] != binding.head_sha
        || output["prior_pull_request"] != binding.pull_request
        || output["source_run_id"] != binding.source_run_id
    {
        return Err(refuse("published adoption authority changed"));
    }
    let source = get_job_run_backend(rt.stored(), &binding.source_run_id)?
        .ok_or_else(|| refuse("source disappeared"))?;
    let source_state = read_run_state(rt.stored(), &binding.source_run_id)?
        .ok_or_else(|| refuse("source checkpoints disappeared"))?;
    let definition = source_repair_definition(rt, &source)?;
    if binding.workspace_id != rt.base().workspace_id()?
        || rt.stored().automation_machine_identity() != Some(binding.machine_id.as_str())
        || run_evidence_digest(&source, &source_state, &definition)? != binding.source_digest
    {
        return Err(refuse("immutable published source changed"));
    }
    Ok(Some(binding))
}

/// The successful checkpoint of the `push` step of `run_id`'s own PR pipeline.
pub(crate) fn recorded_push(rt: &Host, run_id: &str) -> Result<Option<(u32, Value)>, OrbitError> {
    let Some(run) = get_job_run_backend(rt.stored(), run_id)? else {
        return Ok(None);
    };
    let Some(state) = read_run_state(rt.stored(), run_id)? else {
        return Ok(None);
    };
    if run.job_id != workflow::TASK_PR_PIPELINE_JOB
        || state.run_id != run_id
        || state.job_id != run.job_id
        || state.pipeline.get("push").is_none()
    {
        return Ok(None);
    }
    let job = source_repair_definition(rt, &run)?;
    let Ok(push) = authenticated_checkpoint(&job, &state, "push", "git_push") else {
        return Ok(None);
    };
    Ok(job
        .steps
        .iter()
        .position(|step| step.id == "push")
        .map(|index| (index as u32, push.clone())))
}

fn authenticated_adoption_checkpoint(
    job: &JobV2,
    state: &PipelineState,
    run: &JobRun,
    output: &Value,
) -> Result<bool, OrbitError> {
    let index = job
        .steps
        .iter()
        .position(|s| s.id == "resume_candidate")
        .ok_or_else(|| refuse("adoption step absent"))?;
    let authenticated = matches!(
        &job.steps[index].body,
        JobV2StepBody::Target(t) if t.activity_name.as_deref() == Some("candidate_resume")
            && t.spec.deterministic_action() == Some("candidate_resume")
    );
    Ok(authenticated
        && state.run_id == run.run_id
        && state.job_id == run.job_id
        && state.step_states.get(&(index as u32)) == Some(&JobRunState::Success)
        && state.step_output(index as u32) == Some(output)
        && state.pipeline.get("resume_candidate") == Some(output))
}

/// Resolve the adopting owner run and its bounded same-job retry chain
/// `[run, ..., owner]` when `run` is either the task's bound run itself or a
/// retry descendant of that bound run.
///
/// Resume admission allows one live run per lineage. A replay also names its
/// source as retry source but skips that check, so it can be live beside a
/// resumed run. It starts without checkpoints, so the caller finds no binding
/// in it and never asks for its owner.
fn resolve_active_adoption_owner(
    rt: &Host,
    run: &JobRun,
    state: &PipelineState,
    task: &Task,
    output: &Value,
    observational: bool,
) -> Result<(JobRun, Vec<String>), OrbitError> {
    let owner_id = task
        .job_run_id
        .as_deref()
        .ok_or_else(|| refuse("published adoption authority changed"))?;
    if owner_id == run.run_id {
        return Ok((run.clone(), vec![run.run_id.clone()]));
    }
    let mut chain = vec![run.run_id.clone()];
    let mut seen = BTreeSet::from([run.run_id.clone()]);
    let mut current = run.clone();
    let owner = loop {
        if chain.len() > MAX_ADOPTION_LINEAGE_HOPS {
            return Err(refuse("published adoption authority changed"));
        }
        let parent_id = current
            .retry_source_run_id
            .as_deref()
            .ok_or_else(|| refuse("published adoption authority changed"))?;
        if !seen.insert(parent_id.to_string()) {
            return Err(refuse("published adoption authority changed"));
        }
        let parent = get_job_run_backend(rt.stored(), parent_id)?
            .ok_or_else(|| refuse("published adoption authority changed"))?;
        if parent.run_id != parent_id || parent.job_id != run.job_id || !parent.state.is_terminal()
        {
            return Err(refuse("published adoption authority changed"));
        }
        owner_source_identity_with(rt.stored(), &parent, task, observational)?;
        chain.push(parent.run_id.clone());
        if parent.run_id == owner_id {
            break parent;
        }
        current = parent;
    };
    let owner_state = read_run_state(rt.stored(), &owner.run_id)?
        .ok_or_else(|| refuse("published adoption authority changed"))?;
    let owner_job = source_repair_definition(rt, &owner)?;
    let owner_worktree =
        authenticated_checkpoint(&owner_job, &owner_state, "worktree", "worktree_setup").ok();
    if !authenticated_adoption_checkpoint(&owner_job, &owner_state, &owner, output)?
        || owner_worktree != state.pipeline.get("worktree")
        || owner_worktree
            .and_then(|worktree| worktree.get("job_run_id"))
            .and_then(Value::as_str)
            != Some(owner.run_id.as_str())
    {
        return Err(refuse("published adoption authority changed"));
    }
    Ok((owner, chain))
}

fn resolve_owner_published_candidate(
    rt: &Run,
    task_id: &str,
    source_id: Option<&str>,
) -> Result<Option<SourceRepairBinding>, OrbitError> {
    let task = task::get_task(rt.stored(), task_id)?;
    if !rt.stored().task_run_is_local(&task) {
        return Ok(None);
    }
    let current = match &task.job_run_id {
        Some(id) => get_job_run_backend(rt.stored(), id)?,
        None => None,
    };
    // Claimed and local-only deliveries retain their existing candidate
    // contracts; this path authenticates owner PR publications only.
    if current.as_ref().is_some_and(|run| {
        run.job_id != workflow::TASK_PR_PIPELINE_JOB
            || run.input.as_ref().is_some_and(is_claimed_run)
    }) {
        return Ok(None);
    }
    let entries = task::get_task_history(rt.stored(), task_id)?;
    let records = entries
        .iter()
        .filter(|e| e.event == PUBLISHED_OWNER_REQUEUED_EVENT)
        .map(|e| {
            if e.by != "system" {
                return Err(refuse("untrusted publication preservation"));
            }
            parse_preserved(e).map(|record| (e.at, record))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let predecessor = || -> Result<String, OrbitError> {
        let current = current
            .as_ref()
            .ok_or_else(|| refuse("current execution missing"))?;
        let runs = rt
            .stored()
            .stores()
            .jobs()
            .list_job_runs_filtered(&JobRunQuery {
                job_id: Some(workflow::TASK_PR_PIPELINE_JOB.into()),
                task_id: Some(task_id.into()),
                limit: Some(SUCCESSOR_CHAIN_WINDOW),
                include_steps: false,
                ..Default::default()
            })?;
        if runs.first().is_none_or(|run| run.run_id != current.run_id) {
            return Err(refuse(
                "newer execution makes publication association ambiguous",
            ));
        }
        // Runs held on a busy footprint after adopting the publication
        // changed nothing remote; they stand aside for the publisher
        // they adopted, and must all name it [ORB-24993].
        let mut adopted = Vec::new();
        for run in runs.iter().skip(1) {
            let Some(run) = get_job_run_backend(rt.stored(), &run.run_id)? else {
                return Err(refuse("published predecessor is missing"));
            };
            if let Some(source) = footprint_held_adopted_source(rt.host(), &run)? {
                adopted.push(source);
                continue;
            }
            if adopted.iter().any(|source| *source != run.run_id) {
                return Err(refuse(
                    "a footprint-held attempt adopted another publication than its predecessor",
                ));
            }
            return Ok(run.run_id);
        }
        Err(refuse("published predecessor is missing"))
    };
    // Setup can stamp the task and lose its reply before checkpointing
    // the prior id. Never skip a newer attempt to find an older publication.
    let mut recovered_source;
    let mut held_retry_lineage: Option<Vec<String>> = None;
    let source_id: &str = match source_id {
        // The binding setup recorded may be a footprint-held run that only
        // adopted this publication [ORB-24993], or the bound publisher whose
        // held review-decision completion retry was preserved on requeue.
        Some(id) => {
            recovered_source = published_source_through_footprint_hold(rt.host(), id, false)?;
            if let Ok(pred_id) = predecessor()
                && pred_id != recovered_source
                && records.iter().any(|(_, r)| r.source_run_id == pred_id)
                && let Some(pred) = get_job_run_backend(rt.stored(), &pred_id)?
                && super::held_for_review_decision(&pred)
                && let Some(lineage) = held_completion_retry_lineage(
                    rt.stored(),
                    &pred,
                    &task,
                    Some(&recovered_source),
                )?
            {
                recovered_source = pred_id;
                held_retry_lineage = Some(lineage);
            }
            &recovered_source
        }
        None if !records.is_empty() || task.github_pr_number().is_some() => {
            recovered_source = predecessor()?;
            if let Some(pred) = get_job_run_backend(rt.stored(), &recovered_source)?
                && super::held_for_review_decision(&pred)
                && let Some(owner_id) = read_run_state(rt.stored(), &recovered_source)?
                    .and_then(|state| {
                        state
                            .pipeline
                            .get("worktree")?
                            .get("job_run_id")?
                            .as_str()
                            .map(str::to_string)
                    })
                    .filter(|owner| owner != &recovered_source)
            {
                held_retry_lineage =
                    held_completion_retry_lineage(rt.stored(), &pred, &task, Some(&owner_id))?;
            }
            &recovered_source
        }
        None => return Ok(None),
    };
    let source = get_job_run_backend(rt.stored(), source_id)?;
    if source.as_ref().is_some_and(|run| {
        run.job_id
            .starts_with(workflow::CLAIMED_DELIVERY_LEAF_PREFIX)
            || run.input.as_ref().is_some_and(is_claimed_run)
    }) {
        return Ok(None);
    }
    let state = read_run_state(rt.stored(), source_id)?;
    let published = state
        .as_ref()
        .is_some_and(PipelineState::published_through_pipeline);
    let matching = records
        .iter()
        .filter(|(_, r)| r.source_run_id == source_id)
        .collect::<Vec<_>>();
    // An operator discarded this run's candidate and no requeue kept its
    // publication: the next run implements fresh, which the generic
    // candidate lookup does once it sees the discard. Only a stopped
    // source may be left behind this way.
    if matching.is_empty()
        && let Some(stopped) = source.as_ref()
        && entries.iter().any(|e| {
            e.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT && e.at >= stopped.created_at
        })
    {
        if !run_finished_and_owner_stopped(stopped) {
            return Err(refuse(
                "a discarded publication's source execution is still live",
            ));
        }
        return Ok(None);
    }
    if matching.is_empty() && !published {
        if !records.is_empty() || task.github_pr_number().is_some() {
            // [ORB-20956] The discard predates the predecessor, but the
            // host records prove every attempt since then implemented
            // fresh because of it and published nothing.
            if let Some(current) = current.as_ref()
                && discard_survives_unpublished_successors(
                    rt, &task, current, source_id, &entries, &records,
                )?
            {
                return Ok(None);
            }
            // The immediate predecessor has no publication evidence. Its
            // liveness cannot identify the older publisher; require the
            // operator to select that source explicitly.
            return Err(refuse_operator_decision(format!(
                "a published candidate predates the current binding; predecessor \
                     '{source_id}' has no publication evidence; stop any newer attempts, \
                     then select the older publishing run for explicit source \
                     repair (orbit.run action resume with source_repair), or discard \
                     the candidate (orbit task update {} --status backlog \
                     --discard-candidate) so the next run implements fresh",
                task.id
            )));
        }
        return Ok(None);
    }
    if matching.len() != 1 {
        return Err(refuse_operator_decision(format!(
            "published candidate lacks a unique requeue binding; inspect explicit source \
                 repair for publishing run '{source_id}', or discard the candidate (orbit task \
                 update {} --status backlog --discard-candidate) so the next run implements fresh",
            task.id
        )));
    }
    if predecessor()? != source_id {
        return Err(refuse(
            "a newer owner attempt requires explicit source repair",
        ));
    }
    let source = source.ok_or_else(|| refuse("published source missing"))?;
    owner_source_identity(rt.stored(), &source, &task)?;
    if !adoptable_published_source(&source)
        || task::recorded_final_recovery(rt.stored(), task_id, source_id)?
            != Some(FinalRecoveryOutcome::Requeued)
        || matching[0].1.schema_version != 1
        || !task_matches_preserved_publication(
            &task,
            &entries,
            matching[0].0,
            &matching[0].1.task_digest,
        )?
        || entries.iter().any(|e| {
            e.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT && e.at >= source.created_at
        })
    {
        return Err(refuse_operator_decision(
            "published source is live, discarded, changed, or lacks an applied requeue",
        ));
    }
    if matching[0].1.failure_handoff {
        let state = read_run_state(rt.stored(), source_id)?
            .ok_or_else(|| refuse("source checkpoints missing"))?;
        if state.failure_activity_checkpoint.is_none() {
            return Err(refuse("preserved failure-handoff receipt disappeared"));
        }
        let definition = source_repair_definition(rt.host(), &source)?;
        return observe_handoff_publication(rt, source, task, state, definition)
            .map(|(_, _, binding)| Some(binding));
    }
    observe_published_source(
        rt,
        source,
        task,
        PublicationMode::Automatic,
        held_retry_lineage.as_deref(),
    )
    .map(|(_, _, binding)| Some(binding))
}

/// [ORB-20956] Whether an operator's discard of a publication still
/// governs `current`, although conclusively stopped attempts that
/// published nothing ran between them, so the run implements fresh
/// without another discard.
///
/// Walks the task's bindings from `current` back through `source_id`.
/// Each intervening attempt must be an owner-local single-task run that
/// stopped, kept no preservation record, published nothing (no push, PR
/// or publishing failure handoff), and whose authenticated host
/// checkpoints show it set up on the next older binding and implemented
/// fresh. The walk ends at the first attempt created after a discard
/// recorded since the next older binding began: that binding is the
/// discarded publisher, which must be a stopped owner-local run with
/// publication evidence and no preservation record, and the attempt's
/// fresh outcome must name it as the discarded source or have found no
/// candidate at all. Anything else is unproven, and the caller keeps its
/// refusal.
fn discard_survives_unpublished_successors(
    rt: &Run,
    task: &Task,
    current: &JobRun,
    source_id: &str,
    entries: &[TaskHistoryEntry],
    records: &[(chrono::DateTime<Utc>, PreservedPublication)],
) -> Result<bool, OrbitError> {
    let runs = rt
        .stored()
        .stores()
        .jobs()
        .list_job_runs_filtered(&JobRunQuery {
            task_id: Some(task.id.clone()),
            limit: Some(SUCCESSOR_CHAIN_WINDOW),
            include_steps: false,
            ..Default::default()
        })?
        .into_iter()
        .filter(|run| workflow::is_delivery_leaf_job_by_claimed_prefix(&run.job_id))
        .collect::<Vec<_>>();
    if runs.first().is_none_or(|run| run.run_id != current.run_id)
        || runs.get(1).is_none_or(|run| run.run_id != source_id)
    {
        return Ok(false);
    }
    for pair in runs[1..].windows(2) {
        let [member, older] = pair else {
            return Ok(false);
        };
        let Some(member) = get_job_run_backend(rt.stored(), &member.run_id)? else {
            return Ok(false);
        };
        let Some(resumed) = unpublished_fresh_attempt(rt, task, &member, &older.run_id, records)?
        else {
            return Ok(false);
        };
        let discarded = entries.iter().any(|e| {
            e.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT
                && e.at >= older.created_at
                && e.at < member.created_at
        });
        if !discarded {
            continue;
        }
        let names_discarded = resumed["reason_code"] == "candidate_discarded"
            && resumed["source_run_id"] == older.run_id.as_str();
        let found_none =
            resumed["reason_code"] == "no_candidate" && resumed["source_run_id"].is_null();
        let Some(publisher) = get_job_run_backend(rt.stored(), &older.run_id)? else {
            return Ok(false);
        };
        let published = read_run_state(rt.stored(), &publisher.run_id)?.is_some_and(|state| {
            state.run_id == publisher.run_id && state.published_through_pipeline()
        });
        return Ok((names_discarded || found_none)
            && published
            && owner_source_identity(rt.stored(), &publisher, task).is_ok()
            && run_finished_and_owner_stopped(&publisher)
            && !records
                .iter()
                .any(|(_, r)| r.source_run_id == publisher.run_id));
    }
    Ok(false)
}

/// The authenticated fresh `candidate_resume` output of `member`, when it
/// is a conclusively stopped owner-local attempt set up on `older_id`
/// that published nothing and left no commit checkpoint or uncommitted
/// work; `None` otherwise.
fn unpublished_fresh_attempt(
    rt: &Run,
    task: &Task,
    member: &JobRun,
    older_id: &str,
    records: &[(chrono::DateTime<Utc>, PreservedPublication)],
) -> Result<Option<Value>, OrbitError> {
    if owner_source_identity(rt.stored(), member, task).is_err()
        || !matches!(member.state, JobRunState::Failed | JobRunState::Cancelled)
        || !run_finished_and_owner_stopped(member)
        || records
            .iter()
            .any(|(_, r)| r.source_run_id == member.run_id)
    {
        return Ok(None);
    }
    let Some(state) = read_run_state(rt.stored(), &member.run_id)? else {
        return Ok(None);
    };
    // A failure handoff commits and publishes whatever the run left; only
    // its recorded no-candidate outcome published nothing. A commit
    // checkpoint is candidate evidence the next adoption would not resume,
    // so it fails the same bar `observe_successor_member` applies.
    if state.run_id != member.run_id
        || state.job_id != member.job_id
        || PUBLICATION_KEYS
            .iter()
            .any(|k| state.pipeline.get(k).is_some_and(|v| !v.is_null()))
        || member
            .steps
            .iter()
            .any(|s| PUBLICATION_KEYS.contains(&s.target_id.as_str()))
        || state
            .failure_activity_checkpoint
            .as_ref()
            .is_some_and(|c| c.output["decision"] != "no_candidate")
    {
        return Ok(None);
    }
    // Work the attempt left uncommitted is a resume candidate the next
    // run's new worktree would not carry; unreadable changes are unproven.
    match task::retained_candidate(rt, task, Some(&member.run_id), Some(member)) {
        RetainedCandidate::Present {
            changed_paths: Ok(paths),
            ..
        } if paths.is_empty() => {}
        RetainedCandidate::Absent { .. } => {}
        RetainedCandidate::Present { .. } => return Ok(None),
    }
    let definition = source_repair_definition(rt.host(), member)?;
    let checkpoint = |id, action| authenticated_checkpoint(&definition, &state, id, action).ok();
    let (Some(worktree), Some(resumed)) = (
        checkpoint("worktree", "worktree_setup"),
        checkpoint("resume_candidate", "candidate_resume"),
    ) else {
        return Ok(None);
    };
    let fresh = worktree["prior_job_run_id"] == older_id
        && worktree["prior_foreign_run"].is_null()
        && resumed["phase"] == "candidate_resume"
        && resumed["outcome"] == "fresh"
        && resumed["implement"] == true
        && resumed["base_sha"] == worktree["base_sha"]
        && resumed["reused_branch"].is_null()
        && resumed["prior_pull_request"].is_null();
    Ok(fresh.then(|| resumed.clone()))
}

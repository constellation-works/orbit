//! Requeueing a published owner: the requeue source and its refusal, the
//! preservation record, published resume and owner source identity.

use orbit_types::workflow;
use orbit_types::workflow::is_claimed_run;

use super::read_owner_publication_binding_with;
use super::source_checks::{
    OWN_PUBLICATION_KEYS, adoptable_published_source, footprint_held, held_for_review_decision,
    held_on_forge_observation, parse_preserved, preserved_entry,
    require_stopped_failed_requeue_source,
};
use super::{PUBLISHED_OWNER_REQUEUED_EVENT, PreservedPublication, PublishedResume};
use crate::app::run::TaskPort;
use crate::app::run::get_job_run_backend;
use crate::app::run::read_run_state;
use crate::app::run::resume::source_repair::adoption::task_matches_preserved_publication;
use crate::app::run::resume::source_repair::newest_delivery;
use crate::app::run::resume::source_repair::observation::authenticated_checkpoint;
use crate::app::run::resume::source_repair::requeue_route::blocked_handoff_pull_request;
use crate::app::run::resume::source_repair::*;
use crate::app::task;
use crate::app::task::FinalRecoveryOutcome;
use crate::app::task::{OwnerSourceIdentityRefusal, PipelineWaitPublication};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

/// Who reads a preserved publication, which decides how it is judged.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PublicationReader {
    Admission,
    Settlement,
    /// The one reader that also counts failure-handoff publications.
    Pilot,
}

impl TaskPort<'_> {
    /// The task's newest `task_pr_pipeline` run when it is a conclusively stopped
    /// `Held` review-decision completion-retry successor (`review_decision_pending`)
    /// of `bound_id`, together with its authenticated lineage `[bound_id, ..., run]`.
    pub(in crate::app::run::resume::source_repair) fn held_review_decision_completion_retry(
        &self,
        task: &Task,
        bound_id: &str,
    ) -> Result<Option<(String, JobRun, Vec<String>)>, OrbitError> {
        let Some(held) = self
            .newest_held_delivery_run(task)?
            .filter(|run| run.run_id != bound_id)
        else {
            return Ok(None);
        };
        if !held_for_review_decision(&held) {
            return Ok(None);
        }
        let Some(lineage) =
            held_completion_retry_lineage(self.0.stored(), &held, task, Some(bound_id))?
        else {
            return Ok(None);
        };
        Ok(Some((held.run_id.clone(), held, lineage)))
    }

    /// How `task`'s bound local run published through its own pipeline, for
    /// wait review. `None` when the bound run did not publish through its
    /// pipeline; `AuthenticatedPr` only when it is an exact owner-local
    /// `task_pr_pipeline` run with an authenticated `pr_open` checkpoint.
    pub(crate) fn pipeline_wait_publication_impl(
        &self,
        task: &Task,
    ) -> Result<Option<PipelineWaitPublication>, OrbitError> {
        let rt = self.0;
        if !rt.stored().task_run_is_local(task) {
            return Ok(None);
        }
        let Some(bound_id) = task.job_run_id.as_deref() else {
            return Ok(None);
        };
        let Some(state) = read_run_state(rt.stored(), bound_id)? else {
            return Ok(None);
        };
        if !state.published_through_pipeline() {
            return Ok(None);
        }
        let Some((source, pr_open)) = published_owner_requeue_source(rt.host(), task, bound_id)?
        else {
            return Ok(Some(PipelineWaitPublication::Unresumable(None)));
        };
        if let Some(reason) = owner_source_identity_refusal(rt.stored(), &source, task)? {
            return Ok(Some(PipelineWaitPublication::Unresumable(Some(reason))));
        }
        if !pr_open {
            return Ok(Some(PipelineWaitPublication::Unresumable(Some(
                OwnerSourceIdentityRefusal::PrCheckpointMissing,
            ))));
        }
        Ok(Some(PipelineWaitPublication::AuthenticatedPr))
    }
}

/// The preserved publication `run` adopted, when `run` is a resumed
/// published delivery that ended held on its busy deferred footprint
/// without publishing anything of its own.
///
/// Such a run skips final recovery, so nothing re-preserves the
/// publication under its id, and terminal cleanup leaves the task bound
/// to it. It changed nothing remote: the publication it adopted is still
/// exactly the one the next run must adopt, so the published-resume
/// lookups judge that source instead [ORB-24993]. The adoption is
/// authenticated as recorded ([`super::read_owner_publication_binding`]);
/// anything unproven answers `None` and keeps the ordinary refusal.
pub(crate) fn footprint_held_adopted_source(
    rt: &Host,
    run: &JobRun,
) -> Result<Option<String>, OrbitError> {
    footprint_held_adopted_source_with(rt, run, false)
}

pub(in crate::app::run::resume::source_repair) fn footprint_held_adopted_source_with(
    rt: &Host,
    run: &JobRun,
    observational: bool,
) -> Result<Option<String>, OrbitError> {
    Ok(footprint_held_adoption(rt, run, observational)?.map(|binding| binding.source_run_id))
}

/// The authenticated adoption of a footprint-held resumed delivery that
/// recorded no push or pull request of its own
/// ([`footprint_held_adopted_source`]).
pub(in crate::app::run::resume::source_repair) fn footprint_held_adoption(
    rt: &Host,
    run: &JobRun,
    observational: bool,
) -> Result<Option<SourceRepairBinding>, OrbitError> {
    read_footprint_held_adoption(rt, run, observational, false)
}

fn read_footprint_held_adoption(
    rt: &Host,
    run: &JobRun,
    observational: bool,
    settling: bool,
) -> Result<Option<SourceRepairBinding>, OrbitError> {
    if !footprint_held(run) {
        return Ok(None);
    }
    let Some(state) = read_run_state(rt.stored(), &run.run_id)? else {
        return Ok(None);
    };
    if OWN_PUBLICATION_KEYS
        .iter()
        .any(|key| state.pipeline.get(*key).is_some_and(|v| !v.is_null()))
    {
        return Ok(None);
    }
    let binding = if settling {
        super::candidate::read_publication_binding_for_settlement(rt, &run.run_id)
    } else {
        read_owner_publication_binding_with(rt, &run.run_id, false, observational, None)
    };
    Ok(binding.ok().flatten())
}

pub(crate) fn footprint_held_settlement_source(
    rt: &Host,
    run: &JobRun,
) -> Result<Option<String>, OrbitError> {
    Ok(read_footprint_held_adoption(rt, run, false, true)?.map(|binding| binding.source_run_id))
}

/// `run_id`, or the publication it adopted when it is a footprint-held
/// resumed delivery ([`footprint_held_adopted_source`]).
pub(super) fn published_source_through_footprint_hold(
    rt: &Host,
    run_id: &str,
    settling: bool,
) -> Result<String, OrbitError> {
    let adopted = match get_job_run_backend(rt.stored(), run_id)? {
        Some(run) if settling => footprint_held_settlement_source(rt, &run)?,
        Some(run) => footprint_held_adopted_source(rt, &run)?,
        None => None,
    };
    Ok(adopted.unwrap_or_else(|| run_id.to_string()))
}

/// The held run whose resume is `task`'s candidate-preserving next step:
/// the task's newest delivery, stopped `held` on a read-only forge
/// observation, an exact owner-local single-task execution of `task`
/// bound to it, with no discard since it started. A requeue refuses
/// such a source; `orbit job resume` re-reads the pull request at its
/// published head and readmits the task. Reads local records
/// only. `None` when any prerequisite is unproven.
pub(crate) fn held_forge_observation_source(
    rt: &Stored,
    task: &Task,
) -> Result<Option<String>, OrbitError> {
    if !rt.task_run_is_local(task) {
        return Ok(None);
    }
    let Some(bound) = task.job_run_id.as_deref() else {
        return Ok(None);
    };
    let Some(newest) = newest_delivery(rt, task)? else {
        return Ok(None);
    };
    let Some(source) = get_job_run_backend(rt, &newest.run_id)? else {
        return Ok(None);
    };
    if !held_on_forge_observation(&source)
        || (source.run_id != bound && source.retry_source_run_id.as_deref() != Some(bound))
        || owner_source_identity_refusal(rt, &source, task)?.is_some()
        || task::get_task_history(rt, &task.id)?.iter().any(|e| {
            e.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT && e.at >= source.created_at
        })
    {
        return Ok(None);
    }
    Ok(Some(source.run_id))
}

/// Why a requeue of `task` must not preserve `run_id`'s publication: the
/// run published, but is not the exact owner-local single-task execution
/// the next run's candidate resume authenticates, or pushed without an
/// authenticated `pr_open` checkpoint, so a successor would only fail
/// there. The source must also be the latest delivery bound to the task.
/// `None` when nothing is published or the source passes all checks.
pub(crate) fn published_owner_requeue_refusal(
    rt: &Host,
    task: &Task,
    run_id: &str,
) -> Result<Option<OwnerSourceIdentityRefusal>, OrbitError> {
    let Some((source, pr_open)) = published_owner_requeue_source(rt, task, run_id)? else {
        return Ok(None);
    };
    if let Some(reason) = owner_source_identity_refusal(rt.stored(), &source, task)? {
        return Ok(Some(reason));
    }
    if !pr_open {
        return Ok(Some(OwnerSourceIdentityRefusal::PrCheckpointMissing));
    }
    // Completion retries inherit pr_open without rebinding the task. Setup
    // passes the bound id to adoption, which also requires the immediate
    // predecessor. A record under any other id would strand the successor.
    if task.job_run_id.as_deref() != Some(run_id)
        || newest_delivery(rt.stored(), task)?.is_none_or(|run| run.run_id != run_id)
    {
        return Ok(Some(OwnerSourceIdentityRefusal::PublicationBinding));
    }
    Ok(None)
}

/// Called under the final-recovery task lock; stored atomically with its
/// decision. Refuses a publication candidate resume would refuse
/// ([`published_owner_requeue_refusal`]) rather than preserve it.
pub(crate) fn published_owner_requeue_record(
    rt: &Host,
    task: &Task,
    run_id: &str,
) -> Result<Option<TaskHistoryEntry>, OrbitError> {
    published_owner_requeue_record_with(rt, task, run_id, false)
}

pub(crate) fn published_owner_requeue_record_with(
    rt: &Host,
    task: &Task,
    run_id: &str,
    observational: bool,
) -> Result<Option<TaskHistoryEntry>, OrbitError> {
    let Some((source, pr_open)) = published_owner_requeue_source(rt, task, run_id)? else {
        return Ok(None);
    };
    owner_source_identity_with(rt.stored(), &source, task, observational)?;
    if !pr_open {
        return Err(refuse_operator_decision(format!(
            "published candidate cannot be resumed: {}",
            OwnerSourceIdentityRefusal::PrCheckpointMissing
        )));
    }
    let record = PreservedPublication {
        schema_version: 1,
        source_run_id: run_id.into(),
        task_digest: task_digest(task)?,
        failure_handoff: false,
    };
    preserved_entry(&record).map(Some)
}

/// Whether `task`'s next run resumes the publication a final-recovery
/// requeue of its current run preserved, judged from durable records
/// alone: no Git or forge read, so admission can ask it of every backlog
/// task on every pass.
///
/// Such a run does not edit the working tree before it adopts the
/// existing branch and pull request, so admission does not hold it behind
/// other tasks' context locks; any agent edit it makes later takes the
/// footprint locks first (`acquire_deferred_footprint`), unless an
/// operator's explicit ship un-defers them at the gate. The full
/// authentication — branch, remote and pull-request heads — still runs
/// when the next run adopts, and refuses what this cannot see.
pub(crate) fn published_resume(
    rt: &Run,
    task: &Task,
) -> Result<Option<PublishedResume>, OrbitError> {
    preserved_publication(rt, task, PublicationReader::Admission)
}

pub(crate) fn published_resume_for_settlement(
    rt: &Run,
    task: &Task,
) -> Result<Option<PublishedResume>, OrbitError> {
    preserved_publication(rt, task, PublicationReader::Settlement)
}

/// Whether `task`'s next run would still adopt a publication a requeue
/// kept: one [`published_resume`] accepts, or a failure-handoff
/// `[BLOCKED]` pull request. Reads durable records only.
///
/// Only the automatic pilot and its stale-feasibility hold ask this, so
/// they leave the digested selectors and crew alone. A failure-handoff
/// publication gets no lock bypass and no claim hold from it.
pub(crate) fn has_kept_publication(rt: &Run, task: &Task) -> Result<bool, OrbitError> {
    Ok(preserved_publication(rt, task, PublicationReader::Pilot)?.is_some())
}

fn preserved_publication(
    rt: &Run,
    task: &Task,
    reader: PublicationReader,
) -> Result<Option<PublishedResume>, OrbitError> {
    let settling = reader == PublicationReader::Settlement;
    let Some(bound_id) = task.job_run_id.as_deref() else {
        return Ok(None);
    };
    if task.status != TaskStatus::Backlog || !rt.stored().task_run_is_local(task) {
        return Ok(None);
    }
    // A footprint hold requeues the task still bound to the held run,
    // which only adopted this publication [ORB-24993]. A held review-decision
    // completion retry leaves `task.job_run_id` on the bound publisher while
    // preserving the publication under the held retry's id.
    let base_source_id = published_source_through_footprint_hold(rt.host(), bound_id, settling)?;
    let (source_id, source, discard_since) =
        match TaskPort(rt).held_review_decision_completion_retry(task, &base_source_id)? {
            Some((retry_id, retry, _)) => {
                let owner_created = get_job_run_backend(rt.stored(), &base_source_id)?
                    .map_or(retry.created_at, |owner| {
                        owner.created_at.min(retry.created_at)
                    });
                (retry_id, retry, owner_created)
            }
            None => {
                let Some(source) = get_job_run_backend(rt.stored(), &base_source_id)? else {
                    return Ok(None);
                };
                let created = source.created_at;
                (base_source_id, source, created)
            }
        };
    let source_id = source_id.as_str();
    if source.job_id != workflow::TASK_PR_PIPELINE_JOB
        || source.input.as_ref().is_none_or(|i| {
            is_claimed_run(i) || carried_task_ids(i) != BTreeSet::from([task.id.clone()])
        })
        || !adoptable_published_source(&source)
    {
        return Ok(None);
    }
    let entries = task::get_task_history(rt.stored(), &task.id)?;
    let mut records = entries
        .iter()
        .filter(|e| e.event == PUBLISHED_OWNER_REQUEUED_EVENT)
        .filter_map(|e| {
            (e.by == "system")
                .then(|| parse_preserved(e).ok())
                .flatten()
                .filter(|record| record.source_run_id == source_id)
                .map(|record| (e.at, record))
        });
    let (Some((preserved_at, record)), None) = (records.next(), records.next()) else {
        return Ok(None);
    };
    // The record digests the task as stored; a caller's copy may carry
    // admission's resolved crew. The shared published-PR reconciliation walk
    // used for durable `published_resume` eligibility and candidate adoption
    // checks each entry against the crew/source state it claims to produce.
    // It accepts source-preserving usage-pressure `crew_redrawn` entries and
    // typed system `crew_assigned` write-backs from pool, provider hold,
    // provider limit, allowlist, usage pressure and experiment when the
    // assignment has no cause, both before fields are known, and its after
    // crew/source match the current state. Explicit source repair uses its
    // separate authorization window [ORB-36057].
    if record.schema_version != 1
        || (record.failure_handoff && reader != PublicationReader::Pilot)
        || !task_matches_preserved_publication(
            &task::get_task(rt.stored(), &task.id)?,
            &entries,
            preserved_at,
            &record.task_digest,
        )?
        || entries.iter().any(|e| {
            e.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT && e.at >= discard_since
        })
        || task::recorded_final_recovery(rt.stored(), &task.id, source_id)?
            != Some(FinalRecoveryOutcome::Requeued)
    {
        return Ok(None);
    }
    let state = read_run_state(rt.stored(), source_id)?;
    // Adoption refuses a failure-handoff record whose receipt is gone.
    if record.failure_handoff && !state.as_ref().is_some_and(blocked_handoff_pull_request) {
        return Ok(None);
    }
    let pull_request = state.and_then(|state| {
        state.pipeline.get("pr_open")?["pr_number"]
            .as_str()
            .map(str::to_string)
    });
    Ok(Some(PublishedResume {
        source_run_id: source_id.to_string(),
        pull_request,
    }))
}

/// Check local handoff-requeue preconditions without contacting remotes
/// or the forge.
pub(crate) fn failure_handoff_local_gate(
    rt: &Stored,
    task: &Task,
) -> Result<(String, JobRun, orbit_types::workflow::PipelineState), OrbitError> {
    failure_handoff_local_gate_with(rt, task, None, false)
}

pub(crate) fn failure_handoff_local_gate_with(
    rt: &Stored,
    task: &Task,
    history: Option<&[TaskHistoryEntry]>,
    observational: bool,
) -> Result<(String, JobRun, orbit_types::workflow::PipelineState), OrbitError> {
    let (source_id, source) = stopped_failed_requeue_source_with(
        rt,
        task,
        "the task's failure handoff belongs to another machine",
        "the task has no run whose failure handoff it could resume",
        observational,
    )?;
    let entries = task::given_or_read_history(rt, &task.id, history)?;
    require_stopped_failed_requeue_source(&source)?;
    require_current_requeue_source(rt, task, &source, &source_id, &entries)?;
    let state =
        read_run_state(rt, &source_id)?.ok_or_else(|| refuse("source checkpoints missing"))?;
    if state.failure_activity_checkpoint.is_none() {
        return Err(refuse("the run published no failure-handoff PR"));
    }
    Ok((source_id, source, state))
}

/// Authenticate the failure-handoff PR `task`'s stopped run published,
/// and return the preservation record a requeue appends with the binding
/// the next run adopts. Does not write anything; called before admission
/// takes the task write lock, since authenticating asks the remote and
/// the forge; nothing is written here.
pub(crate) fn failure_handoff_requeue_record_with(
    rt: &Run,
    task: &Task,
    history: Option<&[TaskHistoryEntry]>,
    observational: bool,
) -> Result<(TaskHistoryEntry, SourceRepairBinding), OrbitError> {
    let (source_id, source, state) =
        failure_handoff_local_gate_with(rt.stored(), task, history, observational)?;
    let definition = source_repair_definition(rt.host(), &source)?;
    let (_, _, binding) = observe_handoff_publication_with(
        rt,
        source,
        task.clone(),
        state,
        definition,
        HandoffReads {
            history,
            observational,
            allow_adoption_conflict: false,
        },
    )?;
    let record = PreservedPublication {
        schema_version: 1,
        source_run_id: source_id,
        task_digest: task_digest(task)?,
        failure_handoff: true,
    };
    Ok((preserved_entry(&record)?, binding))
}

/// Whether `entries` hold exactly one system record preserving failed run
/// `source_id`'s own pipeline publication, the record a final-recovery
/// requeue writes, not a failure-handoff one. Such a run ends without the
/// failure-handoff receipt a failed publication otherwise carries, because
/// its failure activity never runs after a settled recovery.
pub(in crate::app::run::resume::source_repair) fn final_recovery_preserved_publication(
    source_id: &str,
    entries: &[TaskHistoryEntry],
) -> bool {
    let mut records = entries
        .iter()
        .filter(|e| e.event == PUBLISHED_OWNER_REQUEUED_EVENT && e.by == "system")
        .filter_map(|e| parse_preserved(e).ok())
        .filter(|record| record.source_run_id == source_id);
    matches!(
        (records.next(), records.next()),
        (Some(record), None) if record.schema_version == 1 && !record.failure_handoff
    )
}

/// The preservation record an operator requeue appends for `entry`, given
/// the records `task` already holds. Admission takes exactly one record
/// per source run, so the same record already on record binds the
/// publication and nothing is appended (`None`). A different record for
/// that run would be a second one, which admission refuses, so it is
/// refused here before anything is written. Read the whole preservation
/// history: an identical first record cannot hide a duplicate, malformed
/// or untrusted record that the next admission would refuse.
pub(crate) fn preservation_to_append_with(
    rt: &Stored,
    task: &Task,
    entry: TaskHistoryEntry,
    history: Option<&[TaskHistoryEntry]>,
) -> Result<Option<TaskHistoryEntry>, OrbitError> {
    let record = parse_preserved(&entry)?;
    let entries = task::given_or_read_history(rt, &task.id, history)?;
    let mut matching = None;
    for existing in entries
        .iter()
        .filter(|e| e.event == PUBLISHED_OWNER_REQUEUED_EVENT)
    {
        if existing.by != "system" {
            return Err(refuse("untrusted publication preservation"));
        }
        let existing = parse_preserved(existing)?;
        if existing.source_run_id != record.source_run_id {
            continue;
        }
        if matching.replace(existing).is_some() {
            return Err(refuse_operator_decision(
                "published candidate lacks a unique requeue binding",
            ));
        }
    }
    match matching {
        Some(existing) if existing == record => Ok(None),
        Some(_) => Err(refuse(format!(
            "a different publication of run `{}` is already preserved on the task",
            record.source_run_id
        ))),
        None => Ok(Some(entry)),
    }
}

/// Whether `task`, last delivered by an owner PR run, has a pull request
/// or a publication-preservation record on record. With no
/// failure-handoff receipt binding them, the next admission refuses such
/// a task (`owner_published_candidate`), so a requeue without a discard
/// would only strand it. A claimed or local-only delivery keeps its own
/// candidate contract, as that admission does: a claim's kept candidate
/// republishes through its own pull request.
pub(crate) fn unbound_publication_on_record_with(
    rt: &Stored,
    task: &Task,
    history: Option<&[TaskHistoryEntry]>,
) -> Result<bool, OrbitError> {
    if !rt.task_run_is_local(task) {
        return Ok(false);
    }
    if let Some(run_id) = task.job_run_id.as_deref() {
        let owner_pr = get_job_run_backend(rt, run_id)?.is_some_and(|run| {
            run.job_id == workflow::TASK_PR_PIPELINE_JOB
                && run
                    .input
                    .as_ref()
                    .is_none_or(|input| !is_claimed_run(input))
        });
        // A run missing here is a follower's claimed leaf.
        if !owner_pr {
            return Ok(false);
        }
    }
    let entries = task::given_or_read_history(rt, &task.id, history)?;
    let discarded_at = entries
        .iter()
        .rev()
        .find(|entry| entry.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT)
        .map(|entry| entry.at);
    if entries.iter().any(|entry| {
        entry.event == PUBLISHED_OWNER_REQUEUED_EVENT && discarded_at.is_none_or(|at| entry.at > at)
    }) {
        return Ok(true);
    }
    let Some(pr) = task.github_pr_number() else {
        return Ok(false);
    };
    let Some(discarded_at) = discarded_at else {
        return Ok(true);
    };
    // A retained reference is retired only when a pre-discard run's own
    // `pr_open` or `[BLOCKED]` failure-handoff checkpoint identifies that
    // exact PR. Unknown links remain conservative.
    let runs = rt.stores().jobs().list_job_runs_filtered(&JobRunQuery {
        job_id: Some(workflow::TASK_PR_PIPELINE_JOB.into()),
        task_id: Some(task.id.clone()),
        include_steps: false,
        ..Default::default()
    })?;
    for run in runs
        .into_iter()
        .filter(|run| run.created_at <= discarded_at)
    {
        if read_run_state(rt, &run.run_id)?.is_some_and(|state| {
            state
                .pipeline
                .get("pr_open")
                .and_then(|opened| opened["pr_number"].as_str())
                == Some(pr)
                || state.failure_handoff_published_pr(&task.id, pr)
        }) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Resolve `task`'s bound run, using the caller's nonlocal/missing messages.
pub(in crate::app::run::resume::source_repair) fn stopped_failed_requeue_source_with(
    rt: &Stored,
    task: &Task,
    nonlocal: &'static str,
    missing_binding: &'static str,
    observational: bool,
) -> Result<(String, JobRun), OrbitError> {
    if !rt.task_run_is_local(task) {
        return Err(refuse(nonlocal));
    }
    let source_id = task
        .job_run_id
        .as_deref()
        .ok_or_else(|| refuse(missing_binding))?;
    let source =
        get_job_run_backend(rt, source_id)?.ok_or_else(|| refuse("the task's run is missing"))?;
    owner_source_identity_with(rt, &source, task, observational)?;
    Ok((source_id.to_string(), source))
}

/// Refuse on a discard at/after `source` creation or a newer run.
/// `entries` is already-read history, preserving each path's read timing.
pub(in crate::app::run::resume::source_repair) fn require_current_requeue_source(
    rt: &Stored,
    task: &Task,
    source: &JobRun,
    source_id: &str,
    entries: &[TaskHistoryEntry],
) -> Result<(), OrbitError> {
    if entries.iter().any(|e| {
        e.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT && e.at >= source.created_at
    }) {
        return Err(refuse("an operator discarded this run's candidate"));
    }
    let newest = newest_delivery(rt, task)?;
    if newest.as_ref().is_none_or(|run| run.run_id != source_id) {
        if let Some(run) = newest.as_ref().filter(|run| run.state == JobRunState::Held)
            && let Some(held) = get_job_run_backend(rt, &run.run_id)?
        {
            let in_held_lineage = held_completion_retry_lineage(rt, &held, task, Some(source_id))
                .ok()
                .flatten()
                .is_some();
            let direct_retry = held.retry_source_run_id.as_deref() == Some(source_id);
            if in_held_lineage || direct_retry {
                let code = held
                    .steps
                    .last()
                    .and_then(|step| step.error_code.as_deref());
                if code == Some(workflow::DeliveryRefusal::CheckEvidenceInconclusive.error_code()) {
                    return Err(refuse(format!(
                        "newer execution makes publication association ambiguous; completion run '{}' is held on inconclusive check evidence; resume it with `orbit job resume {}`",
                        run.run_id, run.run_id
                    )));
                }
                if code == Some(workflow::DeliveryRefusal::ForgeObservationUnavailable.error_code())
                {
                    return Err(refuse(format!(
                        "newer execution makes publication association ambiguous; completion run '{}' is held on an unreadable forge observation; resume it with `orbit job resume {}`",
                        run.run_id, run.run_id
                    )));
                }
                if code == Some(workflow::DeliveryRefusal::RepairDispatched.error_code()) {
                    // The held hand-back is the run source repair accepts; the
                    // task stays bound to this owner.
                    return Err(refuse(format!(
                        "newer execution makes publication association ambiguous; auto-fix run '{}' is held after a dispatched repair; run `source_repair` on that run instead",
                        run.run_id
                    )));
                }
                if in_held_lineage {
                    use crate::app::run::resume::source_repair::publication;
                    let local_repair = read_run_state(rt, &held.run_id)?
                        .and_then(|state| publication::recorded_unpublished_completion_head(&state))
                        .map(|head| format!(" (holding unpublished local repair `{head}`)"))
                        .unwrap_or_default();
                    if held_for_review_decision(&held) {
                        return Err(refuse(format!(
                            "newer execution makes publication association ambiguous; auto-fix run '{}' is held for a review decision{local_repair}; run `source_repair` on '{}' (`orbit.run` action `resume` with `source_repair`) instead",
                            run.run_id, run.run_id
                        )));
                    }
                    return Err(refuse(format!(
                        "newer execution makes publication association ambiguous; held successor run '{}' holds this publication{local_repair}; run `source_repair` on '{}' (`orbit.run` action `resume` with `source_repair`) instead",
                        run.run_id, run.run_id
                    )));
                }
            }
        }
        return Err(refuse(
            "newer execution makes publication association ambiguous",
        ));
    }
    Ok(())
}

/// Refuse unless `source` is an exact owner-local single-task execution
/// of `task`, naming the predicate that failed
/// ([`owner_source_identity_refusal`]).
pub(in crate::app::run::resume::source_repair) fn owner_source_identity(
    rt: &Stored,
    source: &JobRun,
    task: &Task,
) -> Result<(), OrbitError> {
    owner_source_identity_with(rt, source, task, false)
}

pub(in crate::app::run::resume::source_repair) fn owner_source_identity_with(
    rt: &Stored,
    source: &JobRun,
    task: &Task,
    observational: bool,
) -> Result<(), OrbitError> {
    match owner_source_identity_refusal_with(rt, source, task, observational)? {
        None => Ok(()),
        Some(OwnerSourceIdentityRefusal::LocalIdentityMissing) => {
            Err(refuse("local identity missing"))
        }
        Some(reason) => Err(refuse_operator_decision(format!(
            "published candidate is not an exact owner-local single-task execution: {reason}"
        ))),
    }
}

/// A completed publication can be verified beside a later claim. Its
/// claim remains fenced by settlement until the identified merge is proven.
pub(super) fn source_identity_for_settlement(
    rt: &Stored,
    source: &JobRun,
    task: &Task,
) -> Result<(), OrbitError> {
    match owner_source_identity_refusal_with(rt, source, task, false)? {
        None | Some(OwnerSourceIdentityRefusal::ExecutionClaim) => Ok(()),
        Some(reason) => Err(refuse(format!(
            "published candidate identity differs: {reason}"
        ))),
    }
}

/// The first owner-source identity predicate `source` fails for `task`,
/// or `None` when it is an exact owner-local single-task execution. The
/// predicates run in a fixed order and the store reads only after the
/// record checks pass, so each failing source reports one reason.
pub(crate) fn owner_source_identity_refusal(
    rt: &Stored,
    source: &JobRun,
    task: &Task,
) -> Result<Option<OwnerSourceIdentityRefusal>, OrbitError> {
    owner_source_identity_refusal_with(rt, source, task, false)
}

pub(crate) fn owner_source_identity_refusal_with(
    rt: &Stored,
    source: &JobRun,
    task: &Task,
    observational: bool,
) -> Result<Option<OwnerSourceIdentityRefusal>, OrbitError> {
    let Some(local) = rt.automation_machine_identity() else {
        return Ok(Some(OwnerSourceIdentityRefusal::LocalIdentityMissing));
    };
    let reason = if source.job_id != workflow::TASK_PR_PIPELINE_JOB {
        OwnerSourceIdentityRefusal::JobKind
    } else if source
        .executed_on
        .as_ref()
        .is_none_or(|o| o.machine_id != local)
    {
        OwnerSourceIdentityRefusal::SourceMachine
    } else if task
        .job_run_machine
        .as_ref()
        .is_none_or(|o| o.machine_id != local)
    {
        OwnerSourceIdentityRefusal::TaskMachine
    } else if source.input.as_ref().is_some_and(is_claimed_run) {
        OwnerSourceIdentityRefusal::ClaimedInput
    } else if source
        .input
        .as_ref()
        .is_none_or(|i| carried_task_ids(i) != BTreeSet::from([task.id.clone()]))
    {
        OwnerSourceIdentityRefusal::TaskSet
    } else if rt
        .stores()
        .jobs()
        .local_pull_for_run(&source.run_id)?
        .is_some()
    {
        OwnerSourceIdentityRefusal::LocalPull
    } else {
        let claims = if observational && !rt.task().held_by_owner() {
            rt.stores()
                .tasks()
                .observe_task_execution_claims(&task.id)?
        } else {
            task::resolve_task_execution_claims(rt, &task.id)?
        };
        if claims.is_empty() {
            return Ok(None);
        }
        OwnerSourceIdentityRefusal::ExecutionClaim
    };
    Ok(Some(reason))
}

/// `run_id`'s run, when a requeue of `task` would preserve its publication:
/// a local, unclaimed owner PR run that pushed or opened its pull request.
/// The flag is whether it recorded an authenticated successful `pr_open`
/// checkpoint, the evidence adoption of a non-explicit source requires
/// (source-repair proof): a push whose PR open failed or never ran has
/// none, so a successor could not adopt it.
fn published_owner_requeue_source(
    rt: &Host,
    task: &Task,
    run_id: &str,
) -> Result<Option<(JobRun, bool)>, OrbitError> {
    if !rt.stored().task_run_is_local(task) {
        return Ok(None);
    }
    let Some(source) = get_job_run_backend(rt.stored(), run_id)? else {
        return Ok(None);
    };
    let Some(state) = read_run_state(rt.stored(), run_id)? else {
        return Ok(None);
    };
    if source.job_id != workflow::TASK_PR_PIPELINE_JOB
        || source.input.as_ref().is_some_and(is_claimed_run)
        || !state.published_through_pipeline()
    {
        return Ok(None);
    }
    let definition = source_repair_definition(rt, &source)?;
    let pr_open = authenticated_checkpoint(&definition, &state, "pr_open", "pr_open").is_ok();
    Ok(Some((source, pr_open)))
}

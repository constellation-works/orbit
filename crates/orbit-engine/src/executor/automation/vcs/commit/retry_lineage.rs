//! Bounded walk over a run's durable `retry_source_run_id` ancestry.

use orbit_common::OrbitError;
use orbit_types::workflow::JobRun;
use std::collections::BTreeSet;

use crate::context::RunLifecycle;

/// The most retry ancestors one lineage walk loads.
pub(in crate::executor::automation::vcs) const RETRY_LINEAGE_MAX_HOPS: usize = 64;

/// One step of a [`RetryLineage`] walk.
pub(in crate::executor::automation::vcs) enum LineageStep {
    /// The next ancestor: the id its descendant names and the run stored
    /// under that id.
    Ancestor(String, Box<JobRun>),
    /// The walk ended; callers stop at the first stop.
    Stop(LineageStop),
}

/// Why a [`RetryLineage`] walk ended.
pub(in crate::executor::automation::vcs) enum LineageStop {
    /// The last run names no retry source.
    Root,
    /// No run is stored under the named retry source.
    Missing(String),
    /// The ancestor `run_id` belongs to `job_id`, not the starting run's job.
    CrossJob { run_id: String, job_id: String },
    /// The named retry source was already yielded by this walk.
    Cycle,
    /// The run stored under the named id records a different run id.
    IdentityMismatch,
    /// [`RETRY_LINEAGE_MAX_HOPS`] ancestors were yielded; the last one's
    /// retry source is not inspected.
    Bound,
}

impl LineageStop {
    pub(in crate::executor::automation::vcs) fn reason(&self) -> &'static str {
        match self {
            Self::Root => "the run has no earlier attempt",
            Self::Cycle => "cyclic retry lineage",
            Self::Missing(_) => "retry ancestor is missing",
            Self::CrossJob { .. } | Self::IdentityMismatch => "retry ancestor identity differs",
            Self::Bound => "retry lineage exceeds its bound",
        }
    }
}

/// Walks retry ancestors upward from a starting run, loading one stored run
/// per step. The starting run is neither yielded nor counted as seen, so a
/// lineage that loops back to it yields it once before reporting the cycle.
pub(in crate::executor::automation::vcs) struct RetryLineage {
    next: Option<String>,
    job_id: Option<String>,
    check_identity: bool,
    seen: BTreeSet<String>,
}

impl RetryLineage {
    /// Walk ancestors that must belong to `start`'s job.
    pub(in crate::executor::automation::vcs) fn same_job(start: &JobRun) -> Self {
        Self::new(start, Some(start.job_id.clone()))
    }

    /// Walk ancestors whatever job they belong to.
    pub(in crate::executor::automation::vcs) fn any_job(start: &JobRun) -> Self {
        Self::new(start, None)
    }

    fn new(start: &JobRun, job_id: Option<String>) -> Self {
        Self {
            next: start.retry_source_run_id.clone(),
            job_id,
            check_identity: false,
            seen: BTreeSet::new(),
        }
    }

    /// Load the next ancestor, or report why the walk ended.
    pub(in crate::executor::automation::vcs) fn step<H: RunLifecycle + ?Sized>(
        &mut self,
        host: &H,
    ) -> Result<LineageStep, OrbitError> {
        if self.seen.len() == RETRY_LINEAGE_MAX_HOPS {
            return Ok(LineageStep::Stop(LineageStop::Bound));
        }
        let Some(run_id) = self.next.take() else {
            return Ok(LineageStep::Stop(LineageStop::Root));
        };
        if !self.seen.insert(run_id.clone()) {
            return Ok(LineageStep::Stop(LineageStop::Cycle));
        }
        let Some(run) = host.get_job_run(&run_id)? else {
            return Ok(LineageStep::Stop(LineageStop::Missing(run_id)));
        };
        if self.check_identity && run.run_id != run_id {
            return Ok(LineageStep::Stop(LineageStop::IdentityMismatch));
        }
        if self
            .job_id
            .as_ref()
            .is_some_and(|job_id| *job_id != run.job_id)
        {
            return Ok(LineageStep::Stop(LineageStop::CrossJob {
                run_id: run.run_id,
                job_id: run.job_id,
            }));
        }
        self.next.clone_from(&run.retry_source_run_id);
        Ok(LineageStep::Ancestor(run_id, Box::new(run)))
    }

    /// Also stop when a stored ancestor records a different run id than the
    /// one its descendant names.
    pub(in crate::executor::automation::vcs) fn checking_identity(mut self) -> Self {
        self.check_identity = true;
        self
    }
}

/// A resume has a new execution identity while successful push checkpoints
/// retain the source head. Only the host's durable, same-job retry ancestry
/// transfers repair authority; input/checkpoint claims do not supply it.
/// Direct activity calls without a stored run retain current-run authority.
pub(in crate::executor::automation::vcs) fn repair_ledger_runs<H: RunLifecycle + ?Sized>(
    host: &H,
    run_id: &str,
) -> Result<BTreeSet<String>, OrbitError> {
    let mut runs = BTreeSet::from([run_id.to_string()]);
    let Some(current) = host.get_job_run(run_id)? else {
        return Ok(runs);
    };
    if current.run_id != run_id {
        return Err(OrbitError::Execution(
            "auto_fix: execution identity differs; refusing inherited repair authority".into(),
        ));
    }
    let mut lineage = RetryLineage::same_job(&current).checking_identity();
    let refusal = loop {
        match lineage.step(host)? {
            LineageStep::Ancestor(parent_id, _) => {
                if !runs.insert(parent_id) {
                    break "cyclic retry lineage";
                }
            }
            LineageStep::Stop(LineageStop::Root) => return Ok(runs),
            LineageStep::Stop(stop) => break stop.reason(),
        }
    };
    Err(OrbitError::Execution(format!(
        "auto_fix: {refusal}; refusing inherited repair authority"
    )))
}

pub(in crate::executor::automation::vcs) fn ensure_retry_descends_from<H: RunLifecycle + ?Sized>(
    host: &H,
    operation: &str,
    ancestor_label: &str,
    task_id: &str,
    run_id: &str,
    ancestor_run_id: &str,
) -> Result<(), OrbitError> {
    let current = host.get_job_run(run_id)?.ok_or_else(|| {
        OrbitError::Execution(format!(
            "{operation}: cannot verify ownership for task '{task_id}'; active run '{run_id}' was not found"
        ))
    })?;
    let mut lineage = RetryLineage::same_job(&current);
    loop {
        match lineage.step(host)? {
            LineageStep::Ancestor(_, parent) if parent.run_id == ancestor_run_id => return Ok(()),
            LineageStep::Ancestor(..) => {}
            LineageStep::Stop(LineageStop::Root) => {
                return Err(OrbitError::Execution(format!(
                    "{operation}: run '{run_id}' is not a retry descendant of {ancestor_label} '{ancestor_run_id}' for task '{task_id}'"
                )));
            }
            LineageStep::Stop(LineageStop::Missing(parent_run_id)) => {
                return Err(OrbitError::Execution(format!(
                    "{operation}: cannot verify ownership for task '{task_id}'; retry ancestor '{parent_run_id}' was not found"
                )));
            }
            LineageStep::Stop(LineageStop::CrossJob {
                run_id: parent_run_id,
                job_id: parent_job_id,
            }) => {
                return Err(OrbitError::Execution(format!(
                    "{operation}: retry lineage for run '{run_id}' crosses from job '{}' to job '{parent_job_id}' at run '{parent_run_id}'; refusing handoff for task '{task_id}'",
                    current.job_id
                )));
            }
            LineageStep::Stop(_) => break,
        }
    }

    Err(OrbitError::Execution(format!(
        "{operation}: run '{run_id}' has no bounded retry lineage to {ancestor_label} '{ancestor_run_id}' for task '{task_id}'"
    )))
}

/// The bounded retry chain from `run_id` up to `ancestor_run_id`, both ends
/// included, or `None` when `run_id` does not descend from that ancestor
/// through same-job `retry_source_run_id` links.
pub(in crate::executor::automation::vcs) fn retry_chain_to<H: RunLifecycle + ?Sized>(
    host: &H,
    run_id: &str,
    ancestor_run_id: &str,
) -> Result<Option<Vec<String>>, OrbitError> {
    let Some(run) = host.get_job_run(run_id)? else {
        return Ok(None);
    };
    let mut lineage = RetryLineage::same_job(&run);
    let mut chain = vec![run.run_id];
    loop {
        if chain.last().is_some_and(|id| id == ancestor_run_id) {
            return Ok(Some(chain));
        }
        let LineageStep::Ancestor(_, parent) = lineage.step(host)? else {
            return Ok(None);
        };
        // The chain holds at most `RETRY_LINEAGE_MAX_HOPS` runs, `run_id`
        // included.
        if chain.len() == RETRY_LINEAGE_MAX_HOPS || chain.contains(&parent.run_id) {
            return Ok(None);
        }
        chain.push(parent.run_id);
    }
}

use orbit_config::CrewPoolEntry;
use orbit_types::task::{HostOs, TaskComplexity, TaskOsRequirement};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(super) const POOLS_KEY: &str = "auto_crew_pools";

/// The pipelines complexity-pool routing applies to: the two workspace
/// coordinators and the task-carrying delivery pipelines [ORB-12606].
///
/// Policy is captured by whichever of these is admitted without a
/// policy-bearing parent, so an ordinary `run ship` routes a crew-less task
/// exactly as a drain does. System, review and preparation jobs are absent
/// from the list and keep their own crew selection.
pub(super) const POLICY_PIPELINES: [&str; 5] = [
    orbit_types::workflow::WORKSPACE_AUTO_PIPELINE_JOB,
    orbit_types::workflow::TASK_AUTO_PIPELINE_JOB,
    orbit_types::workflow::TASK_GATE_PIPELINE_JOB,
    orbit_types::workflow::TASK_LOCAL_PIPELINE_JOB,
    orbit_types::workflow::TASK_PR_PIPELINE_JOB,
];

pub(super) const SELECTION_KEY: &str = "crew_selection";

pub(super) const COMPLEXITIES: [TaskComplexity; 4] = [
    TaskComplexity::Low,
    TaskComplexity::Medium,
    TaskComplexity::Hard,
    TaskComplexity::XHard,
];

/// Whose hosts a crew pool draw filters its members by.
#[derive(Clone, Copy)]
pub(crate) enum PoolHost<'a> {
    /// The host the draw runs on: admission, provider holds and activity
    /// fallbacks.
    Executing,
    /// Any host serving with this one whose OS the task's tags admit: the
    /// creation-time draw, which lets a task wait for a follower-only crew.
    Serving(&'a TaskOsRequirement),
    /// The OS of the executor a claim request comes from, `None` when it is
    /// outside the `os:` namespace. The owner redraws a pulled task's crew
    /// for that executor, so this host's own OS does not count.
    Executor(Option<HostOs>),
}

impl<'a> From<Option<&'a TaskOsRequirement>> for PoolHost<'a> {
    fn from(task_os: Option<&'a TaskOsRequirement>) -> Self {
        task_os.map_or(Self::Executing, Self::Serving)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CapturedCrewPool {
    /// Weighted members. A pool captured before weights existed is a plain
    /// name list, which [`CrewPoolEntry`] still deserialises at weight 1.
    pub(super) crews: Vec<CrewPoolEntry>,
    pub(super) source: String,
}

pub(crate) type CapturedCrewPools = BTreeMap<String, CapturedCrewPool>;

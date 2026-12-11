//! Refuse a source repair whose crew cannot start on this host, before any
//! reservation, repair-budget charge or task readmission.

use orbit_common::OrbitError;
use orbit_types::identity::same_crew_family;
use orbit_types::task::Task;
use orbit_types::workflow::CrewEnvUnset;
use serde_json::Value;

use super::admission::refuse;
use crate::OrbitRuntime;
use crate::unit::crew_pool;

/// The crew the repair run will draw for `task`, judged as normal backlog
/// admission judges it.
pub(super) struct TaskCrew<'a> {
    pub(super) rt: &'a OrbitRuntime,
    pub(super) task: &'a Task,
    /// The fresh admission input the repair run's crew pools come from.
    pub(super) fresh_input: &'a Value,
}

impl TaskCrew<'_> {
    /// Refuse when every drawable candidate's `[crews.<name>] env` names a
    /// source this process does not hold. Names each crew and source, never a
    /// value. Passes when some candidate can run, when no crew source is
    /// unset, or when the candidates cannot be resolved (the run's own
    /// admission then reports that).
    pub(super) fn require_ready(&self) -> Result<(), OrbitError> {
        let unready = self.unready()?;
        if unready.is_empty() {
            return Ok(());
        }
        Err(refuse(format!(
            "the repair run's crew cannot start here: {}; each source is unset or empty where \
             this request was made. Export it before retrying (clock-started runs read \
             ~/.orbit/clock.env) or select another crew for the task. Nothing was reserved, \
             charged or readmitted",
            unready
                .iter()
                .map(CrewEnvUnset::describe)
                .collect::<Vec<_>>()
                .join("; ")
        )))
    }

    fn unready(&self) -> Result<Vec<CrewEnvUnset>, OrbitError> {
        let unset = crate::app::run::unset_crew_env(self.rt);
        if unset.is_empty() {
            return Ok(Vec::new());
        }
        let pools = crew_pool::auto_crew_pools_for_input(self.rt.host(), self.fresh_input)?;
        let Ok((candidates, _, _)) =
            crew_pool::auto_task_crew_candidates(self.rt, self.task, &pools, None, None)
        else {
            return Ok(Vec::new());
        };
        let candidates: Vec<_> = candidates
            .iter()
            .filter(|candidate| candidate.weight > 0)
            .collect();
        let is_unset = |name: &str| {
            unset
                .iter()
                .any(|unset| same_crew_family(&unset.crew, name))
        };
        if candidates
            .iter()
            .any(|candidate| !is_unset(&candidate.crew.name))
        {
            return Ok(Vec::new());
        }
        Ok(unset
            .iter()
            .filter(|unset| {
                candidates
                    .iter()
                    .any(|candidate| same_crew_family(&unset.crew, &candidate.crew.name))
            })
            .cloned()
            .collect())
    }
}

//! The act council's switch: the `enabled` field of the bound workspace's
//! council routine. `orbit decision council on|off` writes it, and every
//! approval and ballot check reads it.

use orbit_automation::routines::loader::scan_routine_definitions;
use orbit_common::OrbitError;
use orbit_types::task::ACT_COUNCIL_JOB;
use orbit_types::workflow::RoutineTarget;

use super::{RoutineEnabledOutcome, Statuses, toggle};
use crate::app::task::{CouncilRoutine, TaskCouncilRoutinePort, host_council_settings};
use crate::runtime::{Base, Run};

/// Binds `task`'s [`TaskCouncilRoutinePort`].
pub(crate) struct TaskPort<'a>(pub(crate) &'a Base);

impl TaskCouncilRoutinePort for TaskPort<'_> {
    fn council_routines(&self) -> Vec<CouncilRoutine> {
        scan_routine_definitions(&self.0.shared_root())
            .parsed
            .into_iter()
            .filter(|(_, definition)| {
                let RoutineTarget::Job(job) = &definition.target;
                job == ACT_COUNCIL_JOB
            })
            .map(|(_, definition)| CouncilRoutine {
                name: definition.name,
                enabled: definition.enabled,
            })
            .collect()
    }
}

/// What `orbit decision council on|off` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CouncilSwitched {
    /// The routines the command answered for.
    pub routines: Vec<String>,
    /// Whether a definition changed.
    pub changed: bool,
}

/// Switch the bound workspace's act council. Turning it on needs a council
/// to seat (`decision.council.crews`) and exactly one routine to enable;
/// turning it off disables every council routine.
pub(super) fn switch(
    runtime: &Run,
    enabled: bool,
    statuses: Statuses,
) -> Result<CouncilSwitched, OrbitError> {
    if orbit_common::governance::authorization::agent_context_declared(runtime.base().env()) {
        return Err(OrbitError::PolicyDenied(
            "switching the act council is the operator's: it is refused from an agent envelope, \
             so no running code can seat its own approver"
                .into(),
        ));
    }
    if enabled && host_council_settings(runtime.base())?.crews.is_empty() {
        return Err(OrbitError::InvalidInput(
            "the council has no crews; list them first with `orbit config set --global \
             decision.council.crews '[\"<crew>\", \"<crew>\"]'`"
                .into(),
        ));
    }
    let routines = TaskPort(runtime.base()).council_routines();
    if routines.is_empty() {
        return Err(OrbitError::InvalidInput(
            "this workspace has no act council routine; add the shipped one with `orbit \
             workspace init`"
                .into(),
        ));
    }
    let (already, mut change): (Vec<_>, Vec<_>) = routines
        .into_iter()
        .partition(|routine| routine.enabled == enabled);
    if enabled && !already.is_empty() {
        change.clear();
    }
    if enabled && change.len() > 1 {
        let names: Vec<&str> = change.iter().map(|routine| routine.name.as_str()).collect();
        return Err(OrbitError::InvalidInput(format!(
            "this workspace has more than one act council routine ({}); enable one with `orbit \
             routine enable <name>`",
            names.join(", ")
        )));
    }
    if change.is_empty() {
        return Ok(CouncilSwitched {
            routines: already.into_iter().map(|routine| routine.name).collect(),
            changed: false,
        });
    }
    let report = statuses()?;
    let mut switched = CouncilSwitched {
        routines: Vec::new(),
        changed: false,
    };
    for routine in change {
        let RoutineEnabledOutcome { changed, .. } =
            toggle::set_enabled_in(runtime, &report, &routine.name, enabled)?;
        switched.changed |= changed;
        switched.routines.push(routine.name);
    }
    Ok(switched)
}

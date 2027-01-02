//! `orbit routine enable|disable`: flip a routine's versioned `enabled`
//! field through the selection and atomic edit the dashboard toggle uses.

use orbit_common::OrbitError;
use orbit_types::task::TaskPilotState;
use std::path::Path;

use super::status::toggle_listed_routine;
use super::{RoutineEditRefusal, RoutineEnabledOutcome, TaskPilotSwitch};
use super::{RoutineStatusReport, Statuses};
use crate::app::automation::FootprintPilots;
use crate::runtime::Run;

/// Routine names are selected host-wide, but the audit row is recorded under
/// the workspace the runtime is bound to (the `--workspace` selection, else
/// the cwd's). A routine from any other workspace is refused before any
/// write, so the file that changes and the workspace the audit row names
/// cannot differ.
pub(super) fn set_enabled(
    runtime: &Run,
    name: &str,
    enabled: bool,
    statuses: Statuses,
) -> Result<RoutineEnabledOutcome, OrbitError> {
    set_enabled_in(runtime, &statuses()?, name, enabled)
}

/// [`set_enabled`] on a status report already read.
pub(super) fn set_enabled_in(
    runtime: &Run,
    report: &RoutineStatusReport,
    name: &str,
    enabled: bool,
) -> Result<RoutineEnabledOutcome, OrbitError> {
    let shared_root = runtime.base().shared_root();
    // Observe the definition's current source, state and target, then hand them
    // back as the expectation the atomic edit re-checks against the file it
    // rewrites. An unlisted name observes nothing; the shared selection refuses it.
    let (source_workspace, target, expected_enabled) = report
        .statuses
        .iter()
        .find(|status| status.routine.definition.name == name)
        .map(|status| {
            let routine = &status.routine;
            (
                routine.source_workspace.clone(),
                routine.definition.target.as_ref_string(),
                routine.definition.enabled,
            )
        })
        .unwrap_or_default();
    let edit = toggle_enabled(
        runtime.clone(),
        report,
        name,
        Some((&source_workspace, &shared_root)),
        &target,
        expected_enabled,
        enabled,
    )?;
    let edit = edit.map_err(|refusal| match refusal {
        RoutineEditRefusal::WorkspaceMismatch {
            ref source_workspace,
            ..
        } => OrbitError::InvalidInput(format!(
            "{}: routine '{name}' belongs to workspace '{source_workspace}', not the selected \
             workspace; rerun with `--workspace {source_workspace}`",
            refusal.code()
        )),
        other => other.into(),
    })?;
    Ok(edit)
}

/// Toggle a selected routine and report any task-pilot transition.
pub(super) fn toggle_enabled(
    runtime: Run,
    report: &RoutineStatusReport,
    name: &str,
    source: Option<(&str, &Path)>,
    target: &str,
    expected_enabled: bool,
    enabled: bool,
) -> Result<Result<RoutineEnabledOutcome, RoutineEditRefusal>, OrbitError> {
    let before = FootprintPilots::load(runtime.stored()).state();
    let edit = match toggle_listed_routine(report, name, source, target, expected_enabled, enabled)?
    {
        Ok(edit) => edit,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let after = FootprintPilots::load(runtime.stored()).state();
    let pilot = match (before, after) {
        (TaskPilotState::Enabled, TaskPilotState::Off) => Some(TaskPilotSwitch::Off),
        (TaskPilotState::Off, TaskPilotState::Enabled) => Some(TaskPilotSwitch::On),
        _ => None,
    };
    Ok(Ok(RoutineEnabledOutcome {
        changed: edit.changed,
        pilot,
    }))
}

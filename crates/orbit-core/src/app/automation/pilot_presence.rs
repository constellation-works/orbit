//! Whether a task pilot prepares this workspace's tasks on this machine.
//!
//! A drain admits a task that needs a pilot assessment only after a
//! `preparation_eligible` routine owned by this machine has prepared it. With
//! no such routine enabled here, the drain starts normally and those tasks
//! wait (`task_pilot_preparation_required`) for a pilot that never comes.
//! Drain start and every local admission pass report that, naming the
//! workspace, the machine and the fix.

use std::path::{Path, PathBuf};

use super::preparation::{FootprintPilots, PreparationRoutine};
use crate::runtime::Base;
use crate::runtime::Stored;

/// How many catalog failures one warning names. The rest are counted.
const CATALOG_PROBLEMS_SHOWN: usize = 8;

/// Why no task pilot prepares tasks on this machine.
enum PilotGap {
    /// The workspace declares no task-pilot routine.
    Missing,
    /// Every task-pilot routine names another owner machine.
    OwnedElsewhere(String),
    /// The routine this machine owns is disabled.
    Disabled { name: String, path: PathBuf },
    /// The routine this machine owns is paused on this host.
    Paused(String),
}

/// The warning a local drain reports while no enabled, unpaused task-pilot
/// routine of this workspace is owned by this machine, or while the
/// preparation catalog could not be loaded.
///
/// A catalog that cannot be read or parsed is reported even when this
/// runtime carries no machine identity: the failure is what withholds the
/// pilot-off waiver. The ownership gaps are `None` without a machine
/// identity, and when a pilot here is enabled and unpaused.
pub(crate) fn task_pilot_warning(rt: &Stored, pilots: &FootprintPilots) -> Option<String> {
    if let Some(warning) = catalog_problem_warning(rt, pilots) {
        return Some(warning);
    }
    let machine_id = rt.automation_machine_identity()?;
    let gap = pilot_gap(&pilots.routines, || paused_routines(rt))?;
    Some(describe_pilot_gap(rt, machine_id, gap))
}

fn catalog_problem_warning(rt: &Stored, pilots: &FootprintPilots) -> Option<String> {
    let problems = pilots.catalog_problems();
    if problems.is_empty() {
        return None;
    }
    let mut details = problems
        .iter()
        .take(CATALOG_PROBLEMS_SHOWN)
        .map(|problem| {
            format!(
                "{}: {}",
                workspace_relative(rt.base(), &problem.path).display(),
                problem.message
            )
        })
        .collect::<Vec<_>>();
    if problems.len() > CATALOG_PROBLEMS_SHOWN {
        details.push(format!(
            "and {} more",
            problems.len() - CATALOG_PROBLEMS_SHOWN
        ));
    }
    Some(format!(
        "Preparation routines for workspace '{}' could not be loaded, so automatic admission \
         keeps the footprint and complexity guards and does not treat the task pilot as off. {}",
        rt.base().workspace_label(),
        details.join("; ")
    ))
}

/// Routine names paused on this host. An unreadable store reports none:
/// the warning is advisory and must not invent a pause.
fn paused_routines(rt: &Stored) -> Vec<String> {
    let read = || {
        let store = rt.sqlite_store()?;
        Ok::<_, orbit_common::OrbitError>(store.read()?.routine().pauses()?.into_keys().collect())
    };
    read().unwrap_or_else(|error| {
        tracing::warn!(%error, "task-pilot check read no routine pauses");
        Vec::new()
    })
}

fn describe_pilot_gap(rt: &Stored, machine_id: &str, gap: PilotGap) -> String {
    let machine = rt
        .automation_execution_location()
        .and_then(|location| location.machine_name.as_deref())
        .unwrap_or(machine_id);
    let (cause, fix) = match gap {
        PilotGap::Missing => (
            "the workspace declares no task-pilot routine".to_string(),
            "Run `orbit workspace sync` to add `.orbit/routines/task_pilot.yaml`, then set \
             `enabled: true` in it."
                .to_string(),
        ),
        PilotGap::OwnedElsewhere(name) => (
            format!("its task-pilot routine `{name}` names another owner machine"),
            format!(
                "Set `trigger.state.owner_machine` in `{name}` to `{machine_id}` and \
                 `enabled: true`."
            ),
        ),
        PilotGap::Disabled { name, path } => (
            format!("its task-pilot routine `{name}` is disabled"),
            format!(
                "Set `enabled: true` in `{}`, or turn `{name}` on under Operations › \
                 Routines.",
                workspace_relative(rt.base(), &path).display()
            ),
        ),
        PilotGap::Paused(name) => (
            format!("its task-pilot routine `{name}` is paused on this machine"),
            format!("Run `orbit routine resume {name}`."),
        ),
    };
    format!(
        "Task pilot is not enabled for workspace '{}' on machine '{machine}': {cause}, so \
         tasks that need a pilot assessment wait and are never prepared. {fix}",
        rt.base().workspace_label()
    )
}

fn workspace_relative<'a>(rt: &Base, path: &'a Path) -> &'a Path {
    path.strip_prefix(&rt.paths().repo_root).unwrap_or(path)
}

/// The gap, if any. `paused` is read only when an enabled routine is owned
/// here, so a workspace without one never opens the scheduler store.
fn pilot_gap(
    routines: &[PreparationRoutine],
    paused: impl FnOnce() -> Vec<String>,
) -> Option<PilotGap> {
    let owned = routines
        .iter()
        .filter(|routine| routine.owned_here)
        .collect::<Vec<_>>();
    let Some(first_owned) = owned.first() else {
        return Some(routines.first().map_or(PilotGap::Missing, |routine| {
            PilotGap::OwnedElsewhere(routine.name.clone())
        }));
    };
    let enabled = owned
        .iter()
        .filter(|routine| routine.enabled)
        .collect::<Vec<_>>();
    let Some(first_enabled) = enabled.first() else {
        return Some(PilotGap::Disabled {
            name: first_owned.name.clone(),
            path: first_owned.path.clone(),
        });
    };
    let paused = paused();
    if enabled.iter().all(|routine| paused.contains(&routine.name)) {
        return Some(PilotGap::Paused(first_enabled.name.clone()));
    }
    None
}

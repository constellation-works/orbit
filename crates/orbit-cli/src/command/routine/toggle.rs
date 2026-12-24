use clap::Args;
use orbit_cmd::registry_routines::routine_statuses;
use orbit_common::OrbitError;
use orbit_core::Core;
use orbit_core::app::routine::{self, Command, Outcome, RoutineEnabledOutcome, TaskPilotSwitch};
use serde_json::json;
use std::path::Path;

use crate::command::{CommandOut, Payload};

/// Printed when a disable leaves no preparation routine enabled.
const PILOT_OFF_NOTICE: &str = "Task pilot is off: a drain now admits backlog tasks with no \
     context files beside other work without file locks, and admits tasks with unassessed \
     complexity with their configured or default crew.";

/// Printed when an enable ends the off state.
const PILOT_ON_NOTICE: &str = "Task pilot is on: a drain applies the footprint and complexity \
     rules again. Backlog tasks with no context files wait for the pilot, then run alone, and \
     tasks with unassessed complexity wait for an assessment.";

#[derive(Args)]
pub struct RoutineEnableArgs {
    /// Routine name, as shown by `orbit routine list`.
    pub name: String,
}

impl RoutineEnableArgs {
    pub fn execute_without_runtime(
        self,
        env: &orbit_common::EnvSnapshot,
        global_root: &Path,
        core: Option<&Core>,
    ) -> CommandOut {
        set_enabled(env, global_root, core, self.name, true)
    }
}

#[derive(Args)]
pub struct RoutineDisableArgs {
    /// Routine name, as shown by `orbit routine list`.
    pub name: String,
}

impl RoutineDisableArgs {
    pub fn execute_without_runtime(
        self,
        env: &orbit_common::EnvSnapshot,
        global_root: &Path,
        core: Option<&Core>,
    ) -> CommandOut {
        set_enabled(env, global_root, core, self.name, false)
    }
}

/// Flip the routine's versioned `enabled` field through the routine app,
/// which holds the caller to the operator-only `routine enable`/`routine
/// disable` authorization, writes the command audit row and runs the
/// selection and atomic edit the dashboard toggle uses. The app reads the
/// host's routine status only once the caller is admitted.
fn set_enabled(
    env: &orbit_common::EnvSnapshot,
    global_root: &Path,
    core: Option<&Core>,
    name: String,
    enabled: bool,
) -> CommandOut {
    let core = core.ok_or_else(|| {
        OrbitError::Execution(
            "routine enable/disable requires a workspace runtime for authorization and audit"
                .to_string(),
        )
    })?;
    let statuses = {
        let global_root = global_root.to_path_buf();
        let env = env.clone();
        Box::new(move || routine_statuses(&env, &global_root))
    };
    let outcome = routine::exec(
        core,
        Command::SetEnabled {
            name: name.clone(),
            enabled,
            statuses,
        },
    )?;
    let Outcome::EnabledSet(RoutineEnabledOutcome { changed, pilot }) = outcome else {
        return Err(OrbitError::Execution(
            "routine enable/disable answered with another command's outcome".to_string(),
        ));
    };
    let state = if enabled { "enabled" } else { "disabled" };
    let mut text = if changed {
        format!("{state} '{name}'")
    } else {
        format!("'{name}' is already {state}")
    };
    let mut doc = json!({ "routine": name, "enabled": enabled, "changed": changed });
    if let Some(switch) = pilot {
        let (key, notice) = match switch {
            TaskPilotSwitch::Off => ("off", PILOT_OFF_NOTICE),
            TaskPilotSwitch::On => ("on", PILOT_ON_NOTICE),
        };
        doc["task_pilot"] = json!(key);
        text = format!("{text}\n{notice}");
    }
    Ok(Payload::detail(doc, text).into())
}

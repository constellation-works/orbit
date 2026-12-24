use clap::Args;
use orbit_cmd::registry_routines::routine_statuses;
use orbit_common::OrbitError;
use orbit_core::app::routine::pause_routine;
use serde_json::json;
use std::path::Path;

use crate::command::{CommandOut, Payload};

#[derive(Args)]
pub struct RoutinePauseArgs {
    /// Routine name.
    pub name: String,
}

impl RoutinePauseArgs {
    pub fn execute_without_runtime(
        self,
        env: &orbit_common::EnvSnapshot,
        global_root: &Path,
    ) -> CommandOut {
        // A pause is persisted by name, so a misspelt name would otherwise be
        // recorded and reported as success while pausing nothing.
        let report = routine_statuses(env, global_root)?;
        // A replica's owner-only routine never fires here, so a pause would
        // be recorded and reported while changing nothing.
        if let Some(owned) = report
            .owner_only
            .iter()
            .find(|owned| owned.routine.definition.name == self.name)
        {
            return Err(OrbitError::CapabilityRefused(owned.reason.clone()));
        }
        let known = report
            .statuses
            .iter()
            .any(|status| status.routine.definition.name == self.name)
            || report
                .inactive_plugin_routines()
                .any(|routine| routine.name == self.name);
        if !known {
            return Err(OrbitError::InvalidInput(format!(
                "no routine named '{}' (see `orbit routine list`)",
                self.name
            )));
        }
        let changed = pause_routine(
            orbit_core::app::routine::RoutineStore {
                env,
                opener: orbit_core::app::workspace::store_opener(),
                global_root,
            },
            &self.name,
            "human",
        )?;
        let text = if changed {
            format!(
                "paused '{}' on this host (host-local; resume with `orbit routine resume {}`)",
                self.name, self.name
            )
        } else {
            format!("'{}' is already paused on this host", self.name)
        };
        Ok(Payload::detail(
            json!({ "routine": self.name, "paused": true, "changed": changed }),
            text,
        )
        .into())
    }
}

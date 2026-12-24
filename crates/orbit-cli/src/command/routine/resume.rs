use clap::Args;
use orbit_core::app::routine::resume_routine;
use serde_json::json;
use std::path::Path;

use crate::command::{CommandOut, Payload};

#[derive(Args)]
pub struct RoutineResumeArgs {
    /// Routine name.
    pub name: String,
}

impl RoutineResumeArgs {
    pub fn execute_without_runtime(
        self,
        env: &orbit_common::EnvSnapshot,
        global_root: &Path,
    ) -> CommandOut {
        let changed = resume_routine(
            orbit_core::app::routine::RoutineStore {
                env,
                opener: orbit_core::app::workspace::store_opener(),
                global_root,
            },
            &self.name,
        )?;
        let text = if changed {
            format!("resumed '{}' on this host", self.name)
        } else {
            format!("'{}' was not paused on this host", self.name)
        };
        Ok(Payload::detail(
            json!({ "routine": self.name, "paused": false, "changed": changed }),
            text,
        )
        .into())
    }
}

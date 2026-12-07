use clap::Args;
use orbit_core::Core;
use orbit_core::app::workspace::{Command, Outcome, exec};
use serde_json::json;

use crate::command::{CommandOut, ExecuteCore, Payload};

#[derive(Args)]
pub struct WorkspaceRenameArgs {
    /// Existing workspace name, retired name, or logical id (`ws_*`)
    #[arg(value_name = "OLD", id = "workspace_selector")]
    pub workspace: String,

    /// New display name for the workspace
    #[arg(value_name = "NEW")]
    pub new_name: String,
}

impl ExecuteCore for WorkspaceRenameArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let Outcome::Renamed(result) = exec(
            core,
            Command::Rename {
                workspace: self.workspace,
                new_name: self.new_name,
            },
        )?
        else {
            unreachable!("workspace rename returned an unrelated outcome");
        };

        let text = if result.changed {
            format!(
                "workspace '{}' ({}) renamed to '{}'\nold name '{}' forwards to '{}' permanently",
                result.old_name,
                result.workspace_id,
                result.new_name,
                result.old_name,
                result.new_name
            )
        } else {
            format!(
                "workspace '{}' ({}) is already named '{}'",
                result.old_name, result.workspace_id, result.new_name
            )
        };

        let mut doc = json!({
            "id": result.workspace_id,
            "old_name": result.old_name,
            "name": result.new_name,
            "retired_names": result.retired_names,
            "changed": result.changed,
        });
        if let Some(forwarded_from) = result.forwarded_from
            && let Some(object) = doc.as_object_mut()
        {
            object.insert("forwarded_from".to_string(), json!(forwarded_from));
        }

        Ok(Payload::detail(doc, text).into())
    }
}

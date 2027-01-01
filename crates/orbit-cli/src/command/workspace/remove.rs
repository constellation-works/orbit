use clap::Args;
use orbit_cmd::workspace_removal;
use orbit_common::process::shell::quote_posix_arg_if_needed;
use orbit_core::Core;
use orbit_core::app::workspace::{Command, exec};
use orbit_types::workspace::WorkspaceCheckoutRole;
use serde_json::json;

use crate::command::{CommandOut, ExecuteCore, Payload};

#[derive(Args)]
pub struct WorkspaceRemoveArgs {
    /// Workspace name, id, or absolute checkout path
    #[arg(value_name = "WORKSPACE", id = "workspace_selector")]
    pub workspace: String,
}

impl ExecuteCore for WorkspaceRemoveArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let mut removed = None;
        exec(
            core,
            Command::Remove(&mut |global_root| {
                removed = Some(workspace_removal::remove_workspace(
                    global_root,
                    &self.workspace,
                )?);
                Ok(())
            }),
        )?;
        let Some(result) = removed else {
            unreachable!("workspace remove ran no removal");
        };
        let mut text = format!("workspace '{}' removed from registry", result.workspace);
        let leftover = result.left_task_store;
        if let Some(partition) = leftover.as_ref() {
            let name = quote_posix_arg_if_needed(&result.workspace);
            let bundles = partition.task_bundles.map_or_else(
                || "unreadable, task bundle count unknown".to_string(),
                |count| format!("{count} task bundle(s)"),
            );
            let recovery = match partition.task_bundles {
                Some(0) => {
                    "`orbit doctor --fix-orphan-task-stores --confirm` can reclaim this empty \
                     partition when it is unclaimed, even if the checkout's immediate parent \
                     is empty, missing or unreadable."
                }
                Some(_) => {
                    "If the checkout is absent beneath a populated, readable immediate parent \
                     with no checkout entry, `orbit doctor --fix-orphan-task-stores --confirm` \
                     can reclaim the partition and delete its task bundles. Restore offline \
                     volumes first. If the parent is empty, missing or unreadable, or absence \
                     cannot otherwise be confirmed, doctor preserves the partition and binding \
                     as unreachable; restore access and run doctor again."
                }
                None => {
                    "Its task bundles could not be read completely, so doctor keeps the \
                     partition and binding even when the checkout is confirmed gone. Restore \
                     access to the partition, then run `orbit doctor` again."
                }
            };
            let reregister_cmd = match (result.checkout_role, result.owner_machine_id.as_deref()) {
                (Some(WorkspaceCheckoutRole::Replica), Some(owner)) => format!(
                    "orbit workspace init --role replica --name {} --owner {}",
                    name,
                    quote_posix_arg_if_needed(owner),
                ),
                (Some(WorkspaceCheckoutRole::Replica), None) => format!(
                    "orbit workspace init --role replica --name {name} --owner <owner-machine-id>"
                ),
                (Some(WorkspaceCheckoutRole::Owner) | None, _) => {
                    format!("orbit workspace init --name {name}")
                }
            };
            text.push_str(&format!(
                "\nKept task store at {} ({}). Its task IDs stay reserved. \
                 When you no longer need the task records, you can delete the store and \
                 checkout-local Orbit files with `orbit workspace teardown {} --confirm`. \
                 First re-register the checkout with `{}`. \
                 The task-registry workspace binding is retained as checkout evidence \
                 so `orbit doctor` can classify it. {}",
                partition.path.display(),
                bundles,
                name,
                reregister_cmd,
                recovery,
            ));
        }
        Ok(Payload::detail(
            json!({
                "workspace": result.workspace,
                "id": result.id,
                "removed": true,
                "left_task_store": leftover.as_ref().map(|partition| json!({
                    "path": partition.path.display().to_string(),
                    "task_bundles": partition.task_bundles,
                })),
            }),
            text,
        )
        .into())
    }
}

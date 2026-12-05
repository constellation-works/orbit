use clap::Args;
use orbit_core::Core;
use orbit_core::app::workspace::{Command, Outcome, WorkspaceListRow, exec};
use serde_json::{Value, json};

use crate::command::{CommandOut, ExecuteCore, Payload};
use crate::output::common::table::{Column, Table};

#[derive(Args)]
pub struct WorkspaceListArgs {
    /// Include local replica checkouts, marked with their declared owner.
    #[arg(long)]
    pub all: bool,
}

impl ExecuteCore for WorkspaceListArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let command = Command::List {
            include_replicas: self.all,
        };
        let Outcome::Listed(rows) = exec(core, command)? else {
            unreachable!("workspace list returned an unrelated outcome");
        };
        let records = rows.iter().map(workspace_list_record).collect();
        Ok(Payload::list(records, workspace_list_table(&rows)).into())
    }
}

/// One record per listed workspace, carrying the same fields the text
/// columns show.
fn workspace_list_record(row: &WorkspaceListRow) -> Value {
    let workspace = &row.workspace;
    let checkout = row.checkout.as_ref();
    json!({
        "id": workspace.id,
        "name": workspace.name,
        "status": workspace.status.to_string(),
        "ship_mode": orbit_core::app::run::resolved_ship_mode(workspace).as_input_value(),
        "owner_machine_id": workspace.owner_machine_id,
        "role": row.role().map(|role| role.to_string()),
        "repo_root": checkout.map(|checkout| checkout.repo_root.to_string_lossy()),
        "orbit_dir": checkout.map(|checkout| checkout.orbit_dir.to_string_lossy()),
    })
}

fn workspace_list_table(rows: &[WorkspaceListRow]) -> Table {
    let mut table = Table::new(vec![
        Column::new("NAME"),
        Column::new("ID").fixed(),
        Column::new("STATUS").fixed(),
        Column::new("SHIP MODE").fixed(),
        Column::new("OWNER").fixed(),
        Column::new("ROLE").fixed(),
        Column::new("ROOT").path(),
        Column::new("ORBIT DIR").path(),
    ])
    .empty_message("no workspaces registered");

    let dash = || "-".to_string();
    for row in rows {
        let workspace = &row.workspace;
        let checkout = row.checkout.as_ref();
        // Owner and local role are visible in multi-host output and render as
        // "-" in the standalone case where neither is declared.
        table.add_row(vec![
            workspace.name.clone(),
            workspace.id.clone(),
            workspace.status.to_string(),
            orbit_core::app::run::resolved_ship_mode(workspace)
                .as_input_value()
                .to_string(),
            workspace.owner_machine_id.clone().unwrap_or_else(dash),
            row.role().map_or_else(dash, |role| role.to_string()),
            checkout.map_or_else(dash, |checkout| checkout.repo_root.display().to_string()),
            checkout.map_or_else(dash, |checkout| checkout.orbit_dir.display().to_string()),
        ]);
    }
    table
}

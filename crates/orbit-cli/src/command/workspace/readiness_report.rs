use clap::Args;
use orbit_common::Env;
use orbit_core::Core;
use orbit_core::app::workspace::{Command, Outcome, ReadinessState, ReplicaReadiness, exec};
use serde_json::Value;

use crate::command::{CommandOut, Payload};

/// The long help: what each row reads.
const READINESS_HELP: &str = concat!(
    "Run in a replica checkout. Each row reports the relevant readiness evidence and its state\n",
    "(pass, warn, fail or skipped), the message and, when there is one, the command that\n",
    "fixes it:\n",
    "\n",
    "  registered   the registry names this checkout a replica and its owner\n",
    "  owner-host   `orbit doctor`'s hosts row: an entry for the owner, reachable, same protocol\n",
    "  owner-probe  the owner preflight `orbit run auto --pull` runs: the owner admits this replica\n",
    "  forge        `orbit doctor`'s forge-remote row\n",
    "  providers    `orbit doctor`'s provider-auth rows: no account excluded after a login failure\n",
    "  clock        `orbit doctor`'s clock-unit row: the scheduler unit is installed and armed\n",
    "  pull         `orbit doctor`'s pull-gates, pull-protocol and pull-settlements rows\n",
    "  drain        whether a pull window is live: the row verifies the recorded worker's process\n",
    "               identity of each running pull drain. An unverifiable identity warns (`warn`), and\n",
    "               an exited worker does not count as a live window (informational: never fails).\n",
    "\n",
    "Exits 1 when a row fails. An owner checkout is refused with its role\n",
    "(`not_replica_checkout`). A fresh checkout that was never initialized on this host is\n",
    "refused before the report runs and told to run `orbit workspace init`. A checkout that\n",
    "was initialized but whose workspace registration was removed keeps its local state, so it\n",
    "reaches the report and is refused with role `unregistered`\n",
    "(`not_replica_checkout`). To register it again, use the original `--name` value (or the\n",
    "checkout directory name if it was initialized without `--name`):\n",
    "`orbit workspace init --role replica --name <original-workspace-name> --owner <owner-machine-id>`.\n",
    "\n",
    "Examples:\n",
    "  orbit workspace readiness\n",
    "  orbit workspace readiness --json",
);

#[derive(Args)]
#[command(
    about = "Report whether this replica checkout can pull work from its owner",
    after_long_help = READINESS_HELP
)]
pub struct WorkspaceReadinessArgs {}

impl WorkspaceReadinessArgs {
    pub(crate) fn execute_with_env(self, core: &Core, env: &Env) -> CommandOut {
        let Outcome::Readiness(report) = exec(
            core,
            Command::Readiness {
                env: env.clone(),
                host: orbit_cmd::doctor_host(),
            },
        )?
        else {
            unreachable!("workspace readiness returned an unrelated outcome");
        };
        let failed = report
            .rows
            .iter()
            .filter(|row| row.state == ReadinessState::Fail)
            .map(|row| row.name)
            .collect::<Vec<_>>();
        let doc = serde_json::to_value(report.as_ref()).unwrap_or(Value::Null);
        let mut payload = Payload::detail(doc, readiness_text(&report))
            .with_exit_code(i32::from(!failed.is_empty()));
        if !failed.is_empty() {
            payload = payload
                .with_audit_message(format!("replica readiness failed: {}", failed.join(", ")));
        }
        Ok(payload.into())
    }
}

fn readiness_text(report: &ReplicaReadiness) -> String {
    let width = report
        .rows
        .iter()
        .map(|row| row.name.len())
        .max()
        .unwrap_or(0);
    let mut lines = vec![format!(
        "replica readiness for {} (owner {})",
        report.workspace_id,
        report.owner_machine_id.as_deref().unwrap_or("unknown")
    )];
    for row in &report.rows {
        lines.push(format!(
            "{:<width$}  {:<7}  {}",
            row.name,
            row.state.as_str(),
            row.message
        ));
        if let Some(fix) = &row.fix {
            lines.push(format!("{:<width$}  {:<7}  fix: {fix}", "", ""));
        }
    }
    lines.join("\n")
}

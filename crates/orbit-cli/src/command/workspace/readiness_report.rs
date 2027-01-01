use clap::Args;
use orbit_common::Env;
use orbit_core::Core;
use orbit_core::app::workspace::{
    Command, Outcome, ReadinessState, ReplicaReadiness, exec, refuse_fresh_uninitialized_checkout,
};
use serde_json::Value;

use crate::command::{CommandOut, Payload};

/// The long help: what each row reads.
const READINESS_HELP: &str = "Run in a replica checkout to check owner access, providers, \
                  clock, pull gates and drain readiness. Exits 1 when a row fails. Details: \
                  installed orbit skill reference `cli-command-help-details.md`.\n\nExamples:\n  \
                   orbit workspace readiness\n  orbit workspace readiness --json";

#[derive(Args)]
#[command(
    about = "Report whether this replica checkout can pull work from its owner",
    after_long_help = READINESS_HELP
)]
pub struct WorkspaceReadinessArgs {}

impl WorkspaceReadinessArgs {
    pub(crate) fn execute_with_env(self, core: &Core, env: &Env) -> CommandOut {
        // Check before `exec` runs command-row admission, which otherwise opens
        // the absent task registry and suggests `orbit task list`.
        refuse_fresh_uninitialized_checkout(core)?;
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

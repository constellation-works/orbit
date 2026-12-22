use clap::Args;
use orbit_core::Core;
use orbit_core::app::audit::{Command, Outcome, exec};
use orbit_types::telemetry::AuditOwnerFinding;
use serde_json::json;

use crate::command::{CommandOut, ExecuteCore, Payload};

/// Settle a mutating call whose outcome Orbit did not record, or one that
/// completed while an effect it began got no receipt. Check the call's
/// effect first: `orbit audit stats` lists both, with the steps each one
/// recorded and which have no receipt. An unresolved call's one final row is
/// written as your finding; a completed call's row is marked with it. Either
/// way it is marked as not observed by Orbit. Nothing runs the call again.
#[derive(Args)]
pub struct AuditResolveArgs {
    /// Execution id of the call
    pub execution_id: String,
    /// What you found the call did
    #[arg(long, value_enum)]
    pub finding: AuditOwnerFinding,
    /// What you checked to reach the finding
    #[arg(long)]
    pub note: String,
}

impl ExecuteCore for AuditResolveArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let Outcome::Resolved {
            execution_id,
            finding,
            written,
        } = exec(
            core,
            Command::Resolve {
                execution_id: self.execution_id,
                finding: self.finding,
                note: self.note,
            },
        )?
        else {
            unreachable!("audit resolve returned an unrelated outcome");
        };
        let text = if written {
            format!("Resolved {execution_id} as {finding}")
        } else {
            format!("{execution_id} was already resolved as {finding}; nothing changed")
        };
        Ok(Payload::detail(
            json!({
                "execution_id": execution_id,
                "finding": finding,
                "written": written,
            }),
            text,
        )
        .into())
    }
}

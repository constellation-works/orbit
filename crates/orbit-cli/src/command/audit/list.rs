use clap::Args;
use orbit_core::Core;
use orbit_core::app::audit::{AuditListingColumns, AuditListingProfile, Command, Outcome, exec};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::{McpCapability, McpTransport};
use serde_json::Value;

use super::support::{
    AuditListFilters, audit_event_table, audit_event_to_json, caller_report_table,
    caller_report_to_json,
};
use crate::command::{CommandOut, ExecuteCore, Payload};
use crate::parse::parse_since;

#[derive(Args)]
pub struct AuditListArgs {
    /// Filter events since duration or timestamp (e.g. "1h", "90d", RFC3339)
    #[arg(long)]
    pub since: Option<String>,
    /// Filter by tool name; name a family action as `family:action`
    #[arg(long)]
    pub tool: Option<String>,
    /// Filter by event kind (alias for target_type)
    #[arg(long)]
    pub kind: Option<String>,
    /// Filter by status
    #[arg(long)]
    pub status: Option<AuditEventStatus>,
    /// Filter by role
    #[arg(long)]
    pub role: Option<String>,
    /// Filter by trusted stored workspace ID (not a registered name or path)
    #[arg(long = "workspace-id")]
    pub workspace_id: Option<String>,
    /// Filter by trusted caller machine ID
    #[arg(long)]
    pub caller_machine: Option<String>,
    /// Filter by trusted executing-process machine ID
    #[arg(long)]
    pub process_machine: Option<String>,
    /// Filter by MCP transport (`local` or `ssh-mcp`)
    #[arg(long)]
    pub transport: Option<McpTransport>,
    /// Filter by effective MCP capability membership
    #[arg(long)]
    pub capability: Option<McpCapability>,
    /// Filter by originating MCP session ID
    #[arg(long)]
    pub origin_session: Option<String>,
    /// Filter by unique MCP call ID
    #[arg(long)]
    pub mcp_call: Option<String>,
    /// Filter by canonical job run ID
    #[arg(long)]
    pub run: Option<String>,
    /// Filter by leased-run lease ID
    #[arg(long)]
    pub lease: Option<String>,
    /// Maximum number of events to return
    #[arg(long, default_value_t = 100, value_parser = crate::parse::positive_limit)]
    pub limit: usize,
    /// List agents' reports of calls that ran inside their runs, instead of events
    ///
    /// Orbit keeps these reports apart from the audit events it records itself.
    #[arg(
        long,
        conflicts_with_all = [
            "kind", "status", "role", "workspace_id", "caller_machine", "process_machine",
            "transport", "capability", "origin_session", "mcp_call", "run", "lease",
        ]
    )]
    pub reported: bool,
}

impl ExecuteCore for AuditListArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let since = self.since.map(|s| parse_since(&s)).transpose()?;
        if self.reported {
            let Outcome::ReportsListed(reports) = exec(
                core,
                Command::ListReports {
                    since,
                    tool: self.tool,
                    limit: self.limit,
                },
            )?
            else {
                unreachable!("audit list --reported returned an unrelated outcome");
            };
            let values: Vec<Value> = reports.iter().map(caller_report_to_json).collect();
            return Ok(Payload::list(values, caller_report_table(&reports)).into());
        }
        // Captured before the filter consumes them: a column the caller
        // filtered on stays on screen even though it now reads uniform.
        let filtered = AuditListFilters {
            status: self.status.is_some(),
            role: self.role.is_some(),
            tool: self.tool.is_some(),
        };
        let Outcome::Listed(page) = exec(
            core,
            Command::List {
                columns: Box::new(AuditListingColumns {
                    since,
                    tool_name: self.tool,
                    status: self.status,
                    role: self.role,
                    // Only the explicit flag scopes this. The audit log is one
                    // host-global table, and a row written before (or without)
                    // workspace resolution stores a NULL `workspace_id` — the
                    // global-seam denial for an unknown or unadvertised MCP tool name,
                    // and workspace setup failures. `workspace_id = ?` cannot match
                    // NULL, so defaulting the filter to the bound workspace silently
                    // drops exactly the rows an operator audits for.
                    workspace_id: self.workspace_id,
                    caller_machine_id: self.caller_machine,
                    process_machine_id: self.process_machine,
                    transport: self.transport,
                    capability: self.capability,
                    origin_session_id: self.origin_session,
                    mcp_call_id: self.mcp_call,
                    job_run_id: self.run,
                    lease_id: self.lease,
                }),
                profile: AuditListingProfile::Cli {
                    target_type: self.kind,
                    limit: self.limit,
                },
            },
        )?
        else {
            unreachable!("audit list returned an unrelated outcome");
        };
        let events = page.events;

        let values: Vec<Value> = events.iter().map(audit_event_to_json).collect();
        Ok(Payload::list(values, audit_event_table(&events, filtered)).into())
    }
}

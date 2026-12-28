use orbit_types::tool::{McpCapability, tool_family_of_operation};
use std::fmt::{Display, Formatter};

use super::caller::{CallerCapabilities, CallerProvenance, CapabilityResolution};
use super::catalog::{
    AUTO_TASK_STOP_REVIEW_OPERATION_ID, DESKTOP_TASK_COMPLETE, GovernedOperation, OperationSurface,
    PLUGIN_TOOL_MUTATING, PLUGIN_TOOL_READ_ONLY, RESIDENT_GRANT_OPERATION_ID,
    TASK_GRANT_TOOLS_OPERATION_ID, TASK_LINK_DELIVERY_OPERATION_ID,
};
use super::env::OPERATOR_OVERRIDE_ENV;

/// A refused governed operation.
///
/// Carries the structured facts a caller needs to act — what was refused, what
/// it required, what the caller actually held, and the one documented way to
/// proceed — so no surface has to reconstruct the message from a string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationDenial {
    /// The refused operation.
    pub operation: &'static GovernedOperation,
    /// What the caller held at the moment of refusal.
    pub granted: String,
    /// How those grants were derived.
    pub provenance: CallerProvenance,
    /// Which signals the refusing surface honored, and therefore which remedy
    /// the caller actually has.
    pub resolution: CapabilityResolution,
    /// Caller label an SSH-originated session forwarded, for attribution in
    /// the denial's log and audit row.
    pub remote_caller_machine_id: Option<String>,
}

impl AuthorizationDenial {
    /// The one documented way for this caller, on this surface, to proceed.
    ///
    /// The remedy is surface-specific because [`OPERATOR_OVERRIDE_ENV`] is
    /// deliberately ignored under [`CapabilityResolution::SessionOnly`],
    /// [`CapabilityResolution::DashboardSession`] and
    /// [`CapabilityResolution::RoutedPluginCallback`];
    /// advising it there would send an operator in a circle.
    ///
    /// Under [`CapabilityResolution::ProcessEnvelope`] the remedy also depends on
    /// the caller: an agent envelope outranks the override, so an agent is told
    /// the action is the operator's rather than handed a variable it cannot use.
    ///
    /// A session that arrived over SSH gets the same session-only remedy as a
    /// local one, and it is reachable: the destination honors the authority in
    /// the argv the caller's federated server composed, so serving the
    /// *calling* side with `--operator` raises it [ORB-12564].
    /// Imperative act-raise guidance (no trailing period) when an operator-only
    /// governed operation can be raised as an `orbit` or `script` act.
    ///
    /// Returns `None` for reads, decision-channel callbacks, `decision answer`,
    /// dashboard actions and operations with no active write tool, so refusals
    /// never advise a raise that `orbit.decision` action `raise` would reject.
    fn act_raise_clause(&self, act_target: Option<&str>) -> Option<String> {
        if self.operation.allowed.contains(&McpCapability::Agent)
            || self.operation.surface == OperationSurface::Dashboard
        {
            return None;
        }
        if let Some(target) = act_target {
            let tool = match tool_family_of_operation(target) {
                Some((family, action)) => {
                    format!("`{}` (`action: \"{}\"`)", family.name, action.action)
                }
                None => format!("`{target}`"),
            };
            return Some(format!(
                "Raise {tool} as an `orbit` act with `orbit.decision` (`action: \"raise\"`) for the operator to approve"
            ));
        }
        match (self.operation.surface, self.operation.id) {
            (
                OperationSurface::Tool,
                "orbit.workflow.run.observe"
                | "orbit.workflow.run.show"
                | "orbit.workflow.run.list"
                | "orbit.drain.claims"
                | "orbit.decision.submit"
                | "orbit.decision.digest"
                | "orbit.script.revoke"
                | "orbit.task.delete"
                | "orbit.auto_task.delete"
                | "orbit.auto_task.reset"
                | "orbit.automation.clear_stall"
                | "orbit.experiment.delete"
                | "orbit.task.locks.release"
                | "orbit.task.locks.reserve"
                | "orbit.workspace.claim.release",
            ) => None,
            (OperationSurface::Tool, "orbit.script.grant")
            | (OperationSurface::CliCommand, "script grant") => Some(
                "Raise a `script` act with `orbit.decision` (`action: \"raise\"`) so the \
                 operator can approve \"Grant and run\""
                    .to_string(),
            ),
            (OperationSurface::Tool, "orbit.task.reject") => Some(
                "Raise `orbit.task.update` (with `status: \"rejected\"`) as an `orbit` act with \
                 `orbit.decision` (`action: \"raise\"`) for the operator to approve"
                    .to_string(),
            ),
            (OperationSurface::Tool, id) if id == DESKTOP_TASK_COMPLETE.id => Some(
                "Raise `orbit.task.update` (with `status: \"done\"`) as an `orbit` act with \
                 `orbit.decision` (`action: \"raise\"`) for the operator to approve"
                    .to_string(),
            ),
            (OperationSurface::Tool, id) if id == TASK_GRANT_TOOLS_OPERATION_ID => Some(
                "Raise the refused write (`orbit.task.update`, `orbit.task.add`, or \
                 `orbit.auto_task`) as an `orbit` act with `orbit.decision` (`action: \"raise\"`) \
                 for the operator to approve"
                    .to_string(),
            ),
            (OperationSurface::Tool, id) if id == TASK_LINK_DELIVERY_OPERATION_ID => Some(
                "Raise the refused `orbit.task.update` as an `orbit` act with `orbit.decision` \
                 (`action: \"raise\"`) for the operator to approve"
                    .to_string(),
            ),
            (OperationSurface::Tool, id) if id == AUTO_TASK_STOP_REVIEW_OPERATION_ID => Some(
                "Raise `orbit.auto_task` (`action: \"update\"`) as an `orbit` act with \
                 `orbit.decision` (`action: \"raise\"`) for the operator to approve"
                    .to_string(),
            ),
            (OperationSurface::Tool, id) if id == PLUGIN_TOOL_MUTATING.id => Some(
                "Raise the refused plugin tool as an `orbit` act with `orbit.decision` \
                 (`action: \"raise\"`) for the operator to approve"
                    .to_string(),
            ),
            (OperationSurface::CliCommand, "routine enable" | "routine disable") => Some(
                "Raise `orbit.routine.control` as an `orbit` act with `orbit.decision` \
                 (`action: \"raise\"`) for the operator to approve"
                    .to_string(),
            ),
            (OperationSurface::CliCommand, _) => None,
            (OperationSurface::Tool, id) => {
                let tool = match tool_family_of_operation(id) {
                    Some((family, action)) => {
                        format!("`{}` (`action: \"{}\"`)", family.name, action.action)
                    }
                    None => format!("`{id}`"),
                };
                Some(format!(
                    "Raise {tool} as an `orbit` act with `orbit.decision` (`action: \"raise\"`) \
                     for the operator to approve"
                ))
            }
            (OperationSurface::Dashboard, _) => None,
        }
    }

    fn remedy(&self, act_target: Option<&str>) -> String {
        if self.operation.id == PLUGIN_TOOL_READ_ONLY.id {
            return "This read-only tool needs a named caller. Use the local CLI or an MCP session granted the agent capability.".to_string();
        }
        if self.operation.id == RESIDENT_GRANT_OPERATION_ID {
            // The operator override would apply a widening at once as the
            // operator. Point at the safe path: a quoted request the human
            // answers. The request path never needs the override.
            return "To ask the human for a wider authority, run `orbit resident grant <task id> \
                    --add <right> --quote \"<the human's words>\"` from the CLI or an MCP session \
                    that names its agent: Orbit raises a `resident_authority` request and changes \
                    no authority until the human answers it with `orbit decision answer`."
                .to_string();
        }
        match self.resolution {
            CapabilityResolution::ProcessEnvelope
                if self.provenance == CallerProvenance::AgentEnvelope =>
            {
                if let Some(raise) = self.act_raise_clause(act_target) {
                    format!(
                        "This process declares an agent or a managed run, so it holds agent \
                         authority only and {OPERATOR_OVERRIDE_ENV} is deliberately ignored. \
                         {raise}."
                    )
                } else {
                    format!(
                        "This process declares an agent or a managed run, so it holds agent \
                         authority only and {OPERATOR_OVERRIDE_ENV} is deliberately ignored. \
                         Operator actions belong to a person: leave it to the operator, who runs \
                         it from their own shell."
                    )
                }
            }
            CapabilityResolution::ProcessEnvelope => format!(
                "If this is a deliberate operator action, re-run it with {OPERATOR_OVERRIDE_ENV}=1 \
                 set — the override is recorded in the audit trail."
            ),
            CapabilityResolution::SessionOnly => {
                if let Some(raise) = self.act_raise_clause(act_target) {
                    format!(
                        "This MCP session's capabilities come from the server process it was \
                         served by, and {OPERATOR_OVERRIDE_ENV} in that process's environment is \
                         deliberately ignored. {raise}, or serve an operator session with \
                         `orbit mcp serve --operator`."
                    )
                } else {
                    format!(
                        "This MCP session's capabilities come from the server process it was \
                         served by, and {OPERATOR_OVERRIDE_ENV} in that process's environment is \
                         deliberately ignored. To perform this as an operator, serve the session \
                         from a server started as `orbit mcp serve --operator` — including a \
                         federated or remote-proxy server on the calling machine, whose \
                         `--operator` propagates into the argv every SSH destination is started \
                         with — or run the operation from the CLI."
                    )
                }
            }
            CapabilityResolution::DashboardSession => format!(
                "This dashboard's capabilities come from how its server was started; the \
                 server's terminal and {OPERATOR_OVERRIDE_ENV} in its environment are \
                 deliberately ignored. To perform this as an operator, restart it with \
                 `orbit web serve --operator` (or `orbit web connect`, which does that by \
                 default) and reload the page, or run the operation from the CLI."
            ),
            CapabilityResolution::RoutedPluginCallback => format!(
                "A plugin backend made this call and its host decided it as the backend's: \
                 the terminal, agent envelope and {OPERATOR_OVERRIDE_ENV} of the process that \
                 started the backend are deliberately ignored. Operator actions belong to a \
                 person: leave it to the operator, who runs it from their own shell."
            ),
        }
    }
}

impl AuthorizationDenial {
    /// Render a denial with an optional callable act target for a delegated operation.
    pub fn display_with_act_target(&self, act_target: Option<&str>) -> String {
        format!(
            "operation '{operation}' requires the `{required}` capability ({rationale}); \
             this caller was resolved as `{provenance}` holding [{granted}]. {remedy}",
            operation = self.operation.id,
            required = self.operation.allowed_label(),
            rationale = self.operation.rationale,
            provenance = self.provenance,
            granted = self.granted,
            remedy = self.remedy(act_target),
        )
    }
}

impl Display for AuthorizationDenial {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.display_with_act_target(None))
    }
}

/// Decide whether `caller` may perform `operation`.
///
/// This is the single decision function. Both chokepoints — the tool path in
/// `orbit-core` and the CLI command path in `orbit-cli` — call it and neither
/// reimplements any part of the rule.
pub fn authorize(
    operation: &'static GovernedOperation,
    caller: &CallerCapabilities,
) -> Result<(), AuthorizationDenial> {
    if operation.satisfied_by(&caller.grants) {
        return Ok(());
    }
    Err(AuthorizationDenial {
        operation,
        granted: caller.grants_label(),
        provenance: caller.provenance,
        resolution: caller.resolution,
        remote_caller_machine_id: caller.remote_caller_machine_id.clone(),
    })
}

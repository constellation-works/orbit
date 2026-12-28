//! Claim-gated remote command execution [ADR-0351, ORB-10711].
//!
//! The one operation the owned tunnel (§5.3 of `docs/design/mcp-bridge/2_design.md`)
//! adds beyond the existing read/write tool surface: an explicit argv plus an
//! explicit working directory, never a shell string, so quoting and
//! operator-precedence bugs are impossible by construction. It requires operator
//! capability (enforced at the MCP policy layer and, uniformly across every
//! entry point, at the governed-operation chokepoint in
//! `orbit_common::governance::authorization`) and the workspace claim (enforced in
//! `Stored::execute_remote_command`, the same chokepoint `orbit.workflow.ship`
//! uses). `working_directory` is confined to the selected workspace for `cwd`: it must be absolute and inside the selected workspace's
//! checkout or a linked worktree under `.orbit/state/worktrees/`.
//!
//! The self-dispatch guard below mirrors `orbit.workflow.ship`/`run.resume`: a
//! managed run's leaf agent must not reach a general command surface, which
//! would let it bypass every tool-specific policy by invoking the CLI directly.

use orbit_common::OrbitError;
use orbit_types::tool::{ToolParam, ToolSchema};
use serde_json::Value;

use crate::{OrbitBuiltinAction, Tool, ToolContext};

pub struct OrbitCommandExecTool;

impl Tool for OrbitCommandExecTool {
    fn schema(&self) -> ToolSchema {
        let parameters = vec![
            ToolParam {
                name: "argv".to_string(),
                description: "Command argv array (no shell).".to_string(),
                param_type: "string_list".to_string(),
                required: true,
                enum_values: Vec::new(),
            },
            ToolParam {
                name: "working_directory".to_string(),
                description: "Absolute cwd inside workspace or worktree.".to_string(),
                param_type: "string".to_string(),
                required: true,
                enum_values: Vec::new(),
            },
            ToolParam {
                name: "timeout_ms".to_string(),
                description: "Deadline ms (default 120000, max 600000).".to_string(),
                param_type: "u64".to_string(),
                required: false,
                enum_values: Vec::new(),
            },
            ToolParam {
                name: "claim_token".to_string(),
                description: "Claim token if another operator holds one.".to_string(),
                param_type: "string".to_string(),
                required: false,
                enum_values: Vec::new(),
            },
        ];
        ToolSchema {
            name: "orbit.command.exec".to_string(),
            description:
                "Execute a command as an explicit argv array in an explicit working directory \
                 within a deadline. Authority and environment: the orbit skill's \
                 tool-surface-capability-operations.md reference, row `Host commands`."
                    .to_string(),
            parameters,
            builtin: true,
            additional_properties: None,
        }
    }

    fn execute(&self, ctx: &ToolContext, input: Value) -> Result<Value, OrbitError> {
        // Covers a call made inside a run. An approved act is called outside
        // one, by its approver's session: this call is not on the council's
        // list, so that approver is the operator.
        if ctx.is_managed_run() {
            return Err(OrbitError::CapabilityDenied(
                "managed runs cannot execute remote commands; a leaf agent invoking the CLI \
                 from inside a run would bypass the self-dispatch guard"
                    .to_string(),
            ));
        }
        super::execute_host_action(ctx, input, OrbitBuiltinAction::CommandExec)
    }
}

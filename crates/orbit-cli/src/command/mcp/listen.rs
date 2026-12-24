//! `orbit mcp listen` — serve the same MCP host over a TCP socket.

use clap::Args;
use orbit_common::EnvSnapshot;
use orbit_mcp::{DEFAULT_MCP_LISTEN_PORT, ListenerExposure};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use crate::command::{CommandOut, CommandOutput};
use crate::entry::resolved::Resolved;

/// Bind address used when the operator names none.
const DEFAULT_LISTEN_ADDR: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_MCP_LISTEN_PORT);

/// The long-form command help lives on the `McpSubcommand::Listen` variant,
/// which is where clap reads a subcommand's own description from.
#[derive(Args)]
#[command(about = "Serve the Orbit tool registry over Model Context Protocol on a TCP socket")]
pub struct ListenArgs {
    /// Address to bind, as `IP:PORT`
    #[arg(value_name = "ADDR", default_value_t = DEFAULT_LISTEN_ADDR)]
    pub addr: SocketAddr,
    /// Allow a bind address other hosts can reach
    #[arg(long)]
    pub allow_non_loopback: bool,
    /// Serve only one role's toolsets: operator, manager, resident, agent or reader
    #[arg(long, value_name = "ROLE")]
    pub role: Option<String>,
    /// Also advertise these toolsets, beside the role's or default surface
    #[arg(long, value_name = "TOOLSETS")]
    pub toolset: Option<String>,
}

impl ListenArgs {
    pub fn execute_without_runtime(
        self,
        workspace_selector: Option<&str>,
        env: &EnvSnapshot,
        resolved: &Resolved,
    ) -> CommandOut {
        let global_root = resolved.generation_root()?.to_path_buf();
        let toolsets = super::command::resolve_mcp_toolsets(
            &global_root,
            self.role.as_deref(),
            self.toolset.as_deref(),
            env,
        )?;
        super::server::serve_mcp_listener(
            global_root,
            self.addr,
            self.exposure(),
            workspace_selector.map(ToOwned::to_owned),
            toolsets,
            resolved.worker_binding_in_generation_root(env)?.cloned(),
            env,
        )?;
        Ok(CommandOutput::Silent)
    }

    fn exposure(&self) -> ListenerExposure {
        if self.allow_non_loopback {
            ListenerExposure::AnyInterface
        } else {
            ListenerExposure::LoopbackOnly
        }
    }
}

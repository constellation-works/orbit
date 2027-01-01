use clap::Args;

use crate::command::workspace::role::CliCheckoutRole;

#[derive(Args)]
pub struct WorkspaceInitArgs {
    /// Workspace name (defaults to directory name)
    #[arg(long)]
    pub name: Option<String>,
    /// Base branch (default: the checked-out branch, or main)
    // Kept optional so re-initializing an existing workspace can distinguish
    // an omitted value from an explicit request to reset it to `main`.
    #[arg(long)]
    pub base_branch: Option<String>,
    /// Ship-pipeline mode for this workspace: `pr` or `local` (default: `pr`)
    #[arg(long, value_name = "MODE")]
    pub ship_mode: Option<String>,
    /// Local checkout role (default: local owner)
    #[arg(long, value_enum)]
    pub role: Option<CliCheckoutRole>,
    /// Owner machine_id; required with `--role replica`, refused otherwise
    #[arg(long)]
    pub owner: Option<String>,
    /// Seed the local task-id allocator so the next task id is N
    #[arg(long, value_name = "N")]
    pub task_id_start: Option<u32>,
    /// Set up MCP client integrations for auto-detected providers
    #[arg(long)]
    pub mcp: bool,
    /// Add or refresh Orbit's rules block in CLAUDE.md and AGENTS.md
    #[arg(long)]
    pub inject_agent_rules: bool,
    /// Install the headless browser kit without asking, if there is a web UI
    #[arg(long)]
    pub install_browser_kit: bool,
    /// Skip interactive prompts and never wait on stdin
    #[arg(long)]
    pub non_interactive: bool,
    /// Reconcile an already registered workspace after validating its binding
    #[arg(long)]
    pub force: bool,
    /// Apply a workspace preset file (TOML) shipped by a distribution
    #[arg(long, value_name = "FILE")]
    pub preset: Option<std::path::PathBuf>,
}

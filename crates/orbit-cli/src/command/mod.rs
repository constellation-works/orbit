//! Top-level CLI subcommand argument definitions and dispatch handlers; imports `output`, `parse`, `plugin_cli`, and workspace domain/composition crates.

pub mod act;
pub mod agents;
pub mod attention;
pub mod audit;
pub mod auto_task;
pub mod automation;
pub mod browser_kit;
pub mod clock;
pub mod codebase;
pub mod completion;
pub mod config;
pub(crate) mod confirmation;
pub mod consensus_policy;
pub mod decision;
pub mod doctor;
pub mod experiment;
pub mod friction;
pub mod gc;
pub mod host;
pub(crate) mod host_route;
pub mod init;
pub mod inventory;
pub mod job;
pub mod locks;
pub mod log;
pub mod mcp;
pub mod migrate;
pub mod notice;
pub mod operation;
pub mod plugin;
pub mod resident;
pub mod routine;
pub mod run;
pub mod script;
pub mod search;
pub mod skill;
pub mod sweep;
pub mod task;
pub mod tool;
pub mod update;
pub mod web;
pub mod workspace;

use clap::{Parser, Subcommand};
use orbit_common::OrbitError;
use orbit_core::Core;
use std::path::PathBuf;

pub(crate) use confirmation::require_confirmation;
pub use operation::args as operation_args;
// Re-exported so a command file imports its return type from the module that
// defines the trait, rather than reaching into `output` for half of it.
pub use crate::output::common::payload::{Block, CommandOutput, Payload};

/// What every command body returns: the records it produced, or
/// [`CommandOutput::Silent`] when its effect was its output.
///
/// A command never writes a record to stdout and never inspects the sink;
/// `output::common::render` projects this into the resolved mode
/// (`docs/design/terminal-interface/specs/output-modes.md` §3, ADR-0306).
pub type CommandOut = Result<CommandOutput, OrbitError>;

/// A command body that runs through an app's one `exec`
/// (`orbit_core::app::<subject>::exec`). It is handed the opaque [`Core`]
/// instead of the runtime, and `exec` authorizes and audits the command, so
/// the entry's own authorization and audit guard leave it alone.
pub trait ExecuteCore {
    fn execute(self, core: &Core) -> CommandOut;
}

// Grouped `--help` sections come from the row tables in `help.rs`, attached in `entry/discover.rs`.
#[derive(Parser)]
#[command(name = "orbit")]
#[command(about = "Orbit CLI", version)]
#[command(disable_help_subcommand = true)]
pub struct Cli {
    /// Orbit data directory to use (overrides every other source)
    #[arg(long, global = true)]
    pub root: Option<PathBuf>,

    /// Active workspace to use: registered name, `ws_*` ID or checkout path.
    #[arg(long, global = true, value_name = "SELECTOR")]
    pub workspace: Option<String>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    // ── Setup ──
    Completions(completion::CompletionCommand),
    Init(init::InitCommand),
    Workspace(workspace::WorkspaceCommand),
    Config(config::ConfigCommand),
    Host(host::HostCommand),
    Plugin(plugin::PluginCommand),
    Migrate(migrate::MigrateCommand),
    Update(update::UpdateCommand),

    // ── Work ──
    Task(Box<task::TaskCommand>),
    Friction(friction::FrictionCommand),
    Search(search::SearchCommand),

    // ── Operate ──
    Run(run::RunCommand),
    Job(job::JobCommand),
    Script(script::ScriptCommand),
    Notice(notice::NoticeCommand),
    Tool(tool::ToolCommand),
    Gc(gc::GcCommand),

    // ── Observe ──
    Attention(attention::AttentionCommand),
    Audit(audit::AuditCommand),
    Log(log::LogCommand),
    Doctor(doctor::DoctorCommand),
    Ps(inventory::PsCommand),

    // ── Analytics ──
    Agents(agents::AgentsCommand),
    Codebase(codebase::CodebaseCommand),

    // ── Scheduler ──
    Clock(clock::ClockCommand),
    Routine(routine::RoutineCommand),
    #[command(name = "auto-task")]
    AutoTask(auto_task::AutoTaskCommand),
    Automation(automation::AutomationCommand),

    // ── Services ──
    Mcp(mcp::McpCommand),
    Web(web::WebCommand),

    // ── Advanced ──
    Act(act::ActCommand),
    Consensus(consensus_policy::ConsensusCommand),
    Decision(decision::DecisionCommand),
    Experiment(experiment::ExperimentCommand),
    Resident(resident::ResidentCommand),

    // ── plugin-derived command groups ──
    //
    // Not a clap-visible variant: `orbit <ns> <verb>` is built at startup
    // from the installed manifests (`crate::plugin_cli`), parsed against the
    // augmented tree in `main`, and handed here already reduced to the tool
    // call it performs. `#[command(skip)]` keeps the derive from inventing a
    // literal `orbit plugin-group` subcommand for it.
    #[command(skip)]
    PluginGroup(Box<crate::plugin_cli::PluginGroupInvocation>),

    // ── hidden compatibility commands ──
    #[command(hide = true)]
    Skill(skill::SkillCommand),
    // Compatibility spelling of `orbit clock tick`.
    #[command(hide = true)]
    Sweep(sweep::SweepCommand),
}

#[cfg(test)]
mod tests {
    mod plugin {
        use clap::CommandFactory;
        use orbit_types::plugin::RESERVED_CLI_COMMANDS;

        #[test]
        fn reserved_names_cover_cli_commands_and_aliases() {
            let cli = crate::command::Cli::command();
            for command in cli.get_subcommands() {
                for name in std::iter::once(command.get_name()).chain(command.get_all_aliases()) {
                    assert!(
                        RESERVED_CLI_COMMANDS.contains(&name),
                        "CLI command or alias {name:?} must be reserved for plugin validation"
                    );
                }
            }
        }
    }
}

use clap::{Args, Subcommand};
use orbit_core::Core;

use super::init::WorkspaceInitArgs;
use super::list::WorkspaceListArgs;
use super::publication::WorkspacePublicationCommand;
use super::readiness_report::WorkspaceReadinessArgs;
use super::rebind::WorkspaceRebindArgs;
use super::remove::WorkspaceRemoveArgs;
use super::rename::WorkspaceRenameArgs;
use super::role::WorkspaceRoleArgs;
use super::ship_mode::WorkspaceShipModeArgs;
use super::show::WorkspaceShowArgs;
use super::source_remote::WorkspaceSourceRemoteCommand;
use super::sync::WorkspaceSyncArgs;
use super::teardown::WorkspaceTeardownArgs;
use crate::command::{CommandOut, ExecuteCore};

#[derive(Args)]
#[command(about = "Initialize and manage workspaces")]
pub struct WorkspaceCommand {
    #[command(subcommand)]
    pub command: WorkspaceSubcommand,
}

impl ExecuteCore for WorkspaceCommand {
    fn execute(self, core: &Core) -> CommandOut {
        match self.command {
            WorkspaceSubcommand::Init(_) => {
                // Init is handled without runtime in main.rs
                unreachable!("workspace init should be handled before runtime initialization")
            }
            WorkspaceSubcommand::Sync(_) => {
                unreachable!("workspace sync should be handled before runtime initialization")
            }
            WorkspaceSubcommand::Rebind(_) => Err(orbit_common::OrbitError::Execution(
                "workspace rebind requires runtime-free dispatch".into(),
            )),
            WorkspaceSubcommand::List(args) => args.execute(core),
            WorkspaceSubcommand::Show(args) => args.execute(core),
            WorkspaceSubcommand::Readiness(_) => Err(orbit_common::OrbitError::Execution(
                "workspace readiness requires dispatch with the caller's environment".into(),
            )),
            WorkspaceSubcommand::SourceRemote(command) => command.execute(core),
            WorkspaceSubcommand::ShipMode(args) => args.execute(core),
            WorkspaceSubcommand::Role(args) => args.execute(core),
            WorkspaceSubcommand::Publication(command) => command.execute(core),
            WorkspaceSubcommand::Remove(args) => args.execute(core),
            WorkspaceSubcommand::Rename(args) => args.execute(core),
            WorkspaceSubcommand::Teardown(args) => args.execute(core),
        }
    }
}

#[derive(Subcommand)]
pub enum WorkspaceSubcommand {
    /// Initialize a new workspace in the current directory
    Init(WorkspaceInitArgs),
    /// Converge managed artifacts on the defaults shipped by this Orbit binary
    Sync(WorkspaceSyncArgs),
    /// Rebind this host to a checkout directory the operator already moved
    Rebind(WorkspaceRebindArgs),
    /// List all registered workspaces
    List(WorkspaceListArgs),
    /// Show the current workspace
    Show(WorkspaceShowArgs),
    /// Report whether this replica checkout can pull work from its owner
    Readiness(WorkspaceReadinessArgs),
    /// Inspect or explicitly rebind the source Git remote
    SourceRemote(WorkspaceSourceRemoteCommand),
    /// Show or rebind how this workspace delivers shipped tasks (pr or local)
    ShipMode(WorkspaceShipModeArgs),
    /// Validate or reassert this checkout's declared local role
    Role(WorkspaceRoleArgs),
    /// Manage the owner-local task-publication repository binding
    Publication(WorkspacePublicationCommand),
    /// Remove a workspace from the registry (does not delete .orbit)
    Remove(WorkspaceRemoveArgs),
    /// Rename a workspace while keeping its stable id fixed and forwarding the old name
    Rename(WorkspaceRenameArgs),
    /// Remove all Orbit artifacts from a named workspace
    Teardown(WorkspaceTeardownArgs),
}

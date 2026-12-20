use clap::{Args, Subcommand};
use orbit_core::Core;

use super::link::SkillLinkArgs;
use super::unlink::SkillUnlinkArgs;
use crate::command::{CommandOut, ExecuteCore};

#[derive(Args)]
#[command(about = "Manage core agent skill symlinks")]
pub struct SkillCommand {
    #[command(subcommand)]
    pub command: SkillSubcommand,
}

impl ExecuteCore for SkillCommand {
    fn execute(self, core: &Core) -> CommandOut {
        self.command.execute(core)
    }
}

#[derive(Subcommand)]
pub enum SkillSubcommand {
    /// Re-create skill symlinks in ~/.agents/skills/ and ~/.claude/skills/
    Link(SkillLinkArgs),
    /// Remove skill symlinks from ~/.agents/skills/ and ~/.claude/skills/
    Unlink(SkillUnlinkArgs),
}

impl ExecuteCore for SkillSubcommand {
    fn execute(self, core: &Core) -> CommandOut {
        match self {
            SkillSubcommand::Link(args) => args.execute(core),
            SkillSubcommand::Unlink(args) => args.execute(core),
        }
    }
}

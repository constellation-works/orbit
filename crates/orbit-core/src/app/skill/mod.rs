//! The skill app: shared skill catalog, materialization, dangling-link
//! diagnostics and core discovery-link management (`orbit skill link`/`unlink`).
//!
//! Tier: leaf. Names: none.

mod catalog;
mod discovery_link;
mod doctor;
mod materialize;

use super::exec::{self, App, Operation};
use crate::Core;

pub(crate) use catalog::{DEFAULT_SKILL_FILES, default_skill_ids};
pub(crate) use discovery_link::ensure_skill_links;
pub use discovery_link::{LinkResult, UnlinkResult};
pub(crate) use doctor::{dangling_client_skill_links, skill_link_remediation, skill_link_roots};
pub(crate) use materialize::{
    inject_skill_template_tokens, is_default_skill_tree_for_root, seed_default_skills,
};

/// One skill command.
pub enum Command {
    /// Re-create core skill symlinks beside the host global root.
    Link,
    /// Remove core skill symlinks beside the host global root.
    Unlink,
}

/// What a skill command produced, before the caller renders it.
pub enum Outcome {
    /// Skill symlink creation report.
    Linked(LinkResult),
    /// Skill symlink removal report.
    Unlinked(UnlinkResult),
}

struct SkillApp;

impl App for SkillApp {
    type Command = Command;

    type Outcome = Outcome;

    type Error = crate::Error;

    fn operation(command: &Self::Command) -> Operation {
        let subcommand = match command {
            Command::Link => "link",
            Command::Unlink => "unlink",
        };
        Operation::command("skill", subcommand).target(Some("skill"), None)
    }

    fn run(core: &Core, command: Self::Command) -> Result<Outcome, crate::Error> {
        Ok(match command {
            Command::Link => {
                Outcome::Linked(discovery_link::link_skills(&core.base().global_root())?)
            }
            Command::Unlink => {
                Outcome::Unlinked(discovery_link::unlink_skills(&core.base().global_root())?)
            }
        })
    }
}

/// Authorize, audit and run one skill command.
pub fn exec(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
    exec::run::<SkillApp>(core, command)
}

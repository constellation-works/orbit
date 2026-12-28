use clap::Args;
use orbit_core::Core;

use super::tail;
use crate::command::{CommandOut, ExecuteCore};

#[derive(Args)]
#[command(
    about = "Print and follow the unified Orbit log feed (`~/.orbit/state/logs/orbit.jsonl`)"
)]
pub struct LogCommand {
    #[command(flatten)]
    pub tail: tail::TailArgs,
}

impl ExecuteCore for LogCommand {
    fn execute(self, core: &Core) -> CommandOut {
        self.tail.execute(core)
    }
}

use clap::Args;
use orbit_common::Env;
use orbit_core::app::inventory::{self, ProcessRequest};
use std::path::Path;

use crate::command::CommandOut;
use crate::output::inventory::payload;

// `orbit ps` — list the live Orbit processes.
//
// Dispatched without a runtime and without joining an authority: it works
// outside a workspace, still answers while an update is pending, and so has no
// record of its own to list. Clap renders `///` on a command or argument as
// user-facing help, so that rationale stays in `//`.
#[derive(Args)]
#[command(
    about = "List the live Orbit processes",
    long_about = "List the live Orbit processes on this machine, and mark the ones running another \
        executable image than this one.\n\n\
        Reads the same authorities `orbit update` locks: the one this invocation uses, the \
        host-global one and the one of the current directory's workspace. A process is live while \
        it holds its registration. Nothing is removed, changed or stopped.\n\n\
        By default only the processes that stay up are listed: `mcp serve`, `mcp listen`, \
        `dashboard` and `drain`. --all adds one-shot commands and scheduler ticks. IMAGE is `same` \
        when a process runs this executable, `other` when it runs another one, such as before an \
        update takes effect.\n\n\
        Every field except the lock is what the process wrote about itself. A process that cannot \
        write under its authority, such as a sandboxed one, is not listed. A partial list is never \
        presented as the whole: when something could not be read, or when this command runs inside \
        an Orbit-managed activity, where pids are not host pids, the result says it is incomplete \
        and why (`complete` and `reasons` with --json)."
)]
pub struct PsCommand {
    /// Also list one-shot commands and clock ticks
    #[arg(long)]
    pub all: bool,
}

impl PsCommand {
    /// Read the participants of every admission authority and render them.
    pub fn execute_without_runtime(self, root_override: Option<&Path>, env: &Env) -> CommandOut {
        let workspace = orbit_cmd::update::workspace_for_preflight(root_override, env);
        let (workspace_root, workspace_unresolved) = match &workspace {
            Ok(workspace) => (
                workspace.as_ref().map(|workspace| workspace.root.as_path()),
                None,
            ),
            Err(error) => (None, Some(error.to_string())),
        };
        let (roots, errors) = orbit_core::app::update::observed_admission_authorities(
            env,
            root_override,
            workspace_root,
        );
        let mut list = inventory::list(
            env,
            ProcessRequest {
                roots: &roots,
                workspace_unresolved: workspace_unresolved.as_deref(),
                all: self.all,
            },
        );
        list.reasons.extend(errors);
        list.complete = list.reasons.is_empty();
        Ok(payload(&list)?.into())
    }
}

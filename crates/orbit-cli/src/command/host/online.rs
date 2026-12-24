use orbit_core::app::host::Command;
use std::path::Path;

use super::support::run;
use super::target::HostShowArgs;
use crate::command::CommandOut;

pub(super) fn execute(
    env: &orbit_common::EnvSnapshot,
    args: HostShowArgs,
    global_root: &Path,
) -> CommandOut {
    run(
        env,
        Command::SetOffline {
            global_root: global_root.to_path_buf(),
            host: args.host,
            offline: None,
        },
    )
}

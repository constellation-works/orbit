use orbit_core::app::host::{Command, HostDetail};
use std::fmt::Write as _;
use std::path::Path;

use super::support::{host_block, run, to_json};
use super::target::HostShowArgs;
use crate::command::{CommandOut, Payload};

pub(super) fn execute(
    env: &orbit_common::EnvSnapshot,
    args: HostShowArgs,
    global_root: &Path,
) -> CommandOut {
    run(
        env,
        Command::Show {
            global_root: global_root.to_path_buf(),
            host: args.host,
        },
    )
}

pub(super) fn show_payload(detail: HostDetail) -> CommandOut {
    let mut text = host_block(&detail.host);
    if let Some(dependents) = &detail.dependents {
        let lines = dependents.describe();
        if lines.is_empty() {
            text.push_str("  depended on by: nothing on this machine\n");
        } else {
            text.push_str("  depended on by:\n");
            for line in lines {
                let _ = writeln!(text, "    {line}");
            }
        }
    }
    Ok(Payload::detail(to_json(&detail)?, text).into())
}

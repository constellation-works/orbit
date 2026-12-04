//! Native manager command construction.

use crate::manager::{ClockPlatform, ManagerCommand};
use crate::path::{LAUNCHD_LABEL, SYSTEMD_UNIT};

pub(crate) fn manager_status_command(platform: ClockPlatform) -> ManagerCommand {
    match platform {
        ClockPlatform::Launchd => ManagerCommand {
            program: "launchctl",
            args: vec!["list".into(), LAUNCHD_LABEL.into()],
        },
        ClockPlatform::Systemd => ManagerCommand {
            program: "systemctl",
            args: vec![
                "--user".into(),
                "is-enabled".into(),
                format!("{SYSTEMD_UNIT}.timer"),
            ],
        },
    }
}

pub(crate) fn launchd_manager_probe_command() -> ManagerCommand {
    ManagerCommand {
        program: "launchctl",
        args: vec!["list".into()],
    }
}

/// `launchctl list <label>` only says the agent is loaded. The per-service
/// dump is what reveals a loaded agent that can no longer run.
pub(super) fn launchd_print_command(uid: u32) -> ManagerCommand {
    ManagerCommand {
        program: "launchctl",
        args: vec!["print".into(), format!("gui/{uid}/{LAUNCHD_LABEL}")],
    }
}

pub(super) fn systemd_next_trigger_command() -> ManagerCommand {
    ManagerCommand {
        program: "systemctl",
        args: vec![
            "--user".into(),
            "show".into(),
            format!("{SYSTEMD_UNIT}.timer"),
            "--property=LoadState".into(),
            "--property=ActiveState".into(),
            "--property=NextElapseUSecRealtime".into(),
            "--property=NextElapseUSecMonotonic".into(),
            "--property=LastTriggerUSec".into(),
        ],
    }
}

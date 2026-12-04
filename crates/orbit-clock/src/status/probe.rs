//! Shared native manager registration observation.

use orbit_common::OrbitError;

use super::{command, launchd, manager_error, systemd};
use crate::manager::{ClockCommandRunner, ClockPlatform, ManagerCommand, ManagerCommandOutput};

pub(super) enum ProbeMode<'a> {
    Status(Option<&'a launchd::LaunchdHealthProbe>),
    Pause,
    Enable,
    Converge,
}

pub(super) struct UnitProbe {
    pub(super) command: ManagerCommand,
    pub(super) output: ManagerCommandOutput,
    pub(super) enabled: bool,
    pub(super) missing: bool,
    pub(super) launchd_dump: Option<String>,
}

pub(super) fn probe_unit(
    platform: ClockPlatform,
    runner: &dyn ClockCommandRunner,
    mode: ProbeMode<'_>,
) -> Result<UnitProbe, OrbitError> {
    let command = command::manager_status_command(platform);
    if matches!(mode, ProbeMode::Enable) {
        let enabled = runner.run(&command).unwrap_or(false);
        return Ok(UnitProbe {
            command,
            output: ManagerCommandOutput {
                success: enabled,
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
            },
            enabled,
            missing: false,
            launchd_dump: None,
        });
    }
    let output = runner
        .probe(&command)
        .map_err(|error| manager_error::clock_manager_probe_error(platform, &command, &error))?;
    let mut enabled = output.success;
    let mut missing = false;
    let mut launchd_dump = None;
    if !enabled {
        match platform {
            ClockPlatform::Systemd => {
                missing = systemd::systemd_reports_missing(&output);
                if !systemd::systemd_reports_disabled_or_missing(&output) {
                    match mode {
                        ProbeMode::Converge => enabled = true,
                        ProbeMode::Pause => {
                            return Err(manager_error::clock_manager_unavailable_error(
                                platform,
                                &[(&command, &output)],
                                None,
                            ));
                        }
                        ProbeMode::Status(_) | ProbeMode::Enable => {}
                    }
                }
            }
            ClockPlatform::Launchd if !launchd::launchd_reports_not_loaded(&output) => {
                if let ProbeMode::Status(health) = mode {
                    (enabled, launchd_dump) =
                        launchd::launchd_loaded_without_list(runner, health, &command, &output)?;
                } else {
                    let manager_command = command::launchd_manager_probe_command();
                    let manager_output = runner.probe(&manager_command).map_err(|error| {
                        manager_error::clock_manager_probe_error(platform, &manager_command, &error)
                    })?;
                    if !manager_output.success {
                        if matches!(mode, ProbeMode::Converge) {
                            enabled = true;
                        } else {
                            return Err(manager_error::clock_manager_unavailable_error(
                                platform,
                                &[(&command, &output), (&manager_command, &manager_output)],
                                None,
                            ));
                        }
                    }
                }
            }
            ClockPlatform::Launchd => {}
        }
    }
    Ok(UnitProbe {
        command,
        output,
        enabled,
        missing,
        launchd_dump,
    })
}

pub(crate) fn observe_clock_enabled_for_pause(
    platform: ClockPlatform,
    runner: &dyn ClockCommandRunner,
) -> Result<(bool, bool), OrbitError> {
    let probe = probe_unit(platform, runner, ProbeMode::Pause)?;
    Ok((probe.enabled, probe.missing))
}

pub(crate) fn clock_unit_registered(
    platform: ClockPlatform,
    runner: &dyn ClockCommandRunner,
) -> Result<bool, OrbitError> {
    Ok(probe_unit(platform, runner, ProbeMode::Converge)?.enabled)
}

/// Enabling is best-effort when the existing manager state cannot be read.
pub(crate) fn observe_clock_enabled_for_enable(
    platform: ClockPlatform,
    runner: &dyn ClockCommandRunner,
) -> bool {
    probe_unit(platform, runner, ProbeMode::Enable).is_ok_and(|probe| probe.enabled)
}

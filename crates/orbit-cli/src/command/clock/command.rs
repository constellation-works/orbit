use clap::{Args, Subcommand};
use orbit_cmd::registry_runtime::RegisteredRuntimeFactory;
use orbit_common::Env;
use orbit_common::OrbitError;
use orbit_common::security::operator_env::clock_env_file_path;
use orbit_config::ConfigRoots;
use orbit_core::app::routine::{
    ClockEnvDiagnostics, ClockHealth, ClockLaunchReadiness, ClockLaunchReadinessState, ClockStatus,
    ClockUnitInspection, ClockUnitVerdict, ServiceLaunchEnvDiagnostics, clock_launch_readiness,
    clock_status, inspect_clock_unit, set_clock_cadence, set_clock_enabled,
};
use orbit_registry::workspace_registry;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::Path;

use super::{ClockInstallArgs, ClockTickArgs};
use crate::command::{CommandOut, Payload};
use crate::entry::resolved::Resolved;
use crate::output::common::sink::OutputMode;

#[derive(Args)]
#[command(
    about = "Inspect and control the host scheduler clock",
    arg_required_else_help = true,
    subcommand_required = true,
    after_help = concat!(
        "The host-wide OS clock invokes `orbit clock tick`; ",
        "it does not change `orbit routine pause <name>` state."
    )
)]
pub(crate) struct ClockCommand {
    #[command(subcommand)]
    pub command: ClockSubcommand,
}

impl ClockCommand {
    pub fn execute_without_runtime(
        self,
        root_override: Option<&Path>,
        workspace_selector: Option<&str>,
        env: &Env,
        resolved: &Resolved,
        output_mode: OutputMode,
    ) -> CommandOut {
        match self.command {
            ClockSubcommand::Status => {
                let global_root = selected_global_root(root_override, env, resolved)?;
                let status = clock_status(&global_root)?;
                // A unit that cannot be inspected leaves the program fragment
                // out rather than failing the status report.
                let unit = inspect_clock_unit().ok();
                let launch_readiness =
                    clock_launch_readiness_for_status(&global_root, workspace_selector, env)?;
                Ok(clock_status_payload(&status, unit.as_ref(), Some(&launch_readiness)).into())
            }
            ClockSubcommand::Disable => {
                let global_root = selected_global_root(root_override, env, resolved)?;
                let status = set_clock_enabled(&global_root, false)?;
                let text = format!(
                    "host scheduler clock paused ({}); manual `orbit clock tick` remains available",
                    status.platform
                );
                Ok(Payload::detail(
                    json!({
                        "action": "pause",
                        "enabled": status.enabled,
                        "manual_tick_available": true,
                        "platform": status.platform,
                    }),
                    text,
                )
                .into())
            }
            ClockSubcommand::Enable => {
                let global_root = selected_global_root(root_override, env, resolved)?;
                let status = set_clock_enabled(&global_root, true)?;
                let text = format!(
                    "host scheduler clock enabled: runs every {} seconds ({})",
                    status.configured_cadence_seconds, status.platform
                );
                Ok(Payload::detail(
                    json!({
                        "action": "enable",
                        "enabled": status.enabled,
                        "configured_cadence_seconds": status.configured_cadence_seconds,
                        "platform": status.platform,
                    }),
                    text,
                )
                .into())
            }
            ClockSubcommand::Install(args) => {
                args.execute(&selected_global_root(root_override, env, resolved)?)
            }
            ClockSubcommand::Repair => {
                super::repair::execute(&selected_global_root(root_override, env, resolved)?)
            }
            ClockSubcommand::Set { cadence_seconds } => {
                let global_root = selected_global_root(root_override, env, resolved)?;
                let report = set_clock_cadence(&global_root, cadence_seconds)?;
                let text = if report.paused {
                    format!(
                        "host scheduler clock cadence set to {cadence_seconds} seconds; the clock is paused, so the new cadence applies after `orbit clock enable`"
                    )
                } else {
                    format!(
                        "host scheduler clock cadence set to {cadence_seconds} seconds and reloaded"
                    )
                };
                Ok(Payload::detail(
                    json!({
                        "action": "set_cadence",
                        "configured_cadence_seconds": cadence_seconds,
                        "activated": report.activated,
                        "paused": report.paused,
                    }),
                    text,
                )
                .into())
            }
            ClockSubcommand::Tick(args) => {
                args.execute_without_runtime(root_override, workspace_selector, env, output_mode)
            }
        }
    }
}

#[derive(Subcommand)]
pub(crate) enum ClockSubcommand {
    /// Show configured cadence and native manager state
    Status,
    /// Disable scheduled ticks; manual `orbit clock tick` remains available
    Disable,
    /// Enable scheduled ticks using the configured cadence
    Enable,
    /// Install and activate the per-user OS clock unit driving `orbit clock tick`
    Install(ClockInstallArgs),
    /// Rewrite the installed clock unit when it names a missing, moved, or stale program
    Repair,
    /// Persist a whole-minute cadence and reload the installed clock unit
    Set {
        /// Seconds between scheduled ticks, in whole minutes
        #[arg(long)]
        cadence_seconds: u64,
    },
    /// Evaluate due routines and auto-tasks on this host
    Tick(ClockTickArgs),
}

/// `orbit clock status` as a detail payload: one JSON object under
/// `--format json`/`ndjson`, the one-line summary (plus scheduler health and
/// launch-readiness lines when present) on a terminal.
pub(super) fn clock_status_payload(
    status: &ClockStatus,
    unit: Option<&ClockUnitInspection>,
    launch_readiness: Option<&ClockLaunchReadiness>,
) -> Payload {
    Payload::detail(
        clock_status_doc(status, unit, launch_readiness),
        clock_status_text(status, unit, launch_readiness),
    )
}

/// The machine-readable record: every `ClockStatus` field, the derived
/// `state`, the installed unit's program facts when inspection succeeded, and
/// name-only service launch-env readiness diagnostics.
fn clock_status_doc(
    status: &ClockStatus,
    unit: Option<&ClockUnitInspection>,
    launch_readiness: Option<&ClockLaunchReadiness>,
) -> Value {
    json!({
        "state": clock_state(status),
        "enabled": status.enabled,
        "loaded": status.loaded,
        "running": status.running,
        "schedulable": status.schedulable,
        "configured_cadence_seconds": status.configured_cadence_seconds,
        "effective_cadence_seconds": status.effective_cadence_seconds,
        "platform": status.platform,
        "health_issue": status.health_issue,
        "last_tick_at": status.last_tick_at,
        "next_tick_at": status.next_tick_at,
        "program": unit.map(clock_program_doc),
        "launch_readiness": launch_readiness.map(clock_launch_readiness_doc),
    })
}

/// The human one-liner, followed by `clock health: …` when the scheduler unit
/// has an issue and `launch readiness: …` when launch-env diagnostics ran.
fn clock_status_text(
    status: &ClockStatus,
    unit: Option<&ClockUnitInspection>,
    launch_readiness: Option<&ClockLaunchReadiness>,
) -> String {
    let mut text = format!(
        "clock: {} | configured cadence: {}s | effective cadence: {} | platform: {}{}",
        clock_state(status),
        status.configured_cadence_seconds,
        status
            .effective_cadence_seconds
            .map(|value| format!("{value}s"))
            .unwrap_or_else(|| "inactive".to_string()),
        status.platform,
        unit.map(ClockUnitInspection::status_line_suffix)
            .unwrap_or_default()
    );
    if let Some(issue) = &status.health_issue {
        text.push_str(&format!("\nclock health: {issue}"));
    }
    if let Some(readiness) = launch_readiness {
        match &readiness.summary {
            Some(summary) => text.push_str(&format!(
                "\nlaunch readiness: {} — {summary}",
                readiness.status.as_str()
            )),
            None => text.push_str(&format!(
                "\nlaunch readiness: {}",
                readiness.status.as_str()
            )),
        }
    }
    text
}

fn clock_launch_readiness_doc(readiness: &ClockLaunchReadiness) -> Value {
    json!({
        "status": readiness.status.as_str(),
        "checked_env_vars": readiness.checked_env_vars,
        "missing_env_vars": readiness.missing_env_vars,
        "unverified_env_vars": readiness.unverified_env_vars,
        "login_auth_providers": readiness.login_auth_providers,
        "clock_env": {
            "path": readiness.clock_env.path,
            "status": readiness.clock_env.status,
            "present_names": readiness.clock_env.present_names,
            "error": readiness.clock_env.error,
        },
        "service_env": {
            "source": readiness.service_env.source,
            "observed": readiness.service_env.observed,
            "present_names": readiness.service_env.present_names,
            "note": readiness.service_env.note,
        },
        "summary": readiness.summary,
    })
}

fn clock_launch_readiness_for_status(
    global_root: &Path,
    workspace_selector: Option<&str>,
    env: &Env,
) -> Result<ClockLaunchReadiness, OrbitError> {
    let selector = workspace_selector
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let config_roots = if let Some(selector) = selector {
        let selected =
            RegisteredRuntimeFactory::resolve_workspace_selector(env, global_root, selector)?;
        vec![ConfigRoots::new(global_root, selected.checkout.orbit_dir)]
    } else {
        let registry_path = workspace_registry::registry_path_for(global_root);
        match std::fs::symlink_metadata(&registry_path) {
            Ok(_) => match workspace_registry::load_registry_from_read_only(&registry_path) {
                Ok(loaded) => workspace_registry::local_workspaces(&loaded.registry)
                    .map(|(_, checkout)| ConfigRoots::new(global_root, checkout.orbit_dir.clone()))
                    .collect(),
                Err(error) => {
                    return Ok(unknown_clock_launch_readiness(
                        global_root,
                        format!("workspace registry could not be read: {error}"),
                    ));
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                return Ok(unknown_clock_launch_readiness(
                    global_root,
                    format!("workspace registry could not be inspected: {error}"),
                ));
            }
        }
    };
    Ok(clock_launch_readiness(global_root, &config_roots, env))
}

fn unknown_clock_launch_readiness(global_root: &Path, summary: String) -> ClockLaunchReadiness {
    ClockLaunchReadiness {
        status: ClockLaunchReadinessState::Unknown,
        checked_env_vars: Vec::new(),
        missing_env_vars: Vec::new(),
        unverified_env_vars: Vec::new(),
        login_auth_providers: Vec::new(),
        clock_env: ClockEnvDiagnostics {
            path: clock_env_file_path(global_root).display().to_string(),
            status: "unknown",
            present_names: Vec::new(),
            error: None,
        },
        service_env: ServiceLaunchEnvDiagnostics {
            source: "unavailable",
            observed: false,
            present_names: Vec::new(),
            note: None,
        },
        summary: Some(summary),
    }
}

/// The `state` token: any reported issue, a running paused timer or an enabled
/// clock without a future trigger is `unhealthy`.
fn clock_state(status: &ClockStatus) -> &'static str {
    match status.health() {
        ClockHealth::Healthy => "enabled",
        ClockHealth::Paused => "paused",
        ClockHealth::ScheduledWithIssue
        | ClockHealth::Missed
        | ClockHealth::PausedWithIssue
        | ClockHealth::RunningWhilePaused => "unhealthy",
    }
}

fn clock_program_doc(unit: &ClockUnitInspection) -> Value {
    // Paths go through `display()`: a non-UTF-8 path must degrade, not fail
    // the whole document.
    let display = |path: &Path| path.display().to_string();
    let (verdict, reason) = match &unit.verdict {
        ClockUnitVerdict::NoUnitInstalled => ("no_unit_installed", None),
        ClockUnitVerdict::Matching => ("matching", None),
        ClockUnitVerdict::PathMismatch => ("path_mismatch", None),
        ClockUnitVerdict::VersionMismatch => ("version_mismatch", None),
        ClockUnitVerdict::InvocationMismatch => ("invocation_mismatch", None),
        ClockUnitVerdict::SafetyMismatch { reason } => ("safety_mismatch", Some(reason.as_str())),
        ClockUnitVerdict::Unrunnable { reason } => ("unrunnable", Some(reason.as_str())),
    };
    json!({
        "unit_path": unit.unit_path.as_deref().map(display),
        "path": unit.program_path.as_deref().map(display),
        "version": unit.program_version,
        "running_path": display(&unit.running_path),
        "running_version": unit.running_version,
        "verdict": verdict,
        "reason": reason,
    })
}

fn selected_global_root(
    root_override: Option<&Path>,
    env: &Env,
    resolved: &Resolved,
) -> Result<std::path::PathBuf, OrbitError> {
    let has_env_override = env
        .orbit_root()
        .and_then(OsStr::to_str)
        .is_some_and(|root| !root.trim().is_empty());
    if root_override.is_some() || has_env_override {
        let cwd = std::env::current_dir().map_err(|error| OrbitError::Io(error.to_string()))?;
        return RegisteredRuntimeFactory::resolve_roots_for_cwd(env, &cwd, root_override)
            .map(|roots| roots.global_root);
    }
    resolved.global_orbit_dir().map(Path::to_path_buf)
}

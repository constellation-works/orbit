//! `orbit plugin sync`: converge the workspace on `.orbit/plugins.yaml`.

use orbit_common::OrbitError;
use orbit_types::plugin::{
    InstalledPlugin, PluginGrantEntry, PluginGrantSet, PluginPin, PluginStatus, RenderedShellArg,
    escape_terminal_control, git_commit_source, parse_archive_digest, parse_grants,
    render_shell_arg,
};
use std::collections::{HashMap, HashSet};

use super::enable::{
    PluginEnableOptions, PluginEnableResult, apply_enabled_contributions, enable_plugin,
};
use super::record::verified_install_path;
use super::workspace::{
    disable_plugin_in_workspace, enable_plugin_in_workspace, workspace_plugin_toggles,
    write_workspace_toggle,
};
use crate::app::plugin::inspect::show_plugin;
use crate::app::plugin::install::PluginAddOptions;
use crate::app::plugin::install::install_pinned_plugin;
use crate::app::plugin::seed::PluginSeedOutcome;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::plugin::discovery::workspace_plugin_registry;
use crate::runtime::plugin::paths::read_pin_file;

/// What `orbit plugin sync` found for one pinned plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSyncOutcome {
    pub name: String,
    pub status: PluginStatus,
    /// What sync did, or what the operator has to do.
    pub message: String,
}

struct PendingSyncOutcome {
    name: String,
    message: String,
}

enum SyncEnable {
    Enabled(Box<PluginEnableResult>),
    NeedsGrant(Vec<String>),
}

/// How an installed build differs from its pin: a different commit, or an
/// artifact digest the install does not record. Offline: compares the row
/// with the pin and nothing else.
pub(crate) fn build_pin_drift(pin: &PluginPin, installed: &InstalledPlugin) -> Option<String> {
    let name = &pin.name;
    let pinned_commit = pin
        .source
        .as_deref()
        .and_then(git_commit_source)
        .map(|(_, commit)| commit);
    let pinned_digest = pin
        .artifact_digest
        .as_deref()
        .and_then(|digest| parse_archive_digest(digest).ok())
        .map(|hex| format!("sha256:{hex}"));
    let (upgrade, control_note) = match pin.source.as_deref().map(render_shell_arg) {
        None => (
            format!("`orbit plugin upgrade {name} <source> --allow-build`"),
            String::new(),
        ),
        Some(RenderedShellArg::Quoted(quoted_source)) => (
            format!("`orbit plugin upgrade {name} {quoted_source} --allow-build`"),
            String::new(),
        ),
        Some(RenderedShellArg::Separated(escaped_source)) => (
            format!("`orbit plugin upgrade {name} <source> --allow-build`"),
            format!(" (pinned source contains terminal control characters: {escaped_source})"),
        ),
    };
    match &installed.build {
        Some(build) => {
            if let Some(commit) = pinned_commit.filter(|commit| *commit != build.commit) {
                return Some(format!(
                    "installed build of commit {} does not match the pinned commit {commit}; \
                     rebuild it with {upgrade}{control_note}",
                    build.commit
                ));
            }
            pinned_digest
                .filter(|digest| *digest != build.artifact_digest)
                .map(|digest| {
                    format!(
                        "installed build has artifact digest {}, but the pin names {digest}; \
                         rebuild it with {upgrade}{control_note}",
                        build.artifact_digest
                    )
                })
        }
        None => pinned_digest.map(|digest| {
            format!(
                "the pin names artifact digest {digest}, but this install records no build; \
                 rebuild it with {upgrade}{control_note}"
            )
        }),
    }
}

/// Read `.orbit/plugins.yaml` and converge the current workspace on it.
///
/// A pin's `enabled:` applies to this workspace's `[plugin_enablement]`
/// toggle: `false` switches the plugin off here and never touches the host
/// row or another workspace; `true` clears a `false` toggle. `true` for a
/// plugin the host has disabled still takes the grant-reviewed host enable —
/// a grant-requesting plugin is enabled only when this invocation supplies
/// explicit grant consent.
pub fn sync_plugins(
    runtime: &Host,
    dry_run: bool,
    grants: &[String],
) -> Result<Vec<PluginSyncOutcome>, OrbitError> {
    // Kept as the parsed set, not a name list: a `--grant fs=<root>` consent
    // has to carry its roots through to the row each pin records.
    let grants = parse_grants(grants)?;
    let Some(pins) = read_pin_file(&runtime.base().shared_root())? else {
        return Ok(Vec::new());
    };
    // Pins act on this workspace's toggles; read them once, as they are on
    // disk, rather than from the runtime's build-time snapshot.
    let toggles = workspace_plugin_toggles(runtime.base())?;
    let mut pending = Vec::new();
    // Pins whose installed build does not satisfy them; the final projection
    // must keep that visible rather than report the host row as `Active`.
    let mut unsatisfied = HashSet::new();
    for pin in &pins.plugins {
        let installed = runtime
            .stored()
            .stores()
            .host_store()
            .read()
            .and_then(|snapshot| snapshot.plugin().get(&pin.name))?;
        let drift = installed
            .as_ref()
            .and_then(|installed| build_pin_drift(pin, installed));
        match (installed, drift) {
            // §3.7: an installed build that differs from what the pin
            // expects is unsatisfied here, and is neither enabled, toggled on
            // nor seeded. A differing pin never causes a rebuild. A pin's
            // `enabled: false` is the safe direction, so it still applies.
            (Some(_), Some(drift)) => {
                unsatisfied.insert(pin.name.clone());
                let message = if pin.enabled {
                    drift
                } else {
                    let switched_off = if toggles.get(&pin.name) == Some(&false) {
                        "switched off in this workspace".to_string()
                    } else if dry_run {
                        "would switch off in this workspace".to_string()
                    } else {
                        match disable_plugin_in_workspace(runtime.stored(), &pin.name) {
                            Ok(_) => "switched off in this workspace by the pin".to_string(),
                            Err(error) => format!(
                                "cannot switch off in this workspace to match the pin: {error}"
                            ),
                        }
                    };
                    format!("{drift}; {switched_off}")
                };
                pending.push(PendingSyncOutcome {
                    name: pin.name.clone(),
                    message,
                });
            }
            (Some(installed), None) => {
                let satisfied = pin
                    .version
                    .as_deref()
                    .is_none_or(|requirement| version_satisfies(requirement, &installed.version));
                let version_message = (!satisfied).then(|| {
                    let expected_version =
                        escape_terminal_control(pin.version.as_deref().unwrap_or_default());
                    match pin.source.as_deref().map(render_shell_arg) {
                        None => format!(
                            "installed v{} does not satisfy the pinned '{expected_version}'; \
                             reinstall with `orbit plugin add <source>`",
                            installed.version,
                        ),
                        Some(RenderedShellArg::Quoted(quoted_source)) => format!(
                            "installed v{} does not satisfy the pinned '{expected_version}'; \
                             reinstall with `orbit plugin add {quoted_source}`",
                            installed.version,
                        ),
                        Some(RenderedShellArg::Separated(escaped_source)) => format!(
                            "installed v{} does not satisfy the pinned '{expected_version}'; \
                             pinned source contains terminal control characters \
                             ({escaped_source}); inspect `.orbit/plugins.yaml` and reinstall with \
                             `orbit plugin add <source>`",
                            installed.version,
                        ),
                    }
                });
                let toggle = toggles.get(&pin.name).copied();
                let action_message = if dry_run {
                    match (pin.enabled, installed.enabled, toggle) {
                        (false, _, Some(false)) => "switched off in this workspace".to_string(),
                        (false, _, _) => "would switch off in this workspace".to_string(),
                        (true, false, _) => "would enable after grant review".to_string(),
                        (true, true, Some(false)) => "would switch back on in this workspace \
                                                      and reconcile workspace contributions"
                            .to_string(),
                        (true, true, _) => "would reconcile workspace contributions".to_string(),
                    }
                } else if !pin.enabled {
                    // A pin is workspace content, so `enabled: false` switches
                    // the plugin off here and nowhere else: never the host
                    // row, never another workspace.
                    if toggle == Some(false) {
                        format!(
                            "installed v{} (switched off in this workspace)",
                            installed.version
                        )
                    } else {
                        match disable_plugin_in_workspace(runtime.stored(), &pin.name) {
                            Ok(_) => "switched off in this workspace by the pin".to_string(),
                            Err(error) => format!(
                                "cannot switch off in this workspace to match the pin: {error}"
                            ),
                        }
                    }
                } else if !installed.enabled {
                    enable_for_sync_message(
                        runtime,
                        &pin.name,
                        &grants,
                        toggle,
                        format!("enabled installed v{}", installed.version),
                        "installed but disabled",
                        "installed but could not be enabled",
                    )
                } else if toggle == Some(false) {
                    match enable_plugin_in_workspace(runtime, &pin.name, false) {
                        Ok(result) => describe_seeded(
                            format!(
                                "installed v{}; switched back on in this workspace",
                                installed.version
                            ),
                            &result.seeded,
                        ),
                        Err(error) => format!(
                            "installed v{}, but could not be switched back on in this \
                             workspace: {error}",
                            installed.version
                        ),
                    }
                } else {
                    match verified_install_path(runtime.base(), &installed).and_then(
                        |install_path| apply_enabled_contributions(runtime, &install_path, false),
                    ) {
                        Ok(contributions) => describe_seeded(
                            format!("installed v{}", installed.version),
                            &contributions.seeded,
                        ),
                        Err(error) => format!(
                            "installed v{}, but workspace contributions could not be \
                             reconciled: {error}",
                            installed.version
                        ),
                    }
                };
                let message = match version_message {
                    Some(version) => format!("{version}; {action_message}"),
                    None => action_message,
                };
                pending.push(PendingSyncOutcome {
                    name: pin.name.clone(),
                    message,
                });
            }
            (None, _) => {
                let Some(source) = pin.source.clone() else {
                    pending.push(PendingSyncOutcome {
                        name: pin.name.clone(),
                        message: "not installed and the pin names no `source`; add a source \
                                  to `.orbit/plugins.yaml` or run `orbit plugin add <source>`"
                            .to_string(),
                    });
                    continue;
                };
                let safe_source = escape_terminal_control(&source).into_owned();
                if dry_run {
                    pending.push(PendingSyncOutcome {
                        name: pin.name.clone(),
                        message: format!("would install from {safe_source}"),
                    });
                    continue;
                }
                let options = PluginAddOptions {
                    force: false,
                    // The pin file is the only place an archive's digest is
                    // declared, and the resolver refuses a fetched archive
                    // that carries none.
                    digest: pin.digest.clone(),
                    // A pin is not grant consent. Install disabled,
                    // then take the same reviewed enable path used above.
                    enable: false,
                    grants: Vec::new(),
                    // §3.7: a pin never starts a build, and sync
                    // has no flag that could.
                    allow_build: false,
                    show_build_plan: None,
                };
                match install_pinned_plugin(
                    runtime,
                    &pin.name,
                    pin.version.as_deref(),
                    &source,
                    &options,
                ) {
                    Ok(summary) if pin.enabled => {
                        // §3.7: the fresh install is held to the same build
                        // check as an existing one before anything enables it.
                        let drift = runtime
                            .stored()
                            .stores()
                            .host_store()
                            .read()
                            .and_then(|snapshot| snapshot.plugin().get(&pin.name))?
                            .and_then(|installed| build_pin_drift(pin, &installed));
                        if let Some(drift) = drift {
                            unsatisfied.insert(pin.name.clone());
                            pending.push(PendingSyncOutcome {
                                name: pin.name.clone(),
                                message: format!(
                                    "installed v{} from {safe_source}, but left disabled; {drift}",
                                    summary.version
                                ),
                            });
                            continue;
                        }
                        let installed_prefix =
                            format!("installed v{} from {safe_source}", summary.version);
                        let message = enable_for_sync_message(
                            runtime,
                            &pin.name,
                            &grants,
                            toggles.get(&pin.name).copied(),
                            installed_prefix.clone(),
                            &format!("{installed_prefix}, but left disabled"),
                            &format!("{installed_prefix}, but could not be enabled"),
                        );
                        pending.push(PendingSyncOutcome {
                            name: pin.name.clone(),
                            message,
                        });
                    }
                    Ok(summary) => {
                        // Installed disabled on the host; the pin's `false`
                        // is also recorded as this workspace's toggle, so a
                        // later host enable does not switch it on here.
                        let message = match disable_plugin_in_workspace(runtime.stored(), &pin.name)
                        {
                            Ok(_) => format!(
                                "installed v{} from {safe_source} (switched off in this workspace \
                                 by the pin)",
                                summary.version
                            ),
                            Err(error) => format!(
                                "installed v{} from {safe_source} (disabled), but the pin could \
                                 not switch it off in this workspace: {error}",
                                summary.version
                            ),
                        };
                        pending.push(PendingSyncOutcome {
                            name: pin.name.clone(),
                            message,
                        });
                    }
                    Err(OrbitError::PluginBuildConsentRequired(_)) => {
                        let message = match render_shell_arg(&source) {
                            RenderedShellArg::Quoted(quoted_source) => format!(
                                "not installed: {safe_source} builds at install time, and a pin \
                                 never starts a build; review the plan and consent with `orbit \
                                 plugin add {quoted_source} --allow-build`"
                            ),
                            RenderedShellArg::Separated(escaped_source) => format!(
                                "not installed: pinned source ({escaped_source}) contains \
                                 terminal control characters and builds at install time, and a \
                                 pin never starts a build; inspect `.orbit/plugins.yaml`, review \
                                 the plan, and consent with `orbit plugin add <source> \
                                 --allow-build`"
                            ),
                        };
                        pending.push(PendingSyncOutcome {
                            name: pin.name.clone(),
                            message,
                        });
                    }
                    // One pin's failure must not stop the rest: a host that
                    // cannot reach one source still converges on the others.
                    Err(error) => pending.push(PendingSyncOutcome {
                        name: pin.name.clone(),
                        message: format!("cannot install from {safe_source}: {error}"),
                    }),
                }
            }
        }
    }
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    // The loader reports a failed store read as a diagnostic instead of an
    // error, so check readability here before projecting outcomes.
    let _ = runtime
        .stored()
        .stores()
        .host_store()
        .read()
        .and_then(|snapshot| snapshot.plugin().list())?;
    let config =
        runtime
            .base()
            .environment()
            .config()
            .resolve_layers(&orbit_config::ConfigRoots::new(
                runtime.base().global_root(),
                runtime.base().shared_root(),
            ))?;
    // Re-read toggles after the writes above so the loader sees the final state.
    let final_toggles = workspace_plugin_toggles(runtime.base())?;
    let (_registry, load) = workspace_plugin_registry(
        &runtime.base().global_root(),
        &runtime.base().shared_root(),
        runtime.stored().stores().host_store(),
        &config.plugins,
        &final_toggles,
    )?;
    if let Some(diagnostic) = load.diagnostics.iter().find(|diagnostic| {
        diagnostic.plugin.is_empty()
            && diagnostic
                .message
                .starts_with("cannot read the host plugin records: ")
    }) {
        return Err(OrbitError::Store(diagnostic.message.clone()));
    }
    let registered: HashMap<&str, _> = load
        .registered
        .iter()
        .map(|entry| (entry.name.as_str(), entry))
        .collect();
    // This runtime predates the writes above. Project each outcome's status
    // from the loader's final decision rather than the success of seeding or
    // a pre-toggle enable summary.
    let outcomes = pending
        .into_iter()
        .map(|PendingSyncOutcome { name, mut message }| {
            let (mut status, diagnostic) = match registered.get(name.as_str()) {
                Some(entry) => (entry.status, entry.diagnostic.as_deref()),
                None => (PluginStatus::Missing, None),
            };
            if unsatisfied.contains(&name) {
                // Unsatisfied is not active, and an unsatisfied entry the pin
                // wants enabled stays unsatisfied even though its row is disabled.
                let pin_enabled = pins
                    .plugins
                    .iter()
                    .any(|pin| pin.name == name && pin.enabled);
                if status == PluginStatus::Active || pin_enabled {
                    status = PluginStatus::Inactive;
                }
            }
            if let Some(diagnostic) = diagnostic {
                message.push_str("; ");
                message.push_str(diagnostic);
            }
            PluginSyncOutcome {
                name,
                status,
                message,
            }
        })
        .collect();
    Ok(outcomes)
}

/// Enable an installed plugin for sync and format its outcome message.
fn enable_for_sync_message(
    runtime: &Host,
    name: &str,
    grants: &PluginGrantSet,
    toggle: Option<bool>,
    enabled_prefix: String,
    disabled_prefix: &str,
    error_prefix: &str,
) -> String {
    match enable_for_sync(runtime, name, grants) {
        Ok(SyncEnable::Enabled(result)) => {
            let reopened = reopen_workspace_toggle(runtime.base(), name, toggle);
            describe_seeded(format!("{enabled_prefix}{reopened}"), &result.seeded)
        }
        Ok(SyncEnable::NeedsGrant(names)) => {
            format!("{disabled_prefix}; {}", grant_review_message(name, &names))
        }
        Err(error) => format!("{error_prefix}: {error}"),
    }
}

/// After sync enabled the host row for a pin that says `enabled: true`, clear
/// a `false` workspace toggle too, so the pin's intent holds here.
fn reopen_workspace_toggle(runtime: &Base, name: &str, toggle: Option<bool>) -> &'static str {
    if toggle != Some(false) {
        return "";
    }
    let path = runtime.shared_root().join("config.toml");
    match write_workspace_toggle(&path, &runtime.global_root(), name, true) {
        Ok(()) => "; switched back on in this workspace",
        Err(error) => {
            tracing::warn!(
                target: "orbit.core.plugin",
                plugin = %name,
                "sync could not switch the plugin back on in this workspace: {error}"
            );
            "; still switched off in this workspace (the toggle could not be written)"
        }
    }
}

fn enable_for_sync(
    runtime: &Host,
    name: &str,
    grants: &PluginGrantSet,
) -> Result<SyncEnable, OrbitError> {
    let summary = show_plugin(runtime, name)?;
    let requested = summary
        .permissions
        .iter()
        .filter(|permission| permission.requested.is_some())
        .map(|permission| permission.grant)
        .collect::<Vec<_>>();
    if requested.iter().any(|grant| !grants.contains(*grant)) {
        return Ok(SyncEnable::NeedsGrant(
            requested.iter().map(|grant| grant.to_string()).collect(),
        ));
    }
    // One sync can consent to the union needed by several pins. Each plugin
    // records only the grants its own manifest requested, never the union —
    // and records each one exactly as it was consented to, so a scoped `fs`
    // reaches the row with its roots rather than as the whole request.
    let plugin_grants = requested
        .iter()
        .filter_map(|grant| grants.entry(*grant))
        .map(PluginGrantEntry::to_recorded)
        .collect::<Vec<_>>();
    enable_plugin(
        runtime,
        name,
        &PluginEnableOptions {
            grants: plugin_grants,
            ..Default::default()
        },
    )
    .map(Box::new)
    .map(SyncEnable::Enabled)
}

fn grant_review_message(name: &str, grants: &[String]) -> String {
    format!(
        "plugin '{name}' requests {}; review the requests, then re-run with the complete set \
         `orbit plugin sync --grant {}` to consent and enable it",
        grants.join(", "),
        grants.join(",")
    )
}

fn describe_seeded(mut message: String, seeded: &[PluginSeedOutcome]) -> String {
    for outcome in seeded {
        message.push_str(&format!(
            "; {} {} {} ({})",
            outcome.kind,
            outcome.name,
            outcome.action.as_str(),
            outcome.path.display()
        ));
    }
    message
}

fn version_satisfies(requirement: &str, version: &str) -> bool {
    match (
        orbit_types::plugin::SemverRange::parse(requirement),
        version.parse::<orbit_types::plugin::Version>(),
    ) {
        (Ok(range), Ok(version)) => range.matches(&version),
        _ => false,
    }
}

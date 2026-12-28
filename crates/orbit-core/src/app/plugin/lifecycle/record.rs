//! The installed row every lifecycle verb reads and writes: lookup, install
//! path verification and the host enable flag.

use orbit_common::OrbitError;
use orbit_tools::plugin::{PluginProgramGrants, load_plugin_dir};
use orbit_types::plugin::{
    InstalledPlugin, PluginDisabledLayer, PluginStatus, parse_stored_grants,
};
use orbit_types::record::OrbitEvent;
use std::path::{Path, PathBuf};

use super::workspace::workspace_plugin_toggles;
use crate::app::plugin::inspect::{PluginSummary, show_plugin, summary_for_installed};
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Stored;
use crate::runtime::plugin::content::PluginContentConsent;
use crate::runtime::plugin::grants::{
    PageActionConsent, record_authorization, recorded_content, recorded_page_actions,
    recorded_program_grants, verify_install_path,
};
use crate::runtime::plugin::host::projected_status;
use crate::runtime::plugin::paths::read_pin_file;

/// The installed tree a lifecycle verb may read from or delete, or the
/// operator-facing refusal that says why it may not.
///
/// The `plugins` row is writable by any backend holding `orbit_tools` (see the
/// `runtime::plugin::grants` module docs), so `install_path` is authority only
/// once it has been held to the install root — the same check the loader
/// applies before it reads the tree [ORB-12785]. Callers run this *before*
/// their first mutation: a refused row is the one an operator most needs to be
/// able to act on, so the refusal must leave the record, and the recovery the
/// diagnostic names, intact [ORB-12800].
pub(in crate::app::plugin) fn verified_install_path(
    runtime: &Base,
    installed: &InstalledPlugin,
) -> Result<PathBuf, OrbitError> {
    verify_install_path(&runtime.global_root(), installed).map_err(OrbitError::PolicyDenied)?;
    Ok(PathBuf::from(&installed.install_path))
}

/// The recorded row for `name`, or the diagnostic naming what to do instead.
pub(in crate::app::plugin) fn installed_plugin(
    runtime: &Stored,
    name: &str,
) -> Result<InstalledPlugin, OrbitError> {
    runtime
        .stores()
        .host_store()
        .read()
        .and_then(|snapshot| snapshot.plugin().get(name))?
        .ok_or_else(|| missing_install(runtime.base(), name))
}

/// `programs` is the resolution an enabling command just made, `page_actions`
/// the page actions it consented to and `content` the code it granted; `None`
/// keeps the one last recorded, so a disabled plugin still shows what it was
/// consented to run, and a disable never grants files that changed.
pub(super) fn set_enabled(
    runtime: &Host,
    name: &str,
    enabled: bool,
    grants: Option<&[String]>,
    programs: Option<&PluginProgramGrants>,
    page_actions: Option<&PageActionConsent>,
    content: Option<&PluginContentConsent>,
) -> Result<PluginSummary, OrbitError> {
    let mut existing = runtime
        .stored()
        .stores()
        .host_store()
        .read()
        .and_then(|snapshot| snapshot.plugin().get(name))?
        .ok_or_else(|| missing_install(runtime.base(), name))?;
    // `None` (no `--grant` flag, or a disable/remove that never authorizes
    // grants) preserves the recorded set; `Some` — including an explicit
    // empty slice — replaces it completely.
    let grants = match (enabled, grants) {
        (true, Some(grants)) => grants.to_vec(),
        _ => existing.grants.clone(),
    };
    let projection = if enabled {
        let plugin = load_plugin_dir(Path::new(&existing.install_path))?;
        existing.enabled = true;
        existing.grants.clone_from(&grants);
        let config = runtime.base().environment().config().resolve_layers(
            &orbit_config::ConfigRoots::global_only(runtime.base().global_root()),
        )?;
        Some((
            projected_status(
                &existing,
                &plugin,
                &runtime.base().global_root(),
                &config.plugins,
            ),
            plugin,
        ))
    } else {
        None
    };
    runtime.base().with_mutation(|| {
        runtime
            .stored()
            .stores()
            .host_store()
            .write(|tx| tx.plugin().set_enabled(name, enabled, &grants))?;
        let event = if enabled {
            OrbitEvent::PluginEnabled {
                name: name.to_string(),
            }
        } else {
            OrbitEvent::PluginDisabled {
                name: name.to_string(),
            }
        };
        Ok(((), event))
    })?;
    // This command is the authorization, so it is what records the integrity
    // value the loader checks the row back against. Written after the row, so
    // a failure here leaves a plugin that refuses to load and says why, rather
    // than a witness authorizing a grant set the store never took [ORB-12778].
    let programs = programs
        .cloned()
        .unwrap_or_else(|| recorded_program_grants(&runtime.base().global_root(), name));
    let page_actions = page_actions
        .cloned()
        .unwrap_or_else(|| recorded_page_actions(&runtime.base().global_root(), name));
    let content = content.cloned().unwrap_or_else(|| {
        recorded_content(&runtime.base().global_root(), name).unwrap_or_default()
    });
    record_authorization(
        &runtime.base().global_root(),
        name,
        enabled,
        &grants,
        &programs,
        &page_actions,
        &content,
    )?;
    if let Some((projection, plugin)) = projection {
        let mut summary =
            summary_for_installed(&existing, Some(&plugin), projection.status, runtime.base());
        summary.diagnostic = projection.diagnostic;
        apply_workspace_toggle(runtime.base(), &mut summary)?;
        return Ok(summary);
    }
    // The live runtime built its registry before this write, so report the
    // stored state rather than the surface this process happens to hold.
    let mut summary = show_plugin(runtime, name)?;
    summary.status = if enabled {
        PluginStatus::Active
    } else {
        PluginStatus::Disabled
    };
    // A row that reaches here was just written from a parsed set, so the
    // spellings parse back; an unreadable one grants nothing, which is what
    // the loader would conclude too.
    let parsed = parse_stored_grants(&grants).unwrap_or_default();
    for permission in &mut summary.permissions {
        permission.granted = parsed.contains(permission.grant);
        permission.granted_roots = parsed
            .entry(permission.grant)
            .and_then(|entry| entry.roots.clone());
    }
    summary.granted = grants;
    summary.diagnostic = None;
    summary.disabled_by = (!enabled).then_some(PluginDisabledLayer::Host);
    apply_workspace_toggle(runtime.base(), &mut summary)?;
    Ok(summary)
}

/// Report a host lifecycle result as this workspace will see it: a host
/// enable does not override a `false` workspace toggle.
fn apply_workspace_toggle(runtime: &Base, summary: &mut PluginSummary) -> Result<(), OrbitError> {
    summary.host_enabled = summary.status != PluginStatus::Disabled;
    summary.workspace_toggle = workspace_plugin_toggles(runtime)?
        .get(&summary.name)
        .copied();
    if summary.host_enabled && summary.workspace_toggle == Some(false) {
        summary.status = PluginStatus::Disabled;
        summary.disabled_by = Some(PluginDisabledLayer::Workspace);
    }
    Ok(())
}

fn missing_install(runtime: &Base, name: &str) -> OrbitError {
    let pins = match read_pin_file(&runtime.shared_root()) {
        Ok(pins) => pins,
        Err(error) => return error,
    };
    let pinned = pins.is_some_and(|pins| pins.plugins.iter().any(|pin| pin.name == name));
    if pinned {
        OrbitError::InvalidInput(format!(
            "plugin '{name}' is pinned by this workspace but not installed on this host; run \
             `orbit plugin sync` first"
        ))
    } else {
        OrbitError::InvalidInput(format!(
            "plugin '{name}' is not installed on this host; run `orbit plugin add <source>` first"
        ))
    }
}

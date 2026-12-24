//! CLI callback preflight, before any selected workspace store opens.

use orbit_common::OrbitError;
use orbit_tools::plugin::resolve_plugin_callback;
use std::path::Path;

use super::RegisteredRuntimeFactory;
use super::selection::canonical_path;

/// Refuse a plugin callback selecting a checkout outside its backend sandbox.
///
/// This reads the host-issued credential and registry only. It must run before
/// bootstrap, since opening the selected store can itself require migrations.
/// Older live sessions cannot prove a workspace binding, so explicit selectors
/// are refused until their backend restarts.
pub fn refuse_cli_callback_workspace(
    env: &orbit_common::EnvSnapshot,
    global_root: &Path,
    tool: &str,
    selector: &str,
) -> Result<(), OrbitError> {
    let Some(identity) = resolve_plugin_callback(env, global_root)? else {
        return Ok(());
    };
    if identity.unconfined {
        return Ok(());
    }
    let selected =
        RegisteredRuntimeFactory::resolve_workspace_selector(env, global_root, selector)?;
    let bound = identity.workspace_root.as_ref().and_then(|root| {
        RegisteredRuntimeFactory::resolve_workspace_selector(
            env,
            global_root,
            &root.to_string_lossy(),
        )
        .ok()
    });
    if bound.as_ref().is_some_and(|bound| {
        canonical_path(&bound.checkout.orbit_dir) == canonical_path(&selected.checkout.orbit_dir)
    }) {
        return Ok(());
    }
    let reason = if identity.workspace_root.is_none() {
        "the callback session has no recorded sandbox workspace; restart the plugin backend before using an explicit workspace selector"
    } else {
        "the checkout is outside this plugin backend's sandbox; callbacks can use only the workspace the backend is bound to"
    };
    let error = OrbitError::CallbackWorkspaceOutsideSandbox(format!(
        "workspace selector '{selector}' refused: {reason}"
    ));
    tracing::warn!(plugin = %identity.provenance.name, tool, workspace = selector,
        code = "callback_workspace_outside_sandbox", "{error}");
    Err(error)
}

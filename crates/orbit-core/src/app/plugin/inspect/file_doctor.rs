//! What the doctor reports about the code each plugin's grant covers.

use orbit_common::OrbitError;

use super::doctor::PluginDoctorResult;
use super::summary::inspect_plugin_programs;
use crate::runtime::Host;
use crate::runtime::plugin::content::plugin_content_findings;
use crate::runtime::plugin::grants::recorded_program_grants;
use crate::runtime::plugin::sandbox_mask::plugin_trees_masked;

/// One row per enabled plugin whose grant records no digest of its files, and
/// per program outside a plugin's folder that changed since it was granted.
/// Also reports followed programs whose current targets cannot be used or read.
/// Files that changed inside a folder are a refusal, which the load reports.
///
/// Empty inside an agent sandbox, which cannot see the grant records.
pub fn plugin_file_doctor(runtime: &Host) -> Result<Vec<PluginDoctorResult>, OrbitError> {
    let global_root = runtime.base().global_root();
    if plugin_trees_masked(&global_root) {
        return Ok(Vec::new());
    }
    let load = runtime.plugin_load();
    let mut rows = Vec::new();
    for installed in &load.installed {
        let Some((entry, plugin)) = load
            .registered
            .iter()
            .find(|entry| entry.name == installed.name)
            .and_then(|entry| Some((entry, entry.loaded.as_deref()?)))
        else {
            continue;
        };
        let programs = recorded_program_grants(&global_root, &installed.name);
        let inspected = inspect_plugin_programs(runtime.base(), installed, plugin);
        rows.extend(
            plugin_content_findings(&global_root, installed, plugin, &programs, &inspected)
                .into_iter()
                .map(|message| PluginDoctorResult {
                    plugin: installed.name.clone(),
                    status: entry.status,
                    message,
                    intentional: false,
                }),
        );
    }
    Ok(rows)
}

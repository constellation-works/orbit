//! Process-local reuse of parsed definition sets across host load passes.

use orbit_tools::plugin::{LoadedPlugin, PluginLoadError, load_plugin_dir_without_tests};
use orbit_types::plugin::InstalledPlugin;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use super::definitions::{
    PluginDefinitionSet, RecordedDefinitionRead, definition_file_stamp,
    load_plugin_definitions_recording, plugin_definition_paths, shipped_job_names,
};

static PLUGIN_HOST_LOAD_CACHE: OnceLock<Mutex<PluginHostLoadCache>> = OnceLock::new();

/// Cached parsed definitions for an installed plugin.
#[derive(Clone)]
struct CachedPluginLoad {
    installed: InstalledPlugin,
    loaded: Arc<LoadedPlugin>,
    definitions: Option<CachedPluginDefinitions>,
}

/// Parsed definition files for one cached manifest.
#[derive(Clone)]
struct CachedPluginDefinitions {
    stamps: Vec<RecordedDefinitionRead>,
    parsed: Arc<PluginDefinitionSet>,
}

/// Process-local manifest and definition half of a host plugin load, shared by
/// pre-clap CLI discovery, runtime construction, and host-global MCP discovery.
#[derive(Default)]
struct PluginHostLoadCache {
    plugins: BTreeMap<PathBuf, CachedPluginLoad>,
}

fn plugin_host_load_cache() -> MutexGuard<'static, PluginHostLoadCache> {
    PLUGIN_HOST_LOAD_CACHE
        .get_or_init(|| Mutex::new(PluginHostLoadCache::default()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

pub fn load_installed_plugin(
    installed: &InstalledPlugin,
) -> Result<Arc<LoadedPlugin>, PluginLoadError> {
    let root = PathBuf::from(&installed.install_path);
    // A manifest alone does not cover schemas, skills, backend files or
    // symlinks elsewhere in the tree. Always revalidate the installed tree.
    let loaded = Arc::new(load_plugin_dir_without_tests(&root)?);
    let mut cache = plugin_host_load_cache();
    let definitions = cache.plugins.get(&root).and_then(|entry| {
        (entry.installed == *installed && same_loaded_plugin(&entry.loaded, &loaded))
            .then(|| entry.definitions.clone())
            .flatten()
    });
    cache.plugins.insert(
        root,
        CachedPluginLoad {
            installed: installed.clone(),
            loaded: Arc::clone(&loaded),
            definitions,
        },
    );
    Ok(loaded)
}

/// Parse a plugin's definition files, or reuse the set this process already
/// parsed for the same row.
///
/// A reuse requires the installed row, the loaded manifest's definition paths,
/// and every definition file's stamp to be unchanged. The stamp check reads
/// the files; it does not parse them. A parse failure drops any set stored for
/// this row so the next pass cannot keep a plugin active on stale bytes.
pub(crate) fn cached_plugin_definitions(
    installed: &InstalledPlugin,
    plugin: &LoadedPlugin,
) -> Result<Arc<PluginDefinitionSet>, String> {
    let root = PathBuf::from(&installed.install_path);
    let cached = {
        let cache = plugin_host_load_cache();
        cache.plugins.get(&root).and_then(|entry| {
            if entry.installed == *installed && same_loaded_plugin(&entry.loaded, plugin) {
                entry.definitions.clone()
            } else {
                None
            }
        })
    };
    if let Some(cached) = cached
        && definition_stamps(plugin).is_some_and(|fresh| fresh == cached.stamps)
    {
        return Ok(cached.parsed);
    }

    let mut stamps = Vec::new();
    let parsed = load_plugin_definitions_recording(plugin, &shipped_job_names(), Some(&mut stamps))
        .map(Arc::new);
    let mut cache = plugin_host_load_cache();
    if let Some(entry) = cache.plugins.get_mut(&root)
        && entry.installed == *installed
        && same_loaded_plugin(&entry.loaded, plugin)
    {
        entry.definitions = match &parsed {
            Ok(set) if stamps_cover_plugin(plugin, &stamps) => Some(CachedPluginDefinitions {
                stamps,
                parsed: Arc::clone(set),
            }),
            _ => None,
        };
    }
    parsed
}

fn same_loaded_plugin(cached: &LoadedPlugin, plugin: &LoadedPlugin) -> bool {
    cached.root == plugin.root
        && cached.manifest_digest == plugin.manifest_digest
        && cached.definitions == plugin.definitions
}

fn definition_stamps(plugin: &LoadedPlugin) -> Option<Vec<RecordedDefinitionRead>> {
    let mut stamps = Vec::new();
    for path in plugin_definition_paths(plugin) {
        stamps.push(definition_file_stamp(path)?);
    }
    Some(stamps)
}

fn stamps_cover_plugin(plugin: &LoadedPlugin, stamps: &[RecordedDefinitionRead]) -> bool {
    let paths: Vec<&Path> = plugin_definition_paths(plugin).collect();
    stamps.len() == paths.len()
        && stamps
            .iter()
            .zip(paths)
            .all(|(stamp, path)| stamp.path == path)
}

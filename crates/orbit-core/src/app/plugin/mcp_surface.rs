//! Stamp-aware host plugin discovery for long-lived MCP servers.

use orbit_common::OrbitError;
use orbit_config::ResolvedConfig;
use orbit_store::Store;
use orbit_tools::plugin::manifest_digest;
use orbit_types::plugin::{InstalledPlugin, MANIFEST_FILE_NAME, PluginStatus};
use orbit_types::tool::{McpToolDefinition, McpToolScope};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use crate::runtime::plugin::{build_witness, cache, discovery, grants};
use crate::unit::store_opener::StoreOpener;

/// One coherent plugin surface, including workspace visibility ownership.
pub struct HostPluginMcpSurface {
    /// Active host plugin tool definitions.
    pub definitions: Vec<McpToolDefinition>,
    /// Workspace-scoped tools mapped to their serving plugin.
    pub workspace_tool_owners: BTreeMap<String, String>,
}

/// Reuses config, a read-only store handle and the manifest-derived surface.
/// Plugin rows are read at each boundary; unrelated audit writes do not
/// invalidate the surface. File stamps cover config and admission files, and
/// definition paths and content digests cover contribution admission. Loaded
/// plugin data (including external `$ref` schemas) is part of the stamp, so
/// editing a schema file on disk invalidates the cached surface.
pub struct HostPluginMcpCache {
    opener: StoreOpener,
    cached: Mutex<Option<CachedHost>>,
}

impl HostPluginMcpCache {
    /// An empty cache that opens the host store through `opener`.
    pub fn new(opener: StoreOpener) -> Self {
        Self {
            opener,
            cached: Mutex::new(None),
        }
    }

    /// Read the host's installed plugin rows through the cached read-only store.
    /// The rows are read on each call so a plugin lifecycle change is visible,
    /// while a warm cache avoids resolving config or opening another store.
    /// A replaced database is reopened after its file identity changes.
    pub fn host_installed_plugin_rows(
        &self,
        global_root: &Path,
    ) -> Result<Vec<InstalledPlugin>, OrbitError> {
        let mut cached = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        let host = ensure_cached_host(self.opener, &mut cached, global_root)?;
        host.store
            .read()
            .and_then(|snapshot| snapshot.plugin().list())
    }

    /// Return the same snapshot while plugin admission inputs remain unchanged.
    /// Failed host config or store reads never publish an empty plugin surface.
    /// Refused contributions are rechecked at each boundary to observe repairs.
    pub fn resolve(&self, global_root: &Path) -> Result<Arc<HostPluginMcpSurface>, OrbitError> {
        let mut cached = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        let host = ensure_cached_host(self.opener, &mut cached, global_root)?;
        let stamp = PluginStamp::read(&host.store, global_root)?;
        if let Some((previous, surface)) = &host.surface
            && *previous == stamp
        {
            return Ok(Arc::clone(surface));
        }
        tracing::debug!(target: "orbit.mcp.plugin", "rebuilding plugin MCP surface");
        let discovery_store = self
            .opener
            .open_read_only(&host.config.persistence.audit_db)?;
        let (registry, load) =
            discovery::host_plugin_registry(global_root, &discovery_store, &host.config.plugins)?;
        drop(discovery_store);
        let definitions = registry
            .mcp_tool_definitions()
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        let owners = load
            .registered
            .iter()
            .filter(|entry| entry.status == PluginStatus::Active)
            .flat_map(|entry| {
                entry
                    .tools
                    .iter()
                    .map(|tool| (tool.as_str(), entry.name.as_str()))
            })
            .collect::<BTreeMap<_, _>>();
        let workspace_tool_owners = definitions
            .iter()
            .filter(|definition| definition.scope == McpToolScope::WorkspaceRequired)
            .filter_map(|definition| {
                let owner = owners.get(definition.schema.name.as_str())?;
                Some((definition.schema.name.clone(), (*owner).to_string()))
            })
            .collect();
        let surface = Arc::new(HostPluginMcpSurface {
            definitions,
            workspace_tool_owners,
        });
        // Discovery reads its own snapshot. A concurrent lifecycle write (or
        // a failed discovery row read) must not publish under the earlier stamp.
        // Contributions can change during discovery without changing any row.
        if load.installed == stamp.rows && PluginStamp::read(&host.store, global_root)? == stamp {
            host.surface = Some((stamp, Arc::clone(&surface)));
        }
        Ok(surface)
    }
}

struct CachedHost {
    global_root: PathBuf,
    config_stamp: FileStamp,
    config: ResolvedConfig,
    database_identity: FileIdentity,
    store: Store,
    surface: Option<(PluginStamp, Arc<HostPluginMcpSurface>)>,
}

#[derive(PartialEq)]
struct PluginStamp {
    rows: Vec<InstalledPlugin>,
    files: Vec<FileStamp>,
    definitions: Vec<Option<Vec<DefinitionStamp>>>,
    loaded: Vec<Option<Arc<orbit_tools::plugin::LoadedPlugin>>>,
}

impl PluginStamp {
    fn read(store: &Store, global_root: &Path) -> Result<Self, OrbitError> {
        let rows = store.read().and_then(|snapshot| snapshot.plugin().list())?;
        let files = rows
            .iter()
            .flat_map(|row| {
                [
                    FileStamp::read(&Path::new(&row.install_path).join(MANIFEST_FILE_NAME)),
                    FileStamp::read(&grants::plugin_grant_witness_path(global_root, &row.name)),
                    FileStamp::read(&build_witness::plugin_build_witness_path(
                        global_root,
                        &row.name,
                    )),
                ]
            })
            .collect();
        // One load per row: `definitions` and `loaded` must describe the same
        // on-disk state, and retaining the `Arc` avoids deep-cloning the
        // plugin (including web page byte bundles) on every stamp read.
        let mut definitions = Vec::with_capacity(rows.len());
        let mut loaded = Vec::with_capacity(rows.len());
        for row in &rows {
            let plugin = grants::verify_install_path(global_root, row)
                .ok()
                .and_then(|()| cache::load_installed_plugin(row).ok());
            // Resolve membership even for a refused contribution, so fixing
            // an invalid file or a missing literal restores admission. Read
            // bytes rather than relying on mtime/length: permission changes
            // and same-sized edits must also invalidate the surface.
            definitions.push(plugin.as_ref().map(|plugin| {
                plugin
                    .definitions
                    .activities
                    .iter()
                    .chain(&plugin.definitions.jobs)
                    .chain(&plugin.definitions.routines)
                    .chain(&plugin.definitions.auto_tasks)
                    .map(|path| DefinitionStamp {
                        path: path.clone(),
                        digest: std::fs::read(path)
                            .ok()
                            .map(|bytes| manifest_digest(&bytes)),
                    })
                    .collect()
            }));
            loaded.push(plugin);
        }
        Ok(Self {
            rows,
            files,
            definitions,
            loaded,
        })
    }
}

#[derive(PartialEq, Eq)]
struct DefinitionStamp {
    path: PathBuf,
    digest: Option<String>,
}

#[derive(PartialEq, Eq)]
pub(crate) struct FileStamp {
    link: Option<(SystemTime, u64, bool)>,
    target: Option<(SystemTime, u64)>,
}

impl FileStamp {
    pub(crate) fn read(path: &Path) -> Self {
        Self {
            link: std::fs::symlink_metadata(path).ok().and_then(|metadata| {
                Some((
                    metadata.modified().ok()?,
                    metadata.len(),
                    metadata.file_type().is_symlink(),
                ))
            }),
            target: std::fs::metadata(path)
                .ok()
                .and_then(|metadata| Some((metadata.modified().ok()?, metadata.len()))),
        }
    }
}

/// Detect database replacement without treating every audit write as a change.
#[derive(PartialEq, Eq)]
pub(crate) struct FileIdentity {
    created: Option<SystemTime>,
    #[cfg(unix)]
    device_inode: (u64, u64),
}

impl FileIdentity {
    pub(crate) fn read(path: &Path) -> Result<Self, OrbitError> {
        let metadata = std::fs::metadata(path)?;
        Ok(Self {
            created: metadata.created().ok(),
            #[cfg(unix)]
            device_inode: {
                use std::os::unix::fs::MetadataExt;
                (metadata.dev(), metadata.ino())
            },
        })
    }
}

fn ensure_cached_host<'a>(
    opener: StoreOpener,
    cached: &'a mut Option<CachedHost>,
    global_root: &Path,
) -> Result<&'a mut CachedHost, OrbitError> {
    let config_stamp = FileStamp::read(&global_root.join("config.toml"));
    if cached
        .as_ref()
        .is_none_or(|host| host.global_root != global_root || host.config_stamp != config_stamp)
    {
        // Drop the old state first: a failed config edit must not restore it.
        *cached = None;
        let config = super::global_only_config(global_root)?;
        let database_identity = FileIdentity::read(&config.persistence.audit_db)?;
        let store = opener.open_read_only(&config.persistence.audit_db)?;
        *cached = Some(CachedHost {
            global_root: global_root.to_path_buf(),
            config_stamp,
            config,
            database_identity,
            store,
            surface: None,
        });
    }
    let Some(host) = cached.as_mut() else {
        return Err(OrbitError::Store(
            "plugin discovery cache unavailable".into(),
        ));
    };
    let database_identity = FileIdentity::read(&host.config.persistence.audit_db)?;
    if host.database_identity != database_identity {
        host.surface = None;
        host.store = opener.open_read_only(&host.config.persistence.audit_db)?;
        host.database_identity = database_identity;
    }
    Ok(host)
}

/// This host's config with no workspace layered over it: `~/.orbit/config.toml`
/// alone, read via `ConfigRoots::global_only`. Every host-global plugin
/// surface (CLI groups, MCP `tools/list`, global tool execution) resolves its
/// `[plugins.<ns>]` sections and audit db path from this, never a bare
/// `BTreeMap::new()`, so a schema-required key set only in `config.toml`
/// still lets the plugin load here exactly as it does under a workspace
/// runtime (design §1, §4.7).
pub(crate) fn global_only_config(
    global_root: &Path,
) -> Result<orbit_config::ResolvedConfig, OrbitError> {
    global_only_config_with_env(&orbit_common::EnvSnapshot::capture(), global_root)
}

/// Same as [`global_only_config`], using the caller-supplied environment
/// snapshot rather than recapturing the ambient process environment.
pub(crate) fn global_only_config_with_env(
    env: &orbit_common::EnvSnapshot,
    global_root: &Path,
) -> Result<orbit_config::ResolvedConfig, OrbitError> {
    orbit_config::ResolvedConfig::load(env, &orbit_config::ConfigRoots::global_only(global_root))
}

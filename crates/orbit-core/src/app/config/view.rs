use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_home_dir;
use orbit_config::{
    CONFIG_KEY_REGISTRY, ConfigKeyDescriptor, ConfigScope, ConfigSnapshot, ConfigStore,
    ConfigValueSourceKind, EffectiveConfigValue, admit_settable_config_key, config_key_options,
    load_effective_config,
};
use serde_json::{Map, Value as JsonValue, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

use super::path::{config_layer_file, config_roots, execution_not_inherited, path_rows_json};
use super::row::{
    CREW_FIELDS, FileRowContext, built_in_values, crew_rows, effective_sections, environment_hash,
    file_sections, fnv1a_hash, not_inherited_keys, section_catalog, workspace_binding_json,
};
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::OrbitRuntime;

/// Recent `file_view` resolutions. A dashboard alternates between its two
/// file scopes, so a few slots keep both warm; the cap bounds a process
/// serving many workspaces to the resolutions it actually revisits.
static FILE_VIEW_RESOLUTIONS: Mutex<Vec<(FileViewResolutionKey, Arc<FileViewResolution>)>> =
    Mutex::new(Vec::new());

/// What one `file_view` resolution is a function of: the scope, both layer
/// files as stamped before the resolution read them, the scoped file's exact
/// bytes as opened, and the environment its defaults were admitted against.
/// The stamps are sampled first, as registry fingerprints are elsewhere, so
/// a rewrite during resolution stamps differently on the next view and
/// re-resolves instead of serving the entry beside newer bytes.
#[derive(PartialEq)]
struct FileViewResolutionKey {
    scope: &'static str,
    global_path: PathBuf,
    workspace_path: PathBuf,
    global_stamp: Option<(SystemTime, u64)>,
    workspace_stamp: Option<(SystemTime, u64)>,
    scoped_text_hash: u64,
    environment_hash: u64,
    plugin_schema_generation: u64,
}

/// The two resolutions one `file_view` needs, cached together.
struct FileViewResolution {
    snapshot: ConfigSnapshot,
    layered_values: Option<Vec<EffectiveConfigValue>>,
}

/// Surface profile for projecting [`ConfigKeyCatalog`] into JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigKeysProfile {
    /// Compact `orbit config keys` CLI shape (`{ "keys": [...] }` with `"type"`).
    Cli,
    /// Full HTTP/dashboard shape (`{ "keys": [...], "sections": [...], "crew_fields": [...] }`
    /// with `"value_type"`, `"options"`, `"section_title"`, and `"settable"`).
    Http,
}

/// One registered configuration key entry in [`ConfigKeyCatalog`].
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigKeyCatalogEntry {
    /// Dotted config key.
    pub key: &'static str,
    /// Value type label (`string`, `integer`, `boolean`, ...).
    pub value_type: &'static str,
    /// Valid choices for enum keys; empty otherwise.
    pub options: Vec<&'static str>,
    /// Section token (`machine`, `delivery`, ...).
    pub section: &'static str,
    /// Section heading (`Machine (machine.*)`, ...).
    pub section_title: &'static str,
    /// Short one-line description.
    pub description: &'static str,
    /// Optional extended detail text.
    pub detail: Option<&'static str>,
    /// JSON representation of accepted values (`null` when unconstrained).
    pub allowed: JsonValue,
    /// One-line summary of accepted values for human tables (`None` when unconstrained).
    pub allowed_summary: Option<String>,
    /// Whether `orbit config set` accepts this key.
    pub settable: bool,
}

impl ConfigKeyCatalogEntry {
    fn from_descriptor(descriptor: &ConfigKeyDescriptor) -> Self {
        Self {
            key: descriptor.key,
            value_type: descriptor.value_type,
            options: config_key_options(descriptor.key),
            section: descriptor.section.token(),
            section_title: descriptor.section.title(),
            description: descriptor.description,
            detail: descriptor.detail,
            allowed: descriptor.allowed.to_json(),
            allowed_summary: descriptor.allowed.summary(),
            settable: admit_settable_config_key(descriptor.key).is_ok(),
        }
    }

    /// Project this entry into the JSON shape required by `profile`.
    pub fn to_json(&self, profile: ConfigKeysProfile) -> JsonValue {
        let mut entry = Map::new();
        entry.insert("key".to_string(), json!(self.key));
        match profile {
            ConfigKeysProfile::Cli => {
                entry.insert("type".to_string(), json!(self.value_type));
            }
            ConfigKeysProfile::Http => {
                entry.insert("value_type".to_string(), json!(self.value_type));
                entry.insert("options".to_string(), json!(self.options));
            }
        }
        entry.insert("section".to_string(), json!(self.section));
        if profile == ConfigKeysProfile::Http {
            entry.insert("section_title".to_string(), json!(self.section_title));
        }
        entry.insert("description".to_string(), json!(self.description));
        entry.insert("detail".to_string(), json!(self.detail));
        entry.insert("allowed".to_string(), self.allowed.clone());
        if profile == ConfigKeysProfile::Http {
            entry.insert("settable".to_string(), json!(self.settable));
        }
        JsonValue::Object(entry)
    }
}

/// Static configuration key catalog shared by `orbit config keys` (CLI) and
/// `GET /api/config/keys` (HTTP).
#[derive(Debug)]
pub struct ConfigKeyCatalog {
    entries: Vec<ConfigKeyCatalogEntry>,
    cli_json: OnceLock<JsonValue>,
    http_json: OnceLock<JsonValue>,
}

impl ConfigKeyCatalog {
    /// Registered configuration keys in registry order.
    pub fn entries(&self) -> &[ConfigKeyCatalogEntry] {
        &self.entries
    }

    /// Projected JSON document for the requested surface profile.
    pub fn json(&self, profile: ConfigKeysProfile) -> &JsonValue {
        match profile {
            ConfigKeysProfile::Cli => self.cli_json.get_or_init(|| self.build_json(profile)),
            ConfigKeysProfile::Http => self.http_json.get_or_init(|| self.build_json(profile)),
        }
    }

    fn build_json(&self, profile: ConfigKeysProfile) -> JsonValue {
        let keys = self
            .entries
            .iter()
            .map(|entry| entry.to_json(profile))
            .collect::<Vec<_>>();
        match profile {
            ConfigKeysProfile::Cli => json!({ "keys": keys }),
            ConfigKeysProfile::Http => json!({
                "keys": keys,
                "sections": section_catalog(),
                "crew_fields": CREW_FIELDS,
            }),
        }
    }
}

/// Parse the `scope` a caller selects for a file view or a write.
pub fn parse_config_scope(raw: &str) -> Option<ConfigScope> {
    match raw.trim() {
        "global" => Some(ConfigScope::Global),
        "workspace" => Some(ConfigScope::Workspace),
        _ => None,
    }
}

/// The layered view: sections with their rows, the layer paths, the workspace
/// registry binding, resolved paths, and the crew table.
pub fn effective_view(runtime: &OrbitRuntime) -> Result<JsonValue, OrbitError> {
    let effective = load_effective_config(
        runtime.execution_env_policy().process_env(),
        &config_roots(runtime.base()),
    )?;
    let values = effective.values();
    let global_file = config_layer_file(&runtime.global_root())?;
    let workspace_file = config_layer_file(&runtime.shared_root())?;
    let workspace_file_exists = workspace_file.exists;
    let execution_not_inherited = execution_not_inherited(runtime.base(), &workspace_file);

    let sections = effective_sections(values);
    Ok(json!({
        "scope": "effective",
        "layers": {
            "built_in": {"label": ConfigValueSourceKind::BuiltIn.label()},
            "global": global_file.json(),
            "workspace": workspace_file.json(),
            // The security exception is only in force once a workspace file
            // sets policy; before that, global values still apply and warning
            // about them would be wrong.
            "execution_not_inherited": execution_not_inherited,
            "not_inherited_keys": not_inherited_keys(values),
        },
        "workspace_binding": workspace_binding_json(runtime.base(), values),
        "sections": sections,
        "crews": crew_rows(runtime.host(), values),
        "crews_enumerated": true,
        "crew_purposes": super::purpose::crew_purposes_view(values),
        "paths": path_rows_json(runtime.base(), None),
        "crew_fields": CREW_FIELDS,
        "write_scope_default": ConfigScope::Workspace.label(),
        "workspace_file_exists": workspace_file_exists,
        // The runtime may have been opened before the last config write, so
        // the review switches resolve from the files this view just read.
        "review": crate::app::review::review_switches_view(
            runtime,
            &orbit_config::ResolvedConfig::load(
                runtime.execution_env_policy().process_env(),
                &config_roots(runtime.base()),
            )?
            .operation,
            chrono::Utc::now(),
        ),
    }))
}

/// One physical file's settings and defaults, mirroring `orbit config show
/// --scope global|workspace`. Workspace crew references use layered crew
/// definitions, while displayed settings retain their scoped values.
///
/// Rows the file sets also say how they sit in the layered config: a
/// workspace row's fallback and whether it restates the global or built-in
/// value, a global row's reach into the bound workspace. Those facts need
/// both layers to load; when they do not, they are null and the file itself
/// still renders, so a broken layer stays repairable from here.
pub fn file_view(runtime: &Base, scope: ConfigScope) -> Result<JsonValue, OrbitError> {
    let global_file = config_layer_file(&runtime.global_root())?;
    let workspace_file = config_layer_file(&runtime.shared_root())?;
    let file = match scope {
        ConfigScope::Global => &global_file,
        ConfigScope::Workspace => &workspace_file,
    };
    let file_error = |error| match error {
        OrbitError::InvalidInput(reason) => OrbitError::InvalidInput(format!(
            "config file '{}': {reason}",
            redact_home_dir(&file.path.display().to_string())
        )),
        other => other,
    };
    let store = ConfigStore::open(
        runtime.execution_env_policy().process_env(),
        scope,
        file.path.clone(),
    )
    .map_err(file_error)?;
    // Both resolutions below re-read and re-admit the same two files on every
    // view. Their result is a pure function of the layer files, the roots,
    // the scope, the environment and the registered plugin contracts, so it
    // is cached under exactly those inputs; any edit re-resolves before it
    // can be shown.
    let environment_hash = environment_hash(runtime.execution_env_policy().process_env());
    let resolution_key = FileViewResolutionKey {
        scope: scope.label(),
        global_path: global_file.path.clone(),
        workspace_path: workspace_file.path.clone(),
        global_stamp: file_stamp(&global_file.path),
        workspace_stamp: file_stamp(&workspace_file.path),
        scoped_text_hash: fnv1a_hash(store.raw_text().as_bytes()),
        environment_hash,
        plugin_schema_generation: orbit_config::plugin_config_schema_generation(),
    };
    let resolution = match cached_resolution(&resolution_key) {
        Some(resolution) => resolution,
        None => {
            let snapshot = store
                .snapshot_with_global(&runtime.global_root())
                .map_err(file_error)?;
            let layered_values = match load_effective_config(
                runtime.execution_env_policy().process_env(),
                &config_roots(runtime),
            ) {
                Ok(layered) => Some(layered.values().to_vec()),
                Err(error) => {
                    tracing::warn!(%error, "layered config unavailable; file view omits fallback and reach");
                    None
                }
            };
            let resolution = Arc::new(FileViewResolution {
                snapshot,
                layered_values,
            });
            store_resolution(resolution_key, Arc::clone(&resolution));
            resolution
        }
    };
    let settings = resolution.snapshot.all_values();
    let context = FileRowContext {
        store: &store,
        layer: match scope {
            ConfigScope::Workspace if runtime.shared_root() != runtime.global_root() => {
                ConfigValueSourceKind::Workspace
            }
            _ => ConfigValueSourceKind::Global,
        },
        layered: resolution.layered_values.as_deref(),
        built_in: built_in_values(environment_hash),
    };
    let sections = file_sections(&context, &settings);

    // Reuse the bytes `ConfigStore::open` already read through the no-follow
    // opener. A second `read_to_string` of the joined path would follow a
    // leaf swapped for a symlink after the exists probe, and swallowing its
    // error as empty text would render a failure as "(empty file)". A
    // missing leaf opens as empty text; a refused or unreadable leaf is
    // already an error from `ConfigStore::open` above.
    let text = store.raw_text().to_owned();
    let mut view = json!({
        "scope": scope.label(),
        "text": text,
        "file": file.json(),
        "layers": {
            "built_in": {"label": ConfigValueSourceKind::BuiltIn.label()},
            "global": global_file.json(),
            "workspace": workspace_file.json(),
            "execution_not_inherited": execution_not_inherited(runtime, &workspace_file),
            "not_inherited_keys": JsonValue::Array(Vec::new()),
        },
        "workspace_binding": JsonValue::Null,
        "sections": JsonValue::Null,
        // Crew tables are not registry keys, so a single-file snapshot cannot
        // build crew rows; the effective view is where crews are shown.
        // `crews_enumerated: false` says so, and `crew_tables` names the
        // tables this file defines, so an empty `crews` never reads as "no
        // crew is defined".
        "crews": JsonValue::Array(Vec::new()),
        "crews_enumerated": false,
        "crew_tables": store.crew_table_names(),
        "paths": path_rows_json(runtime, Some(store.path())),
        "crew_fields": CREW_FIELDS,
        "write_scope_default": scope.label(),
        "workspace_file_exists": workspace_file.exists,
    });
    // `json!` copies the values it is given, and the sections tree is the
    // largest part of this view, so it is moved in after the literal is built.
    view["sections"] = sections;
    Ok(view)
}

/// The `orbit config keys` reference: every registered key with its write
/// availability, type, section, description, and accepted choices.
///
/// Every field comes from the compiled-in registry, so the catalog is built
/// once per process and each profile projects from the same entries.
pub fn key_catalog() -> &'static ConfigKeyCatalog {
    static CATALOG: OnceLock<ConfigKeyCatalog> = OnceLock::new();
    CATALOG.get_or_init(|| ConfigKeyCatalog {
        entries: CONFIG_KEY_REGISTRY
            .iter()
            .map(ConfigKeyCatalogEntry::from_descriptor)
            .collect(),
        cli_json: OnceLock::new(),
        http_json: OnceLock::new(),
    })
}

/// The layered value of one key before a write, so the audit record can name
/// what the edit replaced.
pub(super) fn effective_value(runtime: &Base, key: &str) -> Result<JsonValue, OrbitError> {
    Ok(
        load_effective_config(runtime.env(), &config_roots(runtime))?
            .value_for(key)
            .unwrap_or(JsonValue::Null),
    )
}

fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

fn cached_resolution(key: &FileViewResolutionKey) -> Option<Arc<FileViewResolution>> {
    FILE_VIEW_RESOLUTIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|(cached_key, _)| cached_key == key)
        .map(|(_, resolution)| Arc::clone(resolution))
}

fn store_resolution(key: FileViewResolutionKey, resolution: Arc<FileViewResolution>) {
    let mut cache = FILE_VIEW_RESOLUTIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    cache.retain(|(cached_key, _)| cached_key != &key);
    cache.push((key, resolution));
    if cache.len() > 4 {
        cache.remove(0);
    }
}

/// The layered value of one crew, as the object its row renders.
pub(super) fn crew_value(runtime: &Host, name: &str) -> Result<JsonValue, OrbitError> {
    let effective = load_effective_config(
        runtime.base().execution_env_policy().process_env(),
        &config_roots(runtime.base()),
    )?;
    Ok(crew_rows(runtime, effective.values())
        .into_iter()
        .find(|crew| crew["name"] == json!(name))
        .unwrap_or(JsonValue::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_catalog_cli_and_http_profiles_share_underlying_key_list() {
        let catalog = key_catalog();
        let entries = catalog.entries();
        assert!(!entries.is_empty());

        let cli = catalog.json(ConfigKeysProfile::Cli);
        let http = catalog.json(ConfigKeysProfile::Http);

        assert_eq!(
            cli.as_object()
                .expect("cli catalog object")
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["keys"]
        );
        assert_eq!(
            http.as_object()
                .expect("http catalog object")
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["keys", "sections", "crew_fields"]
        );

        let cli_keys = cli["keys"].as_array().expect("cli keys array");
        let http_keys = http["keys"].as_array().expect("http keys array");
        assert_eq!(cli_keys.len(), entries.len());
        assert_eq!(http_keys.len(), entries.len());

        for (entry, (cli_entry, http_entry)) in
            entries.iter().zip(cli_keys.iter().zip(http_keys.iter()))
        {
            assert_eq!(cli_entry["key"], entry.key);
            assert_eq!(http_entry["key"], entry.key);

            assert_eq!(cli_entry["type"], entry.value_type);
            assert!(cli_entry.get("value_type").is_none());
            assert!(cli_entry.get("options").is_none());
            assert!(cli_entry.get("section_title").is_none());
            assert!(cli_entry.get("settable").is_none());

            assert_eq!(http_entry["value_type"], entry.value_type);
            assert!(http_entry.get("type").is_none());
            assert_eq!(http_entry["options"], json!(entry.options));
            assert_eq!(http_entry["section_title"], entry.section_title);
            assert_eq!(http_entry["settable"], entry.settable);

            for shared in ["section", "description", "detail", "allowed"] {
                assert_eq!(
                    cli_entry[shared], http_entry[shared],
                    "shared field {shared} diverged for {}",
                    entry.key
                );
            }
        }
    }
}

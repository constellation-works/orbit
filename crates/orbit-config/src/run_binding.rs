//! `[run_bindings.<id>]`: owner-protected run binding definitions (design
//! `docs/design/plugins/2_design.md` §4.2, "Run bindings").
//!
//! The global document names opaque roles. Only a protected snapshot under
//! the owner root supplies their content, never merged plugin settings.

use orbit_common::OrbitError;
use orbit_common::RunBindingRefusalCode;
use orbit_common::protocol::tool_input::parse_duration_seconds;
use orbit_common::security::redaction::redact_home_dir;
use orbit_types::workflow::{
    RunBindingDeclaration, RunBindingDefinition, RunBindingDispatcher, validate_run_binding_id,
};
use std::collections::BTreeMap;
use std::path::Path;

use crate::config_document::invalid_runtime_config;
use crate::config_toml::read_config_toml;

/// The table's key in `config.toml`.
pub const RUN_BINDINGS_KEY: &str = "run_bindings";

/// The fields one `[run_bindings.<id>]` entry admits.
const RUN_BINDING_FIELDS: &[&str] = &[
    "workspace",
    "plugin",
    "subject",
    "role",
    "mandate",
    "ttl",
    "dispatchers",
    "tools",
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct RunBindingEntry {
    plugin: String,
    /// `None` while the role definition the entry names is not declared.
    definition: Option<RunBindingDefinition>,
}

/// The owner's declared run bindings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunBindings {
    entries: BTreeMap<String, RunBindingEntry>,
}

impl RunBindings {
    /// Admit the global document's `[run_bindings]`, resolving each entry's
    /// role definition from protected owner storage.
    pub fn from_global_document(document: &toml::Value, path: &Path) -> Result<Self, OrbitError> {
        let Some(table) = document.get(RUN_BINDINGS_KEY) else {
            return Ok(Self::default());
        };
        let table = table.as_table().ok_or_else(|| {
            invalid_runtime_config(path, format!("[{RUN_BINDINGS_KEY}] must be a table"))
        })?;
        let mut entries = BTreeMap::new();
        let mut snapshots = BTreeMap::new();
        for (id, entry) in table {
            let declaration =
                admit_entry(id, entry).map_err(|detail| invalid_runtime_config(path, detail))?;
            let plugin = &declaration.plugin;
            if !snapshots.contains_key(plugin) {
                snapshots.insert(plugin.clone(), read_roles(path, plugin)?);
            }
            let definition = snapshots
                .get(plugin)
                .and_then(Option::as_ref)
                .and_then(|document| document.get("roles"))
                .and_then(|roles| roles.get(&declaration.role))
                .map(role_definition)
                .transpose()?
                .map(|role| RunBindingDefinition::new(declaration.clone(), &role))
                .transpose()
                .map_err(|detail| invalid_runtime_config(path, detail))?;
            entries.insert(
                id.clone(),
                RunBindingEntry {
                    plugin: declaration.plugin,
                    definition,
                },
            );
        }
        Ok(Self { entries })
    }

    /// The definition of `id`, refused with `run_binding_unknown` when the
    /// owner declares no such binding and `run_binding_missing` when the role
    /// definition it names is not declared.
    pub fn resolve(&self, id: &str) -> Result<&RunBindingDefinition, OrbitError> {
        let entry = self.entries.get(id).ok_or_else(|| {
            OrbitError::run_binding_refused(
                RunBindingRefusalCode::Unknown,
                format!("the owner's global config declares no run binding '{id}'"),
            )
        })?;
        entry.definition.as_ref().ok_or_else(|| {
            OrbitError::run_binding_refused(
                RunBindingRefusalCode::Missing,
                format!(
                    "run binding '{id}' names a role with no definition under \
                     protected/{}/roles.toml",
                    entry.plugin
                ),
            )
        })
    }

    /// The current definition of `id`, or `None` when it is no longer
    /// declared or its role definition is gone.
    pub fn current(&self, id: &str) -> Option<&RunBindingDefinition> {
        self.entries
            .get(id)
            .and_then(|entry| entry.definition.as_ref())
    }

    /// Whether any binding names `plugin`.
    pub fn names_plugin(&self, plugin: &str) -> bool {
        self.entries.values().any(|entry| entry.plugin == plugin)
    }

    /// Whether no binding is declared.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Read `[run_bindings]` from the global `config.toml` under `global_root`.
/// A missing file declares none.
pub fn load_run_bindings(global_root: &Path) -> Result<RunBindings, OrbitError> {
    let path = global_root.join("config.toml");
    match read_config_toml(&path)? {
        Some(document) => RunBindings::from_global_document(&document, &path),
        None => Ok(RunBindings::default()),
    }
}

/// Refuse `[run_bindings]` in a workspace `config.toml`, and a workspace
/// `[plugins.<ns>.roles]` for any plugin a global binding names.
pub(crate) fn reject_workspace_run_bindings(
    global: Option<&toml::Value>,
    workspace: &toml::Value,
    path: &Path,
) -> Result<(), OrbitError> {
    let display = || redact_home_dir(&path.display().to_string());
    if workspace.get(RUN_BINDINGS_KEY).is_some() {
        return Err(OrbitError::InvalidInput(format!(
            "[{RUN_BINDINGS_KEY}] is not a workspace setting: remove it from '{}'. Run bindings \
             are owner-protected and live only in protected owner storage",
            display()
        )));
    }
    let Some(bindings) = global
        .and_then(|global| global.get(RUN_BINDINGS_KEY))
        .and_then(toml::Value::as_table)
    else {
        return Ok(());
    };
    let Some(plugins) = workspace.get("plugins").and_then(toml::Value::as_table) else {
        return Ok(());
    };
    for entry in bindings.values() {
        let Some(plugin) = entry.get("plugin").and_then(toml::Value::as_str) else {
            continue;
        };
        if plugins
            .get(plugin)
            .and_then(|section| section.get("roles"))
            .is_some()
        {
            return Err(OrbitError::InvalidInput(format!(
                "[plugins.{plugin}.roles] is not a workspace setting: remove it from '{}'. A \
                 global run binding names plugin '{plugin}', so its role definitions live only \
                 in protected owner storage",
                display()
            )));
        }
    }
    Ok(())
}

/// One entry's declaration, or why it is refused.
fn admit_entry(id: &str, entry: &toml::Value) -> Result<RunBindingDeclaration, String> {
    validate_run_binding_id(id)?;
    let table = entry
        .as_table()
        .ok_or_else(|| format!("[{RUN_BINDINGS_KEY}.{id}] must be a table"))?;
    if let Some(unknown) = table
        .keys()
        .find(|key| !RUN_BINDING_FIELDS.contains(&key.as_str()))
    {
        return Err(format!(
            "unknown key '{RUN_BINDINGS_KEY}.{id}.{unknown}'; expected one of: {}",
            RUN_BINDING_FIELDS.join(", ")
        ));
    }
    let string = |field: &str| -> Result<String, String> {
        table
            .get(field)
            .and_then(toml::Value::as_str)
            .map(ToOwned::to_owned)
            .ok_or_else(|| format!("{RUN_BINDINGS_KEY}.{id}.{field} must be set to a string"))
    };
    let ttl = string("ttl")?;
    let ttl_seconds = parse_duration_seconds(&ttl)
        .map_err(|error| format!("{RUN_BINDINGS_KEY}.{id}.ttl: {error}"))?;
    let dispatchers = table
        .get("dispatchers")
        .and_then(toml::Value::as_array)
        .ok_or_else(|| format!("{RUN_BINDINGS_KEY}.{id}.dispatchers must be an array of strings"))?
        .iter()
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| {
                    format!("{RUN_BINDINGS_KEY}.{id}.dispatchers must be an array of strings")
                })
                .and_then(|raw| {
                    RunBindingDispatcher::parse(raw)
                        .map_err(|error| format!("{RUN_BINDINGS_KEY}.{id}.dispatchers: {error}"))
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let declaration = RunBindingDeclaration {
        id: id.to_string(),
        workspace: string("workspace")?,
        plugin: string("plugin")?,
        subject: string("subject")?,
        role: string("role")?,
        mandate: string("mandate")?,
        ttl_seconds,
        dispatchers,
        tools: table
            .get("tools")
            .map(|v| {
                v.clone().try_into::<Vec<String>>().map_err(|_| {
                    format!("{RUN_BINDINGS_KEY}.{id}.tools must be an array of tool names")
                })
            })
            .transpose()?,
    };
    // Shape is checked here, so a malformed entry fails the load even while
    // its role definition is missing.
    RunBindingDefinition::new(declaration.clone(), &serde_json::Value::Null)?;
    Ok(declaration)
}

fn invalid_role() -> OrbitError {
    OrbitError::run_binding_refused(
        RunBindingRefusalCode::Missing,
        "protected role is malformed or unavailable",
    )
}

/// Only fixed descendants of the owner's global root are eligible. Never
/// forward paths or parser diagnostics containing the protected document.
fn read_roles(config: &Path, plugin: &str) -> Result<Option<toml::Value>, OrbitError> {
    use std::io::Read;
    let root = config.parent().ok_or_else(invalid_role)?;
    if !root.is_absolute()
        || root
            .components()
            .any(|part| part == std::path::Component::ParentDir)
        || !orbit_types::plugin::is_valid_namespace(plugin)
    {
        return Err(invalid_role());
    }
    let root = root.canonicalize().map_err(|_| invalid_role())?;
    let mut path = root.clone();
    let check = |metadata: &std::fs::Metadata| -> Result<(), OrbitError> {
        if metadata.is_symlink()
            || !orbit_common::security::operator_env::owner_controlled(metadata)
        {
            return Err(invalid_role());
        }
        Ok(())
    };
    check(&root.metadata().map_err(|_| invalid_role())?)?;
    for part in ["protected", plugin, "roles.toml"] {
        path.push(part);
        if !path.starts_with(&root) {
            return Err(invalid_role());
        }
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(invalid_role()),
        };
        check(&metadata)?;
    }
    let file = orbit_common::fs::open_read_only_no_follow(&path).map_err(|_| invalid_role())?;
    let metadata = file.metadata().map_err(|_| invalid_role())?;
    check(&metadata)?;
    if !metadata.is_file() {
        return Err(invalid_role());
    }
    let mut raw = String::new();
    file.take(1_048_577)
        .read_to_string(&mut raw)
        .map_err(|_| invalid_role())?;
    if raw.len() > 1_048_576 {
        return Err(invalid_role());
    }
    toml::from_str(&raw).map(Some).map_err(|_| invalid_role())
}

fn role_definition(value: &toml::Value) -> Result<serde_json::Value, OrbitError> {
    fn supported(value: &toml::Value) -> bool {
        match value {
            toml::Value::Datetime(_) => false,
            toml::Value::Float(number) => number.is_finite(),
            toml::Value::Table(fields) => fields.values().all(supported),
            toml::Value::Array(items) => items.iter().all(supported),
            _ => true,
        }
    }
    if !value.is_table() || !supported(value) {
        return Err(invalid_role());
    }
    serde_json::to_value(value).map_err(|_| invalid_role())
}

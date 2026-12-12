//! `[run_bindings.<id>]`: owner-protected run binding definitions (design
//! `docs/design/plugins/2_design.md` §4.2, "Run bindings").
//!
//! The table is read from the global `config.toml` alone. A workspace file
//! that supplies it is refused at load, and so is a workspace
//! `[plugins.<ns>.roles]` for a plugin a global binding names: the role
//! definitions a revision digests are the owner's, and a checkout must not be
//! able to shadow them in the plugin's effective config.
//!
//! Every string is opaque to Orbit. It validates shape and computes each
//! binding's revision over the entry and the role definition it names, read
//! from the global `[plugins.<plugin>.roles.<role>]`.

use orbit_common::OrbitError;
use orbit_common::protocol::tool_input::parse_duration_seconds;
use orbit_common::security::redaction::redact_home_dir;
use orbit_common::RunBindingRefusalCode;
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
];

/// The owner's declared run bindings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunBindings {
    entries: BTreeMap<String, RunBindingEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RunBindingEntry {
    plugin: String,
    /// `None` while the role definition the entry names is not declared.
    definition: Option<RunBindingDefinition>,
}

impl RunBindings {
    /// Admit the global document's `[run_bindings]`, resolving each entry's
    /// role definition from the same document.
    pub fn from_global_document(document: &toml::Value, path: &Path) -> Result<Self, OrbitError> {
        let Some(table) = document.get(RUN_BINDINGS_KEY) else {
            return Ok(Self::default());
        };
        let table = table.as_table().ok_or_else(|| {
            invalid_runtime_config(path, format!("[{RUN_BINDINGS_KEY}] must be a table"))
        })?;
        let mut entries = BTreeMap::new();
        for (id, entry) in table {
            let declaration = admit_entry(id, entry)
                .map_err(|detail| invalid_runtime_config(path, detail))?;
            let definition = role_definition(document, &declaration.plugin, &declaration.role)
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
                     [plugins.{}.roles] in the global config",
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
             are owner-protected and live only in the global config.toml",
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
                 in the global config.toml",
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
        .ok_or_else(|| {
            format!("{RUN_BINDINGS_KEY}.{id}.dispatchers must be an array of strings")
        })?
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
    };
    // Shape is checked here, so a malformed entry fails the load even while
    // its role definition is missing.
    RunBindingDefinition::new(declaration.clone(), &serde_json::Value::Null)?;
    Ok(declaration)
}

/// The global `[plugins.<plugin>.roles.<role>]` as JSON, when declared.
fn role_definition(document: &toml::Value, plugin: &str, role: &str) -> Option<serde_json::Value> {
    let value = document
        .get("plugins")?
        .get(plugin)?
        .get("roles")?
        .get(role)?;
    serde_json::to_value(value).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLOBAL: &str = r#"
[run_bindings.governor]
workspace = "ws_orbit"
plugin = "polity"
subject = "ws_orbit/governor"
role = "governor"
mandate = "steward"
ttl = "8h"
dispatchers = ["operator", "routine:polity-cycle"]

[plugins.polity.roles.governor]
may = ["convene", "vote"]
"#;

    fn document(raw: &str) -> toml::Value {
        toml::from_str(raw).unwrap()
    }

    #[test]
    fn global_entry_resolves_with_role_digest() {
        let bindings =
            RunBindings::from_global_document(&document(GLOBAL), Path::new("config.toml")).unwrap();
        let definition = bindings.resolve("governor").unwrap();
        assert_eq!(definition.declaration().ttl_seconds, 8 * 3600);
        assert!(definition.admits(&RunBindingDispatcher::Operator));
        assert!(definition.admits(&RunBindingDispatcher::Routine("polity-cycle".into())));
        assert!(!definition.admits(&RunBindingDispatcher::Job("polity-cycle".into())));
        assert!(bindings.names_plugin("polity"));

        let changed = GLOBAL.replace("\"convene\", \"vote\"", "\"vote\"");
        let changed =
            RunBindings::from_global_document(&document(&changed), Path::new("config.toml"))
                .unwrap();
        assert_ne!(
            changed.resolve("governor").unwrap().revision(),
            definition.revision()
        );
    }

    #[test]
    fn unknown_and_role_missing_bindings_are_typed_refusals() {
        let bindings =
            RunBindings::from_global_document(&document(GLOBAL), Path::new("config.toml")).unwrap();
        let unknown = bindings.resolve("chair").unwrap_err();
        assert!(matches!(
            unknown,
            OrbitError::RunBindingRefused {
                code: RunBindingRefusalCode::Unknown,
                ..
            }
        ));
        let without_role = GLOBAL.replace("[plugins.polity.roles.governor]", "[plugins.polity]");
        let bindings =
            RunBindings::from_global_document(&document(&without_role), Path::new("config.toml"))
                .unwrap();
        assert!(bindings.current("governor").is_none());
        assert!(matches!(
            bindings.resolve("governor").unwrap_err(),
            OrbitError::RunBindingRefused {
                code: RunBindingRefusalCode::Missing,
                ..
            }
        ));
    }

    #[test]
    fn malformed_entries_fail_the_load() {
        for broken in [
            GLOBAL.replace("ttl = \"8h\"", "ttl = \"8\""),
            GLOBAL.replace("\"operator\", ", "\"agent\", "),
            GLOBAL.replace("mandate = \"steward\"", "mandate = \"\""),
            GLOBAL.replace("mandate = \"steward\"", "mandate = \"steward\"\nscope = \"all\""),
            GLOBAL.replace("plugin = \"polity\"", "plugin = \"Polity\""),
        ] {
            assert!(
                RunBindings::from_global_document(&document(&broken), Path::new("config.toml"))
                    .is_err(),
                "{broken}"
            );
        }
    }

    #[test]
    fn workspace_cannot_supply_bindings_or_shadow_bound_roles() {
        let global = document(GLOBAL);
        let path = Path::new(".orbit/config.toml");
        let supplies = document(
            "[run_bindings.governor]\nworkspace = \"ws_orbit\"\nplugin = \"polity\"\n",
        );
        assert!(reject_workspace_run_bindings(Some(&global), &supplies, path).is_err());
        assert!(reject_workspace_run_bindings(None, &supplies, path).is_err());
        let shadows = document("[plugins.polity.roles.governor]\nmay = [\"everything\"]\n");
        assert!(reject_workspace_run_bindings(Some(&global), &shadows, path).is_err());
        let unrelated = document("[plugins.polity]\nlabel = \"x\"\n[plugins.graph.roles.a]\nx = 1\n");
        assert!(reject_workspace_run_bindings(Some(&global), &unrelated, path).is_ok());
    }
}

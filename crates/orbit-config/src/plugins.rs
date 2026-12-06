//! `[plugins.<ns>]`: dynamically named configuration sections owned by
//! installed plugins (design `docs/design/plugins/2_design.md` §1).
//!
//! The shape mirrors `[crews.<name>]`: the keys are not known at compile time,
//! so they are not registry rows, but a live `plugins.<ns>.<key>` is
//! addressable by `orbit config get`/`set` and layers workspace-over-global
//! like any other table.
//!
//! What *is* declared lives in the plugin's own JSON Schema, which this crate
//! cannot read: plugin installs are host-local state owned by `orbit-core`.
//! Core registers the schemas of the plugins a runtime loaded, and admission
//! consults that registry. A process that never opened a runtime therefore
//! admits a well-formed `plugins.<ns>.<key>` structurally — it has no basis to
//! claim the key is misspelled — while refusing to *fail* on an unknown
//! section, which is what keeps a workspace that pins a plugin this host has
//! not installed loadable (§3).

use jsonschema::error::ValidationErrorKind;
use jsonschema::{Draft, Validator};
use orbit_common::OrbitError;
use serde_json::Value as JsonValue;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

/// Dotted prefix of the plugin configuration table.
const PLUGIN_CONFIG_PREFIX: &str = "plugins";

/// How many registrations have been applied in this process. Resolution
/// results admit against the registered contracts, so a cache of resolved
/// values keys on this count: a re-registered (upgraded) contract
/// re-resolves instead of serving values admitted against its predecessor.
static SCHEMA_GENERATION: AtomicU64 = AtomicU64::new(0);

/// One installed plugin's configuration contract.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginConfigSchema {
    /// The plugin's namespace, which is also its config table name.
    pub namespace: String,
    /// `spec.config.schema`, when the manifest declares one.
    pub schema: Option<JsonValue>,
    /// `spec.config.defaults`, applied under any configured value.
    pub defaults: BTreeMap<String, JsonValue>,
}

impl PluginConfigSchema {
    /// Named top-level properties and manifest defaults, sorted for suggestions.
    ///
    /// This is not an exhaustive allowlist: open schemas, patterns and schema
    /// combinators may admit other keys.
    pub fn declared_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .schema
            .as_ref()
            .and_then(|schema| schema.get("properties"))
            .and_then(JsonValue::as_object)
            .map(|properties| properties.keys().cloned().collect())
            .unwrap_or_default();
        for key in self.defaults.keys() {
            if !keys.contains(key) {
                keys.push(key.clone());
            }
        }
        keys.sort();
        keys
    }

    fn forbids_key(&self, key: &str) -> Result<bool, String> {
        let Some(schema) = &self.schema else {
            return Ok(false);
        };
        if schema == &JsonValue::Bool(false) {
            return Ok(true);
        }
        let compiled = compile_schema(schema).map_err(|error| {
            format!(
                "plugin '{}' declares a config schema that does not compile: {error}",
                self.namespace
            )
        })?;
        let probe = serde_json::json!({ key: null });
        let mut errors = compiled.iter_errors(&probe);
        // Only an unconditional object closure can prove a name forbidden
        // without its value or the rest of the section. Ignore type, required,
        // and branch-selection failures of this deliberately partial probe;
        // writes validate the entire effective section with the original schema.
        Ok(errors.any(|error| {
            if !error.instance_path().is_empty() {
                return false;
            }
            // The evaluation path keeps each reference's call site. A
            // reference and an allOf child always apply; a then/else or
            // alternative branch may depend on values missing from the probe
            // and cannot justify refusing a key.
            let mut path = error
                .evaluation_path()
                .iter()
                .map(|segment| segment.to_string());
            loop {
                match path.next().as_deref() {
                    Some("$ref" | "$dynamicRef" | "$recursiveRef") => {}
                    Some("allOf") => {
                        if !path
                            .next()
                            .is_some_and(|index| index.parse::<usize>().is_ok())
                        {
                            return false;
                        }
                    }
                    Some("additionalProperties") if path.next().is_none() => {
                        break;
                    }
                    _ => return false,
                }
            }
            match error.kind() {
                ValidationErrorKind::AdditionalProperties { unexpected } => {
                    unexpected.iter().any(|unexpected| unexpected == key)
                }
                // The validator uses FalseSchema for additionalProperties:
                // false when neither properties nor patterns is present.
                ValidationErrorKind::FalseSchema => true,
                _ => false,
            }
        }))
    }

    /// Configured values layered over the manifest defaults.
    pub fn with_defaults(&self, configured: Option<&JsonValue>) -> JsonValue {
        let mut merged = serde_json::Map::new();
        for (key, value) in &self.defaults {
            merged.insert(key.clone(), value.clone());
        }
        if let Some(configured) = configured.and_then(JsonValue::as_object) {
            for (key, value) in configured {
                merged.insert(key.clone(), value.clone());
            }
        }
        JsonValue::Object(merged)
    }

    /// Check one `[plugins.<ns>]` section against the plugin's schema.
    ///
    /// The message names the offending key, because that is the edit the
    /// operator has to make.
    pub fn validate_section(&self, section: &JsonValue) -> Result<(), String> {
        let Some(schema) = &self.schema else {
            return Ok(());
        };
        let compiled = compile_schema(schema).map_err(|error| {
            format!(
                "plugin '{}' declares a config schema that does not compile: {error}",
                self.namespace
            )
        })?;
        let details = compiled
            .iter_errors(section)
            .map(|error| {
                let pointer = error.instance_path().to_string();
                let key = pointer.trim_start_matches('/').replace('/', ".");
                if key.is_empty() {
                    format!("[plugins.{}]: {error}", self.namespace)
                } else {
                    format!("plugins.{}.{key}: {error}", self.namespace)
                }
            })
            .collect::<Vec<_>>();
        if details.is_empty() {
            return Ok(());
        }
        Err(details.join("; "))
    }
}

/// One live field on a plugin section, as `orbit config get`/`set` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PluginFieldKey<'a> {
    /// Namespace between `plugins.` and the key.
    pub namespace: &'a str,
    /// A key in the plugin's configuration table.
    pub key: &'a str,
}

fn registry() -> &'static RwLock<BTreeMap<String, PluginConfigSchema>> {
    static REGISTRY: OnceLock<RwLock<BTreeMap<String, PluginConfigSchema>>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(BTreeMap::new()))
}

/// Publish the config contracts of the plugins a runtime loaded.
///
/// Registration is additive per namespace: a process may hold several
/// runtimes at once (the scheduler tick opens one per registered workspace),
/// and one of them loading no plugins must not erase what another published.
/// Re-registering a namespace replaces its contract, which is how an upgraded
/// plugin's schema takes effect.
pub fn register_plugin_config_schemas(schemas: Vec<PluginConfigSchema>) {
    if schemas.is_empty() {
        return;
    }
    if let Ok(mut registry) = registry().write() {
        for schema in schemas {
            registry.insert(schema.namespace.clone(), schema);
        }
    }
    SCHEMA_GENERATION.fetch_add(1, Ordering::SeqCst);
}

/// The current registration generation, counting every applied
/// [`register_plugin_config_schemas`] call in this process.
pub fn plugin_config_schema_generation() -> u64 {
    SCHEMA_GENERATION.load(Ordering::SeqCst)
}

/// The contract registered for one namespace, if any.
pub fn plugin_config_schema(namespace: &str) -> Option<PluginConfigSchema> {
    registry()
        .read()
        .ok()
        .and_then(|registry| registry.get(namespace).cloned())
}

/// Every registered namespace, sorted.
fn registered_plugin_namespaces() -> Vec<String> {
    registry()
        .read()
        .map(|registry| registry.keys().cloned().collect())
        .unwrap_or_default()
}

/// Parse `plugins.<ns>.<key>` when `key` is a plugin-table path.
///
/// `None` means this is not a plugin key (including the bare `plugins`
/// table). An ill-formed path is an error rather than a fallthrough to the
/// fixed-key registry, so `plugins.graph` is not reported as an unknown
/// setting when what it needs is a field.
pub(crate) fn parse_plugin_field_key(key: &str) -> Result<Option<PluginFieldKey<'_>>, OrbitError> {
    let mut parts = key.split('.');
    if parts.next() != Some(PLUGIN_CONFIG_PREFIX) {
        return Ok(None);
    }
    let Some(namespace) = parts.next() else {
        return Ok(None);
    };
    let Some(field) = parts.next() else {
        return Err(OrbitError::InvalidInput(format!(
            "plugin config keys are plugins.<ns>.<key>; '{key}' is missing a key"
        )));
    };
    if parts.next().is_some() {
        return Err(OrbitError::InvalidInput(format!(
            "plugin config keys are plugins.<ns>.<key>; '{key}' has extra segments"
        )));
    }
    if namespace.is_empty() || field.is_empty() {
        return Err(OrbitError::InvalidInput(format!(
            "plugin config keys are plugins.<ns>.<key>; '{key}' has an empty segment"
        )));
    }
    Ok(Some(PluginFieldKey {
        namespace,
        key: field,
    }))
}

/// Admit one `plugins.<ns>.<key>` against the registered contracts.
///
/// With no plugin loaded there is nothing to check the key against, so it is
/// admitted: refusing here would make every plugin key unsettable on a host
/// that has not opened a runtime. With plugins loaded, an unknown namespace
/// is refused with installed names as suggestions. A key forbidden by a
/// unconditionally closed schema is refused with named properties/defaults as
/// suggestions; other constraints are checked against the effective section
/// when writing, rather than inferred from a partial list of names.
pub(crate) fn admit_plugin_field_key(parsed: PluginFieldKey<'_>) -> Result<(), OrbitError> {
    let namespaces = registered_plugin_namespaces();
    if namespaces.is_empty() {
        return Ok(());
    }
    let Some(schema) = plugin_config_schema(parsed.namespace) else {
        return Err(OrbitError::invalid_input_with_suggestions(
            format!(
                "no plugin named '{}' is installed on this host, so it owns no \
                 [plugins.{}] section",
                parsed.namespace, parsed.namespace
            ),
            namespaces
                .iter()
                .map(|namespace| format!("plugins.{namespace}"))
                .collect(),
        ));
    };
    if !schema
        .forbids_key(parsed.key)
        .map_err(OrbitError::InvalidInput)?
    {
        return Ok(());
    }
    let declared = schema.declared_keys();
    Err(OrbitError::invalid_input_with_suggestions(
        format!(
            "plugin '{}' declares no config key '{}'",
            parsed.namespace, parsed.key
        ),
        declared
            .iter()
            .map(|key| format!("plugins.{}.{key}", parsed.namespace))
            .collect(),
    ))
}

/// Compile a plugin config schema. A schema without `$schema`, with an
/// unrecognized one or with the versionless `json-schema.org/schema` URI keeps
/// the Draft 7 semantics plugin authors have always been validated against; a
/// versioned draft URI selects that draft.
fn compile_schema(schema: &JsonValue) -> Result<Validator, jsonschema::ValidationError<'static>> {
    let draft = select_draft(schema);
    jsonschema::options().with_draft(draft).build(schema)
}

/// The draft an author's schema compiles under. No `$schema`, an unrecognized
/// one and the versionless `json-schema.org/schema` URI (which the crate maps
/// to its moving default, 2020-12) all keep Draft 7; a Draft 7, 2019-09 or
/// 2020-12 URI selects that draft.
fn select_draft(schema: &JsonValue) -> Draft {
    let versionless = schema
        .get("$schema")
        .and_then(JsonValue::as_str)
        .is_some_and(|uri| {
            matches!(
                uri.trim_end_matches('#'),
                "http://json-schema.org/schema" | "https://json-schema.org/schema"
            )
        });
    if versionless {
        return Draft::Draft7;
    }
    match Draft::Draft7.detect(schema) {
        Draft::Unknown => Draft::Draft7,
        draft => draft,
    }
}

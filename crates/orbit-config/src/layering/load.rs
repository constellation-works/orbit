//! Layered loading and admission of staged config documents.

use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_home_dir;
use orbit_types::identity::Crew;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::document::{empty_document, merge_tables, parse_config_document, read_config_document};
use super::provenance::{effective_values, source_for_crew_field};
use super::{EffectiveConfig, WORKSPACE_REPLACE_ONLY_KEYS};
use crate::ConfigRoots;
use crate::alias::translate_deprecated_keys;
use crate::config_document;
use crate::config_io::read_config_file;
use crate::crew_pools::{TYPE_COMPLEXITY_CREWS_KEY, reject_unpoolable_crew_names_in_document};
use crate::operation::{OperationLayer, OperationLayerSource, OperationPolicy};
use crate::persistence::PersistenceConfig;
use crate::plugin_enablement::{
    plugin_enablement_from_document, reject_global_plugin_enablement, strip_plugin_enablement,
};
use crate::registry::{
    CONFIG_KEY_REGISTRY, GLOBAL_ONLY_ACTS_KEY_PREFIX, GLOBAL_ONLY_KEY_PREFIX, resolve_bounded_range,
};
use crate::resolved::{LayeredInputs, ResolvedConfig, warn_compatibility_keys};
use crate::run_binding::{RUN_BINDINGS_KEY, RunBindings, reject_workspace_run_bindings};

pub(super) struct ConfigDocument {
    pub(super) path: PathBuf,
    pub(super) value: toml::Value,
}

pub(crate) struct LoadedResolvedConfig {
    pub(crate) resolved: ResolvedConfig,
    global: Option<ConfigDocument>,
    workspace: Option<ConfigDocument>,
    acts_crews: Option<BTreeMap<String, Crew>>,
}

impl ResolvedConfig {
    /// Load config with per-key workspace-over-global layering.
    ///
    /// Persistence paths are always derived from the two roots (not configurable).
    /// Config leaves must be regular files, never symlinks; missing files or
    /// parent directories contribute no layer. Symlinked parents are supported.
    ///
    /// Ordinary keys inherit from global when absent from the workspace file.
    /// The replace-only keys `execution.codex.sandbox`,
    /// `execution.codex.approval_policy`, and `execution.env.pass` resolve
    /// omissions to built-in defaults when a workspace policy layer exists.
    /// A workspace file counts as a policy layer unless its only setting is
    /// `[plugin_enablement]`. Empty and comment-only files also count.
    pub fn load(env: &orbit_common::Env, roots: &ConfigRoots) -> Result<Self, OrbitError> {
        load_layered_resolved(env, roots).map(|loaded| loaded.resolved)
    }
}

/// Load the layered config and attribute every value to the layer it came from.
pub fn load_effective_config(
    env: &orbit_common::Env,
    roots: &ConfigRoots,
) -> Result<EffectiveConfig, OrbitError> {
    let loaded = load_layered_resolved(env, roots)?;
    let values = effective_values(
        env,
        &loaded.resolved,
        loaded.global.as_ref(),
        loaded.workspace.as_ref(),
        loaded.acts_crews.as_ref(),
    );
    Ok(EffectiveConfig {
        snapshot: loaded.resolved.snapshot,
        values,
    })
}

/// Deterministic SHA-256 fingerprint of the effective configuration inputs for
/// `roots` and `env`.
///
/// Covers the raw global and (when distinct) workspace `config.toml` documents
/// — including absent files and unreadable/rejected leaves — plus the two
/// environment defaults that [`ResolvedConfig::load`] admits (`ORBIT_BACKEND`
/// and `CONSTELLATION_DEFAULT_PROVIDER`). Never requires the documents to parse
/// cleanly, so an invalid configuration still has a stable digest that changes
/// as soon as either layer or admission input changes.
pub fn effective_config_fingerprint(env: &orbit_common::Env, roots: &ConfigRoots) -> String {
    let global_path = roots.global().join("config.toml");
    let global_raw = read_config_file(&global_path);
    let workspace_raw = roots
        .has_workspace_layer()
        .then(|| read_config_file(&roots.workspace().join("config.toml")));
    fingerprint_raw_layers(env, &global_raw, workspace_raw.as_ref())
}

/// Fingerprint the effective configuration inputs and validate that exact
/// snapshot through [`ResolvedConfig::load`]'s admission rules.
///
/// Reading both layers once ensures the returned fingerprint matches the exact
/// document bytes that produced the validation result.
pub(crate) fn validate_effective_config_with_fingerprint(
    env: &orbit_common::Env,
    roots: &ConfigRoots,
) -> (String, Result<(), OrbitError>) {
    let global_path = roots.global().join("config.toml");
    let global_raw = read_config_file(&global_path);
    let workspace_path = roots.workspace().join("config.toml");
    let workspace_raw = roots
        .has_workspace_layer()
        .then(|| read_config_file(&workspace_path));
    let fingerprint = fingerprint_raw_layers(env, &global_raw, workspace_raw.as_ref());
    let validation = (|| -> Result<(), OrbitError> {
        let global = match global_raw {
            Ok(Some(raw)) => Some(parse_config_document(&global_path, &raw)?),
            Ok(None) => None,
            Err(error) => return Err(error),
        };
        let workspace = match workspace_raw {
            Some(Ok(Some(raw))) => Some(parse_config_document(&workspace_path, &raw)?),
            Some(Ok(None)) | None => None,
            Some(Err(error)) => return Err(error),
        };
        load_layered_resolved_from_documents(env, roots, global, workspace)?;
        Ok(())
    })();
    (fingerprint, validation)
}

fn fingerprint_raw_layers(
    env: &orbit_common::Env,
    global_raw: &Result<Option<String>, OrbitError>,
    workspace_raw: Option<&Result<Option<String>, OrbitError>>,
) -> String {
    let mut encoded = Vec::new();
    encoded.extend_from_slice(b"orbit-effective-config-v1\0");
    encoded.extend_from_slice(if workspace_raw.is_some() {
        b"ws=1\0"
    } else {
        b"ws=0\0"
    });
    encode_layer_state(&mut encoded, global_raw);
    if let Some(workspace_raw) = workspace_raw {
        encode_layer_state(&mut encoded, workspace_raw);
    }
    encode_optional_os_str(&mut encoded, b"backend", env.orbit_backend());
    encode_optional_os_str(
        &mut encoded,
        b"default_provider",
        env.constellation_default_provider(),
    );
    orbit_types::identity::sha256_hex(&encoded)
}

fn encode_layer_state(out: &mut Vec<u8>, layer: &Result<Option<String>, OrbitError>) {
    match layer {
        Ok(Some(raw)) => {
            out.extend_from_slice(b"present:");
            out.extend_from_slice(raw.len().to_string().as_bytes());
            out.push(b':');
            out.extend_from_slice(raw.as_bytes());
            out.push(0);
        }
        Ok(None) => out.extend_from_slice(b"absent\0"),
        Err(error) => {
            let text = error.to_string();
            out.extend_from_slice(b"error:");
            out.extend_from_slice(text.len().to_string().as_bytes());
            out.push(b':');
            out.extend_from_slice(text.as_bytes());
            out.push(0);
        }
    }
}

fn encode_optional_os_str(out: &mut Vec<u8>, label: &[u8], value: Option<&std::ffi::OsStr>) {
    out.extend_from_slice(label);
    out.push(b'=');
    match value {
        Some(value) => {
            let text = value.to_string_lossy();
            out.extend_from_slice(b"some:");
            out.extend_from_slice(text.len().to_string().as_bytes());
            out.push(b':');
            out.extend_from_slice(text.as_bytes());
            out.push(0);
        }
        None => out.extend_from_slice(b"none\0"),
    }
}

fn load_layered_resolved(
    env: &orbit_common::Env,
    roots: &ConfigRoots,
) -> Result<LoadedResolvedConfig, OrbitError> {
    load_layered_resolved_with_staged(env, roots, None, None)
}

/// Admit an in-memory workspace edit against the current global layer before
/// the edited document is written. This uses the same merge and per-layer
/// checks as a normal load, including validation of plugin toggles.
pub(crate) fn validate_staged_workspace_document(
    env: &orbit_common::Env,
    roots: &ConfigRoots,
    workspace_path: &Path,
    raw: &str,
) -> Result<ResolvedConfig, OrbitError> {
    if !roots.has_workspace_layer() {
        return Err(OrbitError::InvalidInput(format!(
            "`--root` or `ORBIT_ROOT` pins one config root for both layers, so there is no \
             workspace config layer; rerun with `--global` to edit '{}'",
            redact_home_dir(&roots.global().join("config.toml").display().to_string())
        )));
    }
    load_layered_resolved_with_staged(env, roots, None, Some((workspace_path, raw)))
        .map(|loaded| loaded.resolved)
}

/// Admit an in-memory global edit against the workspace layer it would be
/// read with, through the same layered load a runtime performs. Every
/// admission rule that spans both layers applies (both review layers on,
/// resource-throttle resume against high, crews a workspace pool or
/// `default_crew` names). Without this a global edit that is valid alone saves
/// cleanly and leaves that workspace's config unloadable. `orbit config set`
/// cannot repair an unloadable config: runtime construction refuses it before
/// the command runs.
pub(crate) fn validate_staged_global_document(
    env: &orbit_common::Env,
    roots: &ConfigRoots,
    global_path: &Path,
    raw: &str,
) -> Result<Option<ResolvedConfig>, OrbitError> {
    if !roots.has_workspace_layer() {
        return Ok(None);
    }
    load_layered_resolved_with_staged(env, roots, Some((global_path, raw)), None)
        .map(|loaded| Some(loaded.resolved))
}

/// Resolve workspace file values with only crew definitions inherited from
/// global. Other global settings must not appear in a scoped file snapshot.
pub(crate) fn resolve_workspace_file_document(
    env: &orbit_common::Env,
    global_path: &Path,
    global_raw: &str,
    workspace_path: &Path,
    raw: &str,
) -> Result<ResolvedConfig, OrbitError> {
    let mut workspace = parse_config_document(workspace_path, raw)?;
    reject_workspace_machine_table(&workspace.value, workspace_path)?;
    reject_workspace_acts_table(&workspace.value, workspace_path)?;
    reject_workspace_crew_env(&workspace.value, workspace_path)?;
    let mut global = parse_config_document(global_path, global_raw)?;
    reject_workspace_run_bindings(Some(&global.value), &workspace.value, workspace_path)?;
    translate_layers(Some(&mut global), Some(&mut workspace))?;
    for document in [&global, &workspace] {
        reject_unpoolable_crew_names_in_document(&document.value, &document.path)?;
    }

    let mut table = toml::map::Map::new();
    if let Some(crews) = global.value.get("crews") {
        table.insert("crews".to_string(), crews.clone());
    }
    let mut scoped = toml::Value::Table(table);
    // The normal recursive merge preserves global fields when the workspace
    // overrides only part of a crew definition.
    merge_tables(&mut scoped, &workspace.value);
    warn_compatibility_keys(&workspace.value, workspace_path);
    let crew_field_path = |crew: &str, field: &str| {
        source_for_crew_field(crew, field, Some(&global), Some(&workspace))
            .path
            .unwrap_or_else(|| workspace_path.to_path_buf())
    };
    ResolvedConfig::from_scoped_value(
        env,
        scoped,
        workspace_path,
        &crew_field_path,
        PersistenceConfig::default_for_data_root(workspace_path.parent().unwrap_or(workspace_path)),
    )
}

/// The layered load, with an in-memory global or workspace document standing
/// in for the file it will be written to.
fn load_layered_resolved_with_staged(
    env: &orbit_common::Env,
    roots: &ConfigRoots,
    staged_global: Option<(&Path, &str)>,
    staged_workspace: Option<(&Path, &str)>,
) -> Result<LoadedResolvedConfig, OrbitError> {
    let global = if let Some((path, raw)) = staged_global {
        Some(parse_config_document(path, raw)?)
    } else {
        read_config_document(&roots.global().join("config.toml"))?
    };
    let workspace = if roots.has_workspace_layer() {
        if let Some((path, raw)) = staged_workspace {
            Some(parse_config_document(path, raw)?)
        } else {
            read_config_document(&roots.workspace().join("config.toml"))?
        }
    } else {
        None
    };
    load_layered_resolved_from_documents(env, roots, global, workspace)
}

fn load_layered_resolved_from_documents(
    env: &orbit_common::Env,
    roots: &ConfigRoots,
    global: Option<ConfigDocument>,
    mut workspace: Option<ConfigDocument>,
) -> Result<LoadedResolvedConfig, OrbitError> {
    if let Some(global_document) = &global {
        reject_global_plugin_enablement(&global_document.value, &global_document.path)?;
    }
    // The plugin toggles are read off the workspace file before it layers:
    // they are not a config setting, and a file that holds only them is not a
    // policy layer — it must not switch the replace-only security keys away
    // from global.
    let mut plugin_enablement = BTreeMap::new();
    if let Some(mut document) = workspace.take() {
        plugin_enablement = plugin_enablement_from_document(&document.value, &document.path)?;
        if strip_plugin_enablement(&mut document.value) {
            workspace = Some(document);
        }
    }
    let persistence = PersistenceConfig::default_for_roots(roots.global(), roots.workspace());
    let mut global = global;
    translate_layers(global.as_mut(), workspace.as_mut())?;

    let global_memory_high_percent = match global.as_ref() {
        Some(document) => resolve_bounded_range(
            config_document::read_typed_config_value(
                &document.value,
                "workflow.resource_throttle.memory_high_percent",
                &document.path,
            )?,
            90,
            "workflow.resource_throttle.memory_high_percent",
        )?,
        None => 90,
    };

    // Merging erases which file a crew came from, and a colon-named crew is
    // only repairable by hand-editing that file, so each layer is checked
    // while its own path is still known.
    for document in [global.as_ref(), workspace.as_ref()].into_iter().flatten() {
        reject_unpoolable_crew_names_in_document(&document.value, &document.path)?;
    }
    if let Some(workspace_document) = &workspace {
        reject_workspace_machine_table(&workspace_document.value, &workspace_document.path)?;
        reject_workspace_acts_table(&workspace_document.value, &workspace_document.path)?;
        reject_workspace_crew_env(&workspace_document.value, &workspace_document.path)?;
        reject_workspace_run_bindings(
            global.as_ref().map(|document| &document.value),
            &workspace_document.value,
            &workspace_document.path,
        )?;
    }
    // `[run_bindings]` is admitted strictly by its own reader; a malformed
    // entry fails the load like any other setting.
    if let Some(global_document) = &global {
        RunBindings::from_global_document(&global_document.value, &global_document.path)?;
    }

    // Missing files still admit an empty document: environment defaults and
    // their validation must not depend on whether a config file exists.
    let mut merged = global
        .as_ref()
        .map(|document| document.value.clone())
        .unwrap_or_else(empty_document);
    if let Some(workspace_document) = &workspace {
        merge_tables(&mut merged, &workspace_document.value);

        // Registry table values are one config key, so a workspace value
        // replaces the global table rather than merging its members.
        // Dynamically named crews are intentionally excluded:
        // their fields layer recursively so one crew field can be overridden.
        // `workflow.type_complexity_crews` also layers recursively: each
        // `<type>.<tier>` pool is one setting, as each complexity pool is.
        for descriptor in CONFIG_KEY_REGISTRY {
            if descriptor.key == TYPE_COMPLEXITY_CREWS_KEY {
                continue;
            }
            if let Some(value) =
                config_document::config_value_at_path(&workspace_document.value, descriptor.key)
            {
                config_document::set_config_value_at_path(
                    &mut merged,
                    descriptor.key,
                    value.clone(),
                );
            }
        }
        for key in WORKSPACE_REPLACE_ONLY_KEYS {
            if config_document::config_value_at_path(&workspace_document.value, key).is_none() {
                config_document::remove_config_value_at_path(&mut merged, key);
            }
        }
    }

    let config_path = workspace
        .as_ref()
        .or(global.as_ref())
        .map(|document| document.path.as_path())
        .unwrap_or_else(|| Path::new("<built-in defaults>"));
    // The merged document has lost which layer set each crew field, so the
    // ignored-field records ask the layers directly, as `config show` does.
    let crew_field_path = |crew: &str, field: &str| {
        source_for_crew_field(crew, field, global.as_ref(), workspace.as_ref())
            .path
            .unwrap_or_else(|| config_path.to_path_buf())
    };
    // The host reads `[acts]` from the global file alone, so the council must
    // resolve against the global crews here too: a crew only the workspace
    // defines would admit now and fail every host-side read. Scope the global
    // resolution to the crews the council names so unrelated global crews keep
    // their per-field layering across both files.
    let council_refs = config_document::config_value_at_path(&merged, "acts.council")
        .and_then(toml::Value::as_array)
        .filter(|council| !council.is_empty());
    let (acts_crews, acts_human_crews) = if let Some(council) = council_refs {
        let global_path = global
            .as_ref()
            .map_or(config_path, |document| document.path.as_path());
        let council_names = council
            .iter()
            .filter_map(toml::Value::as_str)
            .map(orbit_types::identity::crew_reference_base)
            .filter(|name| !name.is_empty())
            .collect::<BTreeSet<_>>();
        let council_crews = ResolvedConfig::global_crews(
            global.as_ref().map(|document| &document.value),
            global_path,
            &council_names,
        )?;
        (Some(council_crews.crews), Some(council_crews.human_crews))
    } else {
        (None, None)
    };
    let mut resolved = ResolvedConfig::from_layered_value(
        env,
        merged,
        config_path,
        &crew_field_path,
        persistence,
        LayeredInputs {
            global_memory_high_percent,
            acts_crews: acts_crews.as_ref(),
            acts_human_crews: acts_human_crews.as_ref(),
        },
    )?;
    for document in [global.as_ref(), workspace.as_ref()].into_iter().flatten() {
        warn_compatibility_keys(&document.value, &document.path);
    }
    resolved.snapshot.github_source = [
        ("workspace", workspace.as_ref()),
        ("global", global.as_ref()),
    ]
    .into_iter()
    .find_map(|(name, doc)| {
        config_document::config_value_at_path(&doc?.value, "github.auth").map(|_| name)
    });
    resolved.operation = resolve_operation_layers(global.as_ref(), workspace.as_ref())?;
    // The winning layer's pool is the merged one, which the snapshot has
    // admitted against the crew registry; keep its canonical entries.
    resolved.operation.project_canonical_review_pools(
        resolved.snapshot.workflow_purpose_crews_review.as_deref(),
        resolved
            .snapshot
            .workflow_purpose_crews_pre_landing_review
            .as_deref(),
    );
    resolved.plugin_enablement = plugin_enablement;
    if let (Some(global_document), Some(workspace_document)) = (&global, &workspace) {
        let global_pass: Vec<&str> =
            config_document::config_value_at_path(&global_document.value, "execution.env.pass")
                .and_then(toml::Value::as_array)
                .map(|names| names.iter().filter_map(toml::Value::as_str).collect())
                .unwrap_or_default();
        resolved
            .execution_env
            .record_dropped_credentials(&global_pass, &workspace_document.path);
    }
    Ok(LoadedResolvedConfig {
        resolved,
        global,
        workspace,
        acts_crews,
    })
}

/// Translate each layer's deprecated spellings ([`crate::alias`]). The
/// workspace file goes first, against the global file as written, so a
/// deprecated switch it states alone keeps the half it inherited.
fn translate_layers(
    global: Option<&mut ConfigDocument>,
    workspace: Option<&mut ConfigDocument>,
) -> Result<(), OrbitError> {
    if let Some(workspace) = workspace {
        translate_deprecated_keys(
            &mut workspace.value,
            global.as_deref().map(|global| &global.value),
            &workspace.path,
        )?;
    }
    if let Some(global) = global {
        translate_deprecated_keys(&mut global.value, None, &global.path)?;
    }
    Ok(())
}

/// Resolve the review preferences from the exact layers rather than the
/// merged document, so each field records the layer that set it.
fn resolve_operation_layers(
    global: Option<&ConfigDocument>,
    workspace: Option<&ConfigDocument>,
) -> Result<OperationPolicy, OrbitError> {
    let global_layer = global
        .map(|document| OperationLayer::from_document(&document.value, &document.path))
        .transpose()?
        .unwrap_or_default();
    let workspace_layer = workspace
        .map(|document| OperationLayer::from_document(&document.value, &document.path))
        .transpose()?
        .unwrap_or_default();
    let policy = OperationPolicy::resolve(&[
        (OperationLayerSource::Global, &global_layer),
        (OperationLayerSource::Workspace, &workspace_layer),
    ]);
    policy.ensure_one_review_layer()?;
    Ok(policy)
}

/// Remove from a global document being copied into a new workspace file every
/// key the workspace layer refuses: `[machine]`, `[acts]`, `[run_bindings]`
/// and each `[crews.<name>] env`. It pairs with the `reject_workspace_*` checks below
/// and reads the same key definitions, so a seeded file always passes them.
pub(crate) fn strip_workspace_refused_keys(document: &mut toml_edit::DocumentMut) {
    document.remove(GLOBAL_ONLY_KEY_PREFIX.trim_end_matches('.'));
    document.remove(GLOBAL_ONLY_ACTS_KEY_PREFIX.trim_end_matches('.'));
    document.remove(RUN_BINDINGS_KEY);
    if let Some(crews) = document
        .get_mut("crews")
        .and_then(toml_edit::Item::as_table_like_mut)
    {
        for (_, crew) in crews.iter_mut() {
            if let Some(crew) = crew.as_table_like_mut() {
                crew.remove("env");
            }
        }
    }
}

/// Refuse `[crews.<name>] env` in a workspace `config.toml`, naming the crew.
///
/// A crew's `env` copies host variables (credentials, typically) into its
/// agents. A checkout must not be able to choose which host secrets its
/// agents read, so the key is admitted only from the global file, like
/// `[machine]`.
pub(crate) fn reject_workspace_crew_env(
    document: &toml::Value,
    path: &Path,
) -> Result<(), OrbitError> {
    let Some(crews) = document.get("crews").and_then(toml::Value::as_table) else {
        return Ok(());
    };
    let Some(crew) = crews
        .iter()
        .find(|(_, entry)| entry.get("env").is_some())
        .map(|(name, _)| name.trim())
    else {
        return Ok(());
    };
    Err(OrbitError::InvalidInput(format!(
        "[crews.{crew}].env is not a workspace setting: remove it from '{}'. A crew's env \
         passes host variables (credentials) to its agents, so it is read only from the \
         global config.toml; `orbit config set --global crews.{crew}.env '[...]'` edits it",
        redact_home_dir(&path.display().to_string())
    )))
}

/// Refuse a `[machine]` table in a workspace `config.toml`.
///
/// Machine identity is a per-user, per-machine fact: exactly the kind of value
/// a checkout must not be able to supply or override. This is the mirror image
/// of the replace-only security keys — there the workspace layer may set the
/// value and must restate it to keep it, here it may not set it at all.
pub(crate) fn reject_workspace_machine_table(
    document: &toml::Value,
    path: &Path,
) -> Result<(), OrbitError> {
    let table = GLOBAL_ONLY_KEY_PREFIX.trim_end_matches('.');
    if config_document::config_value_at_path(document, table).is_none() {
        return Ok(());
    }
    Err(OrbitError::InvalidInput(format!(
        "[{table}] is not a workspace setting: remove it from '{}'. This machine's identity \
         and worker limits live only in the global config.toml, where `orbit init` writes the \
         identity; `orbit config set --global machine.<key> <value>` edits them",
        redact_home_dir(&path.display().to_string())
    )))
}

/// Refuse an `[acts]` table in a workspace `config.toml`.
///
/// Operator act settings govern what acts this host may hold and run, so a
/// checked-out workspace may not supply or override them.
pub(crate) fn reject_workspace_acts_table(
    document: &toml::Value,
    path: &Path,
) -> Result<(), OrbitError> {
    let table = GLOBAL_ONLY_ACTS_KEY_PREFIX.trim_end_matches('.');
    if config_document::config_value_at_path(document, table).is_none() {
        return Ok(());
    }
    Err(OrbitError::InvalidInput(format!(
        "[{table}] is not a workspace setting: remove it from '{}'. Operator act settings live \
         only in the global config.toml; `orbit config set --global acts.<key> <value>` edits them",
        redact_home_dir(&path.display().to_string())
    )))
}

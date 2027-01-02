//! Seed a plugin's routines and auto-tasks into the workspace (§3).
//!
//! The managed-asset rule applies: each file is written once with a
//! provenance header and its digest is recorded, so an upgrade re-seeds only a
//! file that still matches what the plugin last shipped. A customised file
//! gets a warning and stays exactly as the operator left it unless `--force`
//! is passed.
//!
//! The digests live beside the shipped-default manifest in their own file:
//! `.orbit-managed-assets.json` is the shipped catalog's reconciliation record
//! and rewriting it with a plugin's entries would retire every default in the
//! directory.
//!
//! A seeded auto-task name that equals a shipped default auto-task name is
//! refused, with or without `--force`: overwriting the default would inherit
//! the operator's enable/crew/schedule settings for that name.

use orbit_common::OrbitError;
use orbit_common::fs::io::{atomic_write_text, with_exclusive_file_lock};
use orbit_common::security::release::sha256_hex;
use orbit_tools::plugin::LoadedPlugin;
use orbit_types::workflow::{AUTO_TASK_SCHEMA_VERSION, ROUTINE_SCHEMA_VERSION};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use crate::runtime::plugin::definitions::{
    PluginDefinitionSet, provenance_header, seeded_definition_name,
};
use crate::unit::managed_asset::routines_lock_target;

/// Default definitions embedded in the Orbit binary and materialized into a
/// workspace on initialization. Defaults are deliberately inert: users must
/// explicitly mint one or enable it through the existing auto-task surface.
/// No default ships enabled: `ENABLED_BY_DEFAULT_AUTO_TASKS` is empty.
/// A default a later release dropped moves to
/// `RETIRED_AUTO_TASK_FILES` when something replaced it, or to
/// `orbit_config::DEMOTED_DEFAULT_AUTO_TASKS` when it had not proven its
/// yield (its bundled body then lives in `REFERENCE_AUTO_TASK_FILES` only
/// when a consumer still needs it). A definition joins this list only after it
/// has proven its yield as a workspace-local definition
/// (`docs/design/auto-tasks/1_overview.md`).
pub(crate) const DEFAULT_AUTO_TASK_FILES: &[(&str, &str)] = &[
    (
        "agent-guidance-audit",
        include_str!("../../../assets/auto_tasks/agent-guidance-audit.yaml"),
    ),
    (
        "auto-task-yield-review",
        include_str!("../../../assets/auto_tasks/auto-task-yield-review.yaml"),
    ),
    (
        "architecture-audit",
        include_str!("../../../assets/auto_tasks/architecture-audit.yaml"),
    ),
    (
        "code-health-sweep",
        include_str!("../../../assets/auto_tasks/code-health-sweep.yaml"),
    ),
    (
        "delivery-code-review",
        include_str!("../../../assets/auto_tasks/delivery-code-review.yaml"),
    ),
    (
        "dependency-freshness",
        include_str!("../../../assets/auto_tasks/dependency-freshness.yaml"),
    ),
    (
        "code-review",
        include_str!("../../../assets/auto_tasks/code-review.yaml"),
    ),
    (
        "comment-hygiene",
        include_str!("../../../assets/auto_tasks/comment-hygiene.yaml"),
    ),
    (
        "doc-duties",
        include_str!("../../../assets/auto_tasks/doc-duties.yaml"),
    ),
    (
        "escape-to-guard",
        include_str!("../../../assets/auto_tasks/escape-to-guard.yaml"),
    ),
    (
        "friction-curation",
        include_str!("../../../assets/auto_tasks/friction-curation.yaml"),
    ),
    (
        "full-code-review",
        include_str!("../../../assets/auto_tasks/full-code-review.yaml"),
    ),
    (
        "host-health",
        include_str!("../../../assets/auto_tasks/host-health.yaml"),
    ),
    (
        "path-risk-review",
        include_str!("../../../assets/auto_tasks/path-risk-review.yaml"),
    ),
    (
        "qa-full-sweep",
        include_str!("../../../assets/auto_tasks/qa-full-sweep.yaml"),
    ),
    (
        "qa-sweep",
        include_str!("../../../assets/auto_tasks/qa-sweep.yaml"),
    ),
    (
        "regression-label-audit",
        include_str!("../../../assets/auto_tasks/regression-label-audit.yaml"),
    ),
    (
        "security-review",
        include_str!("../../../assets/auto_tasks/security-review.yaml"),
    ),
];

/// Manifest of the definitions Orbit seeded from plugins into one directory.
pub(crate) const PLUGIN_ASSET_MANIFEST_FILE: &str = ".orbit-managed-plugin-assets.json";

const PLUGIN_ASSET_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// What seeding did to one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginSeedAction {
    /// The file did not exist and was written.
    Created,
    /// The file still matched what the plugin last shipped and was rewritten.
    Refreshed,
    /// The file already matches what this plugin version ships.
    Unchanged,
    /// The file differs from what Orbit wrote and was preserved.
    Customised,
}

impl PluginSeedAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Refreshed => "refreshed",
            Self::Unchanged => "unchanged",
            Self::Customised => "customised",
        }
    }
}

/// One seeded definition, as `orbit plugin enable` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSeedOutcome {
    /// `routine` or `auto_task`.
    pub kind: &'static str,
    /// Seeded definition name (`<ns>-<name>`).
    pub name: String,
    pub path: PathBuf,
    pub action: PluginSeedAction,
    /// Set for a preserved file: what the operator has to do about it.
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginAssetManifest {
    schema_version: u32,
    #[serde(default)]
    assets: BTreeMap<String, PluginAssetRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginAssetRecord {
    plugin: String,
    version: String,
    /// SHA-256 of the bytes Orbit wrote.
    digest: String,
}

#[cfg(test)]
type SeedHook = Box<dyn FnMut(SeedHookPoint)>;

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SeedHookPoint {
    AfterRead,
}

#[cfg(test)]
pub(super) struct SeedHookGuard;

#[cfg(test)]
impl SeedHookGuard {
    pub(super) fn install(hook: impl FnMut(SeedHookPoint) + 'static) -> Self {
        SEED_HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        Self
    }
}

#[cfg(test)]
impl Drop for SeedHookGuard {
    fn drop(&mut self) {
        SEED_HOOK.with(|slot| *slot.borrow_mut() = None);
    }
}

#[cfg(test)]
thread_local! {
    static SEED_HOOK: std::cell::RefCell<Option<SeedHook>> = std::cell::RefCell::new(None);
}

/// Seed every routine and auto-task `plugin` ships.
///
/// `routines_orbit_dir` is the shared `.orbit` root whose `routines` catalog
/// receives seeded routines (and whose sibling `.routines.lock` serializes
/// routine reads and writes with edits, sync and doctor retirement);
/// `auto_tasks_dir` is the per-checkout auto-task catalog directory.
pub fn seed_plugin_definitions(
    plugin: &LoadedPlugin,
    definitions: &PluginDefinitionSet,
    routines_orbit_dir: &Path,
    auto_tasks_dir: &Path,
    force: bool,
) -> Result<Vec<PluginSeedOutcome>, OrbitError> {
    let routines_dir = routines_lock_target(routines_orbit_dir);
    let namespace = plugin.namespace().to_string();
    let version = plugin.manifest.metadata.version.clone();

    let mut routines: Vec<(String, String)> = Vec::new();
    for routine in &definitions.routines {
        let name = seeded_definition_name(&namespace, &routine.name);
        let mut rendered = routine.definition.clone();
        rendered.name = name.clone();
        rendered.enabled = false;
        rendered.schema_version = ROUTINE_SCHEMA_VERSION;
        let body = serde_yaml::to_string(&rendered).map_err(|error| {
            OrbitError::Execution(format!("render seeded routine '{name}': {error}"))
        })?;
        routines.push((
            name,
            format!(
                "{}{body}",
                provenance_header(&namespace, &version, "routine")
            ),
        ));
    }
    let mut auto_tasks: Vec<(String, String)> = Vec::new();
    for auto_task in &definitions.auto_tasks {
        let name = seeded_definition_name(&namespace, &auto_task.name);
        if is_shipped_default_auto_task(&name) {
            return Err(OrbitError::InvalidInput(format!(
                "plugin '{namespace}' cannot seed auto-task '{name}': the seeded name collides \
                 with a shipped default auto-task; rename the plugin auto-task '{}' so its \
                 seeded name is unique (shipped defaults cannot be overwritten, even with \
                 `--force`)",
                auto_task.name
            )));
        }
        let mut rendered = auto_task.definition.clone();
        rendered.name = name.clone();
        rendered.enabled = false;
        rendered.schema_version = AUTO_TASK_SCHEMA_VERSION;
        let body = serde_yaml::to_string(&rendered).map_err(|error| {
            OrbitError::Execution(format!("render seeded auto-task '{name}': {error}"))
        })?;
        auto_tasks.push((
            name,
            format!(
                "{}{body}",
                provenance_header(&namespace, &version, "auto-task")
            ),
        ));
    }

    // Check every destination before locking or writing either catalog. This
    // includes dangling links (which Path::exists misses), manifest paths, and
    // parent directories, so a refused auto-task cannot leave a seeded routine
    // or materialize a lock file.
    refuse_redirected_destinations(&routines_dir, &routines)?;
    refuse_redirected_destinations(auto_tasks_dir, &auto_tasks)?;

    let seed_all = || -> Result<Vec<PluginSeedOutcome>, OrbitError> {
        // Re-check redirected destinations inside the lock so the lock covers
        // every read and write of the routines catalog and its plugin manifest.
        refuse_redirected_destinations(&routines_dir, &routines)?;
        refuse_redirected_destinations(auto_tasks_dir, &auto_tasks)?;
        refuse_cross_plugin_ownership("routine", &routines_dir, &routines, &namespace)?;
        refuse_cross_plugin_ownership("auto_task", auto_tasks_dir, &auto_tasks, &namespace)?;

        let mut outcomes = Vec::new();
        outcomes.extend(write_seeded_files(
            "routine",
            &routines_dir,
            &routines,
            &namespace,
            &version,
            force,
        )?);
        outcomes.extend(write_seeded_files(
            "auto_task",
            auto_tasks_dir,
            &auto_tasks,
            &namespace,
            &version,
            force,
        )?);
        Ok(outcomes)
    };

    if routines.is_empty() {
        seed_all()
    } else {
        with_exclusive_file_lock(&routines_dir, "routines", seed_all)
    }
}

fn refuse_redirected_destinations(
    dir: &Path,
    files: &[(String, String)],
) -> Result<(), OrbitError> {
    if files.is_empty() {
        return Ok(());
    }
    // The Orbit directory holding the catalog is the controlled root: the
    // runtime resolved it, and an operator may legitimately reach it through a
    // symlinked ancestor (macOS `/tmp` and `/var`, a symlinked `~/workspace`).
    // Only the catalog directory and everything inside it can redirect a seed.
    let trusted_root = dir.parent().unwrap_or(dir);
    check_destination_components(dir, true, trusted_root)?;
    check_destination_components(&dir.join(PLUGIN_ASSET_MANIFEST_FILE), false, trusted_root)?;
    for (name, _) in files {
        check_destination_components(&dir.join(format!("{name}.yaml")), false, trusted_root)?;
    }
    Ok(())
}

/// Refuse `path` when a component below `trusted_root` is a symlink, has the
/// wrong type, or is not a directory where a directory is required. Components
/// that are `trusted_root` or its ancestors are not inspected.
fn check_destination_components(
    path: &Path,
    directory: bool,
    trusted_root: &Path,
) -> Result<(), OrbitError> {
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(OrbitError::InvalidInput(format!(
            "plugin seed destination '{}' contains a parent traversal",
            path.display()
        )));
    }
    for component in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if component.as_os_str().is_empty() || trusted_root.starts_with(component) {
            continue;
        }
        match std::fs::symlink_metadata(component) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(OrbitError::InvalidInput(format!(
                    "plugin seed destination '{}' is redirected by symlink '{}'",
                    path.display(),
                    component.display()
                )));
            }
            Ok(metadata) if component == path && metadata.is_dir() != directory => {
                return Err(OrbitError::InvalidInput(format!(
                    "plugin seed destination '{}' has the wrong file type",
                    path.display()
                )));
            }
            Ok(metadata) if component != path && !metadata.is_dir() => {
                return Err(OrbitError::InvalidInput(format!(
                    "plugin seed destination '{}' has a non-directory parent '{}'",
                    path.display(),
                    component.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(OrbitError::Io(format!(
                    "inspect plugin seed destination '{}': {error}",
                    component.display()
                )));
            }
        }
    }
    Ok(())
}

/// Whether a seeded auto-task name equals a shipped default Orbit seeds on
/// `init`/`sync`. Such a name would overwrite the default and inherit the
/// operator's settings for it, so seeding refuses it even with `--force`.
fn is_shipped_default_auto_task(seeded_name: &str) -> bool {
    DEFAULT_AUTO_TASK_FILES
        .iter()
        .any(|(shipped, _)| *shipped == seeded_name)
}

fn refuse_cross_plugin_ownership(
    kind: &'static str,
    dir: &Path,
    files: &[(String, String)],
    namespace: &str,
) -> Result<(), OrbitError> {
    if files.is_empty() {
        return Ok(());
    }
    let manifest_path = dir.join(PLUGIN_ASSET_MANIFEST_FILE);
    let manifest = read_manifest(&manifest_path)?;
    for (name, _) in files {
        let file_name = format!("{name}.yaml");
        refuse_recorded_owner(
            kind,
            &dir.join(&file_name),
            manifest.assets.get(&file_name),
            namespace,
        )?;
    }
    Ok(())
}

fn write_seeded_files(
    kind: &'static str,
    dir: &Path,
    files: &[(String, String)],
    namespace: &str,
    version: &str,
    force: bool,
) -> Result<Vec<PluginSeedOutcome>, OrbitError> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let manifest_path = dir.join(PLUGIN_ASSET_MANIFEST_FILE);
    let mut manifest = read_manifest(&manifest_path)?;
    let mut outcomes = Vec::new();

    for (name, rendered) in files {
        let file_name = format!("{name}.yaml");
        let path = dir.join(&file_name);
        let rendered_digest = sha256_hex(rendered.as_bytes());
        let recorded = manifest.assets.get(&file_name).cloned();
        refuse_recorded_owner(kind, &path, recorded.as_ref(), namespace)?;

        let action = if !path.exists() {
            atomic_write_text(&path, rendered)?;
            PluginSeedAction::Created
        } else {
            let existing = std::fs::read_to_string(&path).map_err(|error| {
                OrbitError::Io(format!("read seeded {kind} '{}': {error}", path.display()))
            })?;
            #[cfg(test)]
            if kind == "routine" {
                fire_seed_hook(SeedHookPoint::AfterRead);
            }
            let existing_digest = sha256_hex(existing.as_bytes());
            let orbit_written = recorded.as_ref().is_some_and(|record| {
                record.plugin == namespace && record.digest == existing_digest
            });
            if existing_digest == rendered_digest {
                PluginSeedAction::Unchanged
            } else if orbit_written || force {
                atomic_write_text(&path, rendered)?;
                PluginSeedAction::Refreshed
            } else {
                PluginSeedAction::Customised
            }
        };

        let warning = (action == PluginSeedAction::Customised).then(|| {
            if kind == "auto_task" && is_shipped_default_auto_task(name) {
                format!(
                    "seeded {kind} '{}' was edited after Orbit wrote it, so plugin '{namespace}' \
                     v{version} did not overwrite it; review the difference and rename the plugin \
                     definition so its seeded name is unique (this name collides with a shipped \
                     default auto-task, which `--force` must never replace)",
                    path.display()
                )
            } else {
                format!(
                    "seeded {kind} '{}' was edited after Orbit wrote it, so plugin '{namespace}' \
                     v{version} did not overwrite it; review the difference and re-run \
                     `orbit plugin enable {namespace} --force` to take the plugin's version",
                    path.display()
                )
            }
        });
        if let Some(warning) = &warning {
            tracing::warn!(target: "orbit.core.plugins", warning, "seeded plugin definition preserved");
        } else {
            manifest.assets.insert(
                file_name,
                PluginAssetRecord {
                    plugin: namespace.to_string(),
                    version: version.to_string(),
                    digest: rendered_digest,
                },
            );
        }
        outcomes.push(PluginSeedOutcome {
            kind,
            name: name.clone(),
            path,
            action,
            warning,
        });
    }

    write_manifest(&manifest_path, &manifest)?;
    Ok(outcomes)
}

fn refuse_recorded_owner(
    kind: &'static str,
    path: &Path,
    recorded: Option<&PluginAssetRecord>,
    namespace: &str,
) -> Result<(), OrbitError> {
    let Some(recorded) = recorded else {
        return Ok(());
    };
    if recorded.plugin == namespace {
        return Ok(());
    }
    Err(OrbitError::InvalidInput(format!(
        "plugin '{namespace}' cannot seed {kind} '{}': the managed file is owned by plugin '{}'; \
         rename one definition so its seeded filename is unique",
        path.display(),
        recorded.plugin
    )))
}

fn read_manifest(path: &Path) -> Result<PluginAssetManifest, OrbitError> {
    if !path.exists() {
        return Ok(PluginAssetManifest {
            schema_version: PLUGIN_ASSET_MANIFEST_SCHEMA_VERSION,
            assets: BTreeMap::new(),
        });
    }
    let raw = std::fs::read_to_string(path).map_err(|error| {
        OrbitError::Io(format!(
            "read plugin asset manifest '{}': {error}",
            path.display()
        ))
    })?;
    let manifest: PluginAssetManifest = serde_json::from_str(&raw).map_err(|error| {
        OrbitError::InvalidInput(format!(
            "plugin asset manifest '{}' is invalid: {error}; repair it or move it aside after \
             reviewing the seeded definitions it tracks",
            path.display()
        ))
    })?;
    if manifest.schema_version != PLUGIN_ASSET_MANIFEST_SCHEMA_VERSION {
        return Err(OrbitError::InvalidInput(format!(
            "plugin asset manifest '{}' uses unsupported schemaVersion {}; expected {}",
            path.display(),
            manifest.schema_version,
            PLUGIN_ASSET_MANIFEST_SCHEMA_VERSION
        )));
    }
    Ok(manifest)
}

fn write_manifest(path: &Path, manifest: &PluginAssetManifest) -> Result<(), OrbitError> {
    let mut encoded = serde_json::to_string_pretty(manifest)
        .map_err(|error| OrbitError::Store(format!("serialize plugin asset manifest: {error}")))?;
    encoded.push('\n');
    if let Some(parent) = path.parent() {
        orbit_common::fs::io::create_private_dir_all(parent)
            .map_err(|error| OrbitError::Io(format!("create {}: {error}", parent.display())))?;
    }
    atomic_write_text(path, &encoded)
        .map_err(|error| OrbitError::Io(format!("write {}: {error}", path.display())))
}

/// The definitions plugins seeded into `dir`, by seeded name, with the
/// namespace of the plugin that seeded each.
pub(crate) fn plugin_seeded_definitions(
    dir: &Path,
) -> Result<BTreeMap<String, String>, OrbitError> {
    let manifest = read_manifest(&dir.join(PLUGIN_ASSET_MANIFEST_FILE))?;
    Ok(manifest
        .assets
        .into_iter()
        .filter_map(|(file_name, record)| {
            file_name
                .strip_suffix(".yaml")
                .map(|name| (name.to_string(), record.plugin))
        })
        .collect())
}

#[cfg(test)]
fn fire_seed_hook(point: SeedHookPoint) {
    SEED_HOOK.with(|slot| {
        if let Some(hook) = slot.borrow_mut().as_mut() {
            hook(point);
        }
    });
}

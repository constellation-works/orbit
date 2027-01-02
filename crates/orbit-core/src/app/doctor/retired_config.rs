//! Retired, deprecated and unknown `config.toml` settings, and workspace
//! script manifests left behind by a retired routine.
//!
//! Diagnosis lists each key with the file that still sets it. The repair
//! removes retired, deprecated and unknown keys after preflighting both
//! layers under their write locks before any backup or save. Legacy
//! after-landing policies, retired strict-containment keys, and retired
//! enabled review-gate keys require explicit operator migration and refuse
//! blind deletion. A `tasks.id_start` floor moves into the task registry
//! before its key goes, so a machine that cannot hold one yet keeps the key.
//! The deprecated `[acts]` table moves into `[decision]`, and its list of
//! pre-approved lines is never deleted while it still settles any.

use orbit_common::OrbitError;
use orbit_common::fs::unlocked_path::UNLOCKED_CONTEXT_PATHS_KEY;
use orbit_common::security::redaction::redact_home_dir;
use orbit_config::{
    CompatibilityConfigKeyDisposition, ConfigScope, ConfigStore, compatibility_config_keys_at,
    compatibility_config_keys_present, decision_keys_replacing_acts, read_config_toml,
    reject_retired_strict_or_review_gate_keys, unknown_config_keys_at, unknown_config_keys_present,
    workspace_config_sets_policy,
};
use orbit_registry::{MachineIdentityState, inspect_machine_identity};
use orbit_store::maintenance::task_registry::AllocatorSeedOutcome;
use std::fs;
use std::path::{Path, PathBuf};

use super::retired_lock_mode::unlocked_paths_replacing_lock_modes;
use super::{WorkspaceDoctorResult, WorkspaceDoctorStatus, actionable_check, check};
use crate::app::task::StandingActs;
use crate::bootstrap::task_migration::persist_retired_id_start_floor;
use crate::runtime::Base;

const CHECK: &str = "retired-config-keys";

const FIX: &str = "Run `orbit doctor --fix-retired-config-keys`.";

const RETIRED_SCRIPTS_CHECK: &str = "retired-scripts";

const RETIRED_SCRIPT_MANIFESTS: &[RetiredScriptManifest] = &[RetiredScriptManifest {
    name: "ux_rules_runner",
    entry: "scripts/ux-rules/step.mjs",
    retired_by: "the ux-rules routine was removed",
}];

struct ConfigLayer {
    path: PathBuf,
    scope: ConfigScope,
}

/// One key the repair deleted, and the backup of the file it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedRetiredConfigKey {
    /// Config key or table that was removed.
    pub key: String,
    /// Config file the key was removed from.
    pub config_path: PathBuf,
    /// Copy of that file taken before the removal.
    pub backup_path: PathBuf,
}

/// One replacement key the repair wrote in place of a deprecated spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenReplacementConfigKey {
    /// Replacement config key that was written.
    pub key: String,
    /// Config file it was written to.
    pub config_path: PathBuf,
}

/// Outcome of `--fix-retired-config-keys`.
///
/// Empty `removed` and `written` lists mean both config files were already
/// free of retired, deprecated and unknown keys, and nothing was written.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RetiredConfigKeyRepair {
    /// Keys removed, in file order: compatibility keys, then unknown paths.
    pub removed: Vec<RemovedRetiredConfigKey>,
    /// Replacement keys written, in file order, before the removal.
    pub written: Vec<WrittenReplacementConfigKey>,
    /// The task registry's counter around saving a removed `tasks.id_start`
    /// floor. Unchanged when it had already passed the floor.
    pub task_id_floor: Option<AllocatorSeedOutcome>,
}

/// A script manifest the old setup guidance had operators copy into
/// `.orbit/resources/scripts/`, for a routine that has since been removed.
struct RetiredScriptManifest {
    name: &'static str,
    /// The workspace-relative entry the shipped template named. A manifest
    /// is recognised only when it still names it, so an operator's own
    /// script under the same name is left alone.
    entry: &'static str,
    retired_by: &'static str,
}

struct PlannedRepair<'a> {
    layer: &'a ConfigLayer,
    store: ConfigStore,
    removed_keys: Vec<String>,
    written_keys: Vec<String>,
}

pub(super) fn doctor_check_retired_config_keys(runtime: &Base) -> Vec<WorkspaceDoctorResult> {
    let mut warnings = Vec::new();
    for layer in config_layers(runtime) {
        check_config_layer(&layer.path, &mut warnings);
    }
    if warnings.is_empty() {
        vec![check(
            CHECK,
            WorkspaceDoctorStatus::Ok,
            "no retired, deprecated or unknown config keys".to_string(),
        )]
    } else {
        warnings
    }
}

fn check_config_layer(path: &Path, warnings: &mut Vec<WorkspaceDoctorResult>) {
    let document = match read_config_toml(path) {
        Ok(Some(document)) => document,
        Ok(None) => return,
        Err(error) => {
            warnings.push(check(
                CHECK,
                WorkspaceDoctorStatus::Warning,
                format!("cannot read {}: {error}", path.display()),
            ));
            return;
        }
    };
    if let Err(error) = reject_retired_strict_or_review_gate_keys(&document, path) {
        warnings.push(actionable_check(
            CHECK,
            WorkspaceDoctorStatus::Warning,
            error.to_string(),
            "Migrate the canonical setting explicitly in config.toml before removing the retired key."
                .to_string(),
        ));
    }
    for key in unknown_config_keys_present(&document) {
        let message = retired_unknown_description(&key.key, Some(&document))
            .map(|label| format!("{} is set in {} ({label})", key.key, path.display()))
            .unwrap_or_else(|| {
                let hint = key
                    .suggestion
                    .map(|suggestion| format!("; did you mean {suggestion}?"))
                    .unwrap_or_default();
                format!(
                    "{} is set in {} (unknown and ignored){hint}",
                    key.key,
                    path.display()
                )
            });
        warnings.push(actionable_check(
            CHECK,
            WorkspaceDoctorStatus::Warning,
            message,
            FIX.to_string(),
        ));
    }
    for key in compatibility_config_keys_present(&document) {
        warnings.push(actionable_check(
            CHECK,
            WorkspaceDoctorStatus::Warning,
            format!(
                "{} is set in {} ({})",
                key.key,
                path.display(),
                disposition_label(key.disposition)
            ),
            FIX.to_string(),
        ));
    }
}

/// Report each retired script manifest still in the workspace scripts
/// directory. A script whose entry no longer exists cannot be used.
pub(super) fn doctor_check_retired_scripts(runtime: &Base) -> Vec<WorkspaceDoctorResult> {
    let paths = runtime.paths();
    let mut warnings = Vec::new();
    for retired in RETIRED_SCRIPT_MANIFESTS {
        for extension in ["yaml", "yml"] {
            let manifest = paths
                .scripts_dir
                .join(format!("{}.{extension}", retired.name));
            let Ok(contents) = fs::read_to_string(&manifest) else {
                continue;
            };
            if !contents.contains(retired.entry) {
                continue;
            }
            let consequence = if paths.repo_root.join(retired.entry).is_file() {
                "nothing runs it any more"
            } else {
                "its entry no longer exists, so jobs that reference it refuse"
            };
            warnings.push(actionable_check(
                RETIRED_SCRIPTS_CHECK,
                WorkspaceDoctorStatus::Warning,
                format!(
                    "{} is the manifest of the retired `{}` script ({}; entry `{}`): {consequence}",
                    manifest.display(),
                    retired.name,
                    retired.retired_by,
                    retired.entry
                ),
                format!(
                    "Delete {}, then run `orbit script revoke {}` to drop its grant.",
                    manifest.display(),
                    retired.name
                ),
            ));
        }
    }
    if warnings.is_empty() {
        vec![check(
            RETIRED_SCRIPTS_CHECK,
            WorkspaceDoctorStatus::Ok,
            "no retired script manifests".to_string(),
        )]
    } else {
        warnings
    }
}

/// Back up and remove retired and unknown configuration keys. A file's
/// `workflow.lock_modes` shared exact paths move to
/// `workflow.unlocked_context_paths` (see `prepare_layer`). The `tasks.id_start`
/// floor is saved to the task registry before either file changes.
pub fn remove_retired_config_keys(runtime: &Base) -> Result<RetiredConfigKeyRepair, OrbitError> {
    let layers = config_layers(runtime);
    with_config_locks(&layers, || {
        // Plan every layer before writing either one. In particular, a workspace
        // refusal must not leave a global policy half-migrated.
        let mut planned = Vec::new();
        let mut lower = None;
        let mut id_start = None;
        for layer in &layers {
            let document = read_document(&layer.path)?;
            id_start = id_start.max(retired_id_start(document.as_ref(), &layer.path)?);
            if let Some(repair) = prepare_layer(runtime, layer, document.clone(), lower.as_ref())? {
                planned.push(repair);
            }
            lower = document;
        }
        // The registry must hold the floor before either file loses it, or this
        // machine could mint ids in another machine's range.
        let task_id_floor = match id_start {
            Some(start) if start > 0 => Some(save_retired_id_start(&runtime.global_root(), start)?),
            _ => None,
        };
        let mut removed = Vec::new();
        let mut written = Vec::new();
        for mut repair in planned {
            let backup_path = allocate_backup(&repair.layer.path)?;
            fs::copy(&repair.layer.path, &backup_path).map_err(|error| {
                OrbitError::Io(format!(
                    "failed to back up config '{}' to '{}': {error}",
                    redact_home_dir(&repair.layer.path.display().to_string()),
                    redact_home_dir(&backup_path.display().to_string())
                ))
            })?;
            repair.store.save()?;
            written.extend(repair.written_keys.into_iter().map(|key| {
                WrittenReplacementConfigKey {
                    key,
                    config_path: repair.layer.path.clone(),
                }
            }));
            removed.extend(
                repair
                    .removed_keys
                    .into_iter()
                    .map(|key| RemovedRetiredConfigKey {
                        key,
                        config_path: repair.layer.path.clone(),
                        backup_path: backup_path.clone(),
                    }),
            );
        }
        Ok(RetiredConfigKeyRepair {
            removed,
            written,
            task_id_floor,
        })
    })
}

// Always acquire global then workspace, keeping the versions we preflight
// stable until the migration finishes. ConfigStore::save takes a reentrant lock.
fn with_config_locks<T>(
    layers: &[ConfigLayer],
    op: impl FnOnce() -> Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    match layers.split_first() {
        Some((layer, rest)) => {
            ConfigStore::with_write_lock(&layer.path, || with_config_locks(rest, op))
        }
        None => op(),
    }
}

/// The file at `path` as written, or `None` when it does not exist.
fn read_document(path: &Path) -> Result<Option<toml::Value>, OrbitError> {
    if !path.exists() {
        return Ok(None);
    }
    let original = fs::read_to_string(path).map_err(|error| {
        OrbitError::Io(format!(
            "failed to read config '{}': {error}",
            redact_home_dir(&path.display().to_string())
        ))
    })?;
    toml::from_str(&original)
        .map(Some)
        .map_err(|error| orbit_config::invalid_runtime_config(path, error))
}

/// The retired `tasks.id_start` floor `document` sets. A value the allocator
/// cannot hold is refused, so the repair never drops a floor it did not save.
fn retired_id_start(
    document: Option<&toml::Value>,
    path: &Path,
) -> Result<Option<u32>, OrbitError> {
    let Some(value) = document
        .and_then(|document| document.get("tasks"))
        .and_then(|tasks| tasks.get("id_start"))
    else {
        return Ok(None);
    };
    value
        .as_integer()
        .and_then(|start| u32::try_from(start).ok())
        .map(Some)
        .ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "cannot automatically remove tasks.id_start from {}: {value} is not a whole \
                 number from 0 to {}, so the floor cannot be saved. Delete the key manually, \
                 run `orbit init --task-id-start <N>` if this machine needs a floor, then rerun \
                 the repair; no config files were changed",
                redact_home_dir(&path.display().to_string()),
                u32::MAX
            ))
        })
}

/// Save the retired floor in the task registry. Refused while this machine has neither an
/// identity nor issued ids, because a saved floor would fix its prefix.
fn save_retired_id_start(
    global_root: &Path,
    start: u32,
) -> Result<AllocatorSeedOutcome, OrbitError> {
    let identity = inspect_machine_identity(global_root)?;
    let task_prefix = match &identity {
        MachineIdentityState::Present(identity) => Some(identity.task_prefix.as_str()),
        MachineIdentityState::Absent => None,
    };
    persist_retired_id_start_floor(global_root, task_prefix, start)?.ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "cannot save the tasks.id_start floor {start} yet: this machine has no identity, \
                 and saving it would fix the task prefix before you choose one. Run `orbit init` \
                 first, then rerun the repair; no config files were changed"
        ))
    })
}

/// Plan one file's repair: refuse it when removing an enabled retired gate or
/// containment key would change policy, or when the file holds
/// `operation.review_policy = "after-landing"`. Otherwise delete the file's
/// retired and unknown keys. The one value it writes is
/// `workflow.unlocked_context_paths`, which takes over the exact `shared` paths
/// of `workflow.lock_modes`. `lower` is the global file as written when `layer`
/// is the workspace file, so the replacement keeps what the workspace inherits
/// there. Saving writes the replacement and drops the key at once.
fn prepare_layer<'a>(
    runtime: &Base,
    layer: &'a ConfigLayer,
    document: Option<toml::Value>,
    lower: Option<&toml::Value>,
) -> Result<Option<PlannedRepair<'a>>, OrbitError> {
    if compatibility_config_keys_at(&layer.path)?.is_empty()
        && unknown_config_keys_at(&layer.path)?.is_empty()
    {
        return Ok(None);
    }
    let Some(document) = document else {
        return Ok(None);
    };
    let keys = compatibility_config_keys_present(&document);
    let unknown = unknown_config_keys_present(&document);
    // Never blindly delete retired strict-containment or enabled review-gate
    // keys (nor accept boolean worker_containment): require an explicit
    // canonical replacement in the same file before any backup or write.
    reject_retired_strict_or_review_gate_keys(&document, &layer.path)?;
    // Even a masked after-landing value requires an explicit operator choice:
    // deleting the masking layer could otherwise change the enabled consumer.
    if document
        .get("operation")
        .and_then(|operation| operation.get("review_policy"))
        .and_then(toml::Value::as_str)
        .is_some_and(|policy| policy.trim() == "after-landing")
    {
        return Err(OrbitError::InvalidInput(format!(
            "cannot automatically remove operation.review_policy = \"after-landing\" from {}: \
             run `orbit auto-task enable delivery-code-review` (or `disable` if review should \
             stay disabled), set review.timing and review.minutes explicitly as needed, \
             then delete operation.review_policy manually and rerun the repair; \
             no config files were changed",
            redact_home_dir(&layer.path.display().to_string())
        )));
    }
    let mut store = ConfigStore::open(runtime.env(), layer.scope, &layer.path)?;
    let mut written_keys = Vec::new();
    if let Some(patterns) =
        unlocked_paths_replacing_lock_modes(&document, lower, layer.scope, &layer.path)?
    {
        store.set_value(
            UNLOCKED_CONTEXT_PATHS_KEY,
            &toml::Value::from(patterns).to_string(),
        )?;
        written_keys.push(UNLOCKED_CONTEXT_PATHS_KEY.to_string());
    }
    if layer.scope == ConfigScope::Global {
        refuse_live_allow_list(runtime, &document, &layer.path)?;
        for (key, value) in decision_keys_replacing_acts(&document, &layer.path)? {
            store.set_value(key, &value.to_string())?;
            written_keys.push(key.to_string());
        }
    }
    let mut removed_keys = Vec::new();
    for key in keys {
        // A deprecated value form was rewritten in place; its key stays.
        if key.disposition == CompatibilityConfigKeyDisposition::DeprecatedValue {
            continue;
        }
        if store.unset_value(key.key)? {
            removed_keys.push(key.key.to_string());
        }
    }
    for key in unknown {
        if store.remove_unknown_key(&key)? {
            removed_keys.push(key.key);
        }
    }
    // A workspace file left holding only `[plugin_enablement]` stops being a
    // policy layer, so the replace-only execution keys would silently start
    // inheriting from global. Refuse rather than change effective policy.
    if layer.scope == ConfigScope::Workspace
        && workspace_config_sets_policy(&layer.path)
        && !store.staged_workspace_sets_policy()
    {
        return Err(OrbitError::InvalidInput(format!(
            "cannot automatically remove the retired keys from {}: the file would be left holding \
             only [plugin_enablement], which stops it overriding the global \
             execution.codex.approval_policy, execution.codex.sandbox and execution.env.pass. \
             Set those keys explicitly in this workspace file (`orbit config set <key> <value>` \
             writes the workspace file), then rerun the repair; no config files were changed",
            redact_home_dir(&layer.path.display().to_string())
        )));
    }
    validate_edited(runtime, layer.scope, &store)?;
    Ok(Some(PlannedRepair {
        layer,
        store,
        removed_keys,
        written_keys,
    }))
}

/// Refuse while the file's `[[acts.allow]]` list still settles lines: only
/// the operator decides which of them become standing acts.
fn refuse_live_allow_list(
    runtime: &Base,
    document: &toml::Value,
    path: &Path,
) -> Result<(), OrbitError> {
    let listed = document
        .get("acts")
        .and_then(|acts| acts.get("allow"))
        .and_then(toml::Value::as_array)
        .is_some_and(|entries| !entries.is_empty());
    if !listed || StandingActs(runtime).list()?.legacy.is_empty() {
        return Ok(());
    }
    Err(OrbitError::InvalidInput(format!(
        "cannot automatically remove acts.allow from {}: its entries still settle lines on this \
         host. Add each one you still need with `orbit decision act add`, which retires the \
         list, or delete the [[acts.allow]] tables yourself, then rerun the repair; no config \
         files were changed",
        redact_home_dir(&path.display().to_string())
    )))
}

fn validate_edited(
    runtime: &Base,
    scope: ConfigScope,
    store: &ConfigStore,
) -> Result<(), OrbitError> {
    match scope {
        ConfigScope::Global => {
            store.validate()?;
            store.validate_global_with_workspace(&runtime.shared_root())
        }
        ConfigScope::Workspace => store.validate_workspace_with_global(&runtime.global_root()),
    }
}

fn config_layers(runtime: &Base) -> Vec<ConfigLayer> {
    let global = runtime.global_root().join("config.toml");
    let workspace = runtime.shared_root().join("config.toml");
    let mut layers = vec![ConfigLayer {
        path: global.clone(),
        scope: ConfigScope::Global,
    }];
    if workspace != global {
        layers.push(ConfigLayer {
            path: workspace,
            scope: ConfigScope::Workspace,
        });
    }
    layers
}

/// Specific diagnostic label for retired inert keys and empty tables that
/// Wave 1 removed from the compatibility layer.
fn retired_unknown_description(key: &str, document: Option<&toml::Value>) -> Option<&'static str> {
    let document = document?;
    if matches!(key, "runtime" | "operation")
        && document
            .get(key)
            .and_then(toml::Value::as_table)
            .is_some_and(toml::map::Map::is_empty)
    {
        return Some("retired empty table");
    }
    if let Some(crew) = key
        .strip_prefix("crews.")
        .and_then(|rest| rest.strip_suffix(".backend"))
        && document
            .get("crews")
            .and_then(toml::Value::as_table)
            .and_then(|crews| crews.get(crew.trim_matches('"')))
            .and_then(toml::Value::as_table)
            .and_then(|table| table.get("backend"))
            .and_then(toml::Value::as_str)
            .is_some_and(|value| value.trim() == "cli")
    {
        return Some("retired inert crew backend key");
    }
    None
}

fn disposition_label(disposition: CompatibilityConfigKeyDisposition) -> &'static str {
    match disposition {
        CompatibilityConfigKeyDisposition::Removed => "removed and ignored",
        CompatibilityConfigKeyDisposition::Deprecated => "deprecated",
        CompatibilityConfigKeyDisposition::DeprecatedValue => "deprecated value form",
    }
}

/// `config.toml.bak`, or `config.toml.bak.N` when that name is already taken.
fn allocate_backup(config: &Path) -> Result<PathBuf, OrbitError> {
    let parent = config.parent().ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "config path has no parent directory: {}",
            redact_home_dir(&config.display().to_string())
        ))
    })?;
    let name = config.file_name().ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "config path has no file name: {}",
            redact_home_dir(&config.display().to_string())
        ))
    })?;
    let name = name.to_string_lossy();
    let candidates = std::iter::once(parent.join(format!("{name}.bak")))
        .chain((1..1000).map(|index| parent.join(format!("{name}.bak.{index}"))));
    for candidate in candidates {
        if candidate.symlink_metadata().is_err() {
            return Ok(candidate);
        }
    }
    Err(OrbitError::InvalidInput(format!(
        "could not choose a backup name beside {}",
        redact_home_dir(&config.display().to_string())
    )))
}

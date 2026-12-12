/// Test-only gate directory (`ORBIT_TEST_CONFIG_WRITE_GATE`) for ordering
/// concurrent config writes deterministically: a point is active only when
/// `<point>.armed` exists there. A waiting point records `<point>.reached`
/// and blocks until `<point>.release` appears; a signal point only records
/// `<point>.reached`. Inert unless a test arms it. Only builds with
/// `test-support` compile it, so production builds ignore the variable.
#[cfg(feature = "test-support")]
pub(super) mod write_gate {
    use std::path::PathBuf;

    use orbit_common::Env;

    fn armed(env: &Env, point: &str) -> Option<PathBuf> {
        let dir = PathBuf::from(env.orbit_test_config_write_gate()?);
        dir.join(format!("{point}.armed")).exists().then_some(dir)
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "test-gate marker file in a scratch directory; durability is irrelevant"
    )]
    pub(in crate::app::config) fn wait(env: &Env, point: &str) {
        let Some(dir) = armed(env, point) else {
            return;
        };
        let _ = std::fs::write(dir.join(format!("{point}.reached")), b"reached");
        let release = dir.join(format!("{point}.release"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !release.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "test-gate marker file in a scratch directory; durability is irrelevant"
    )]
    pub(super) fn signal(env: &Env, point: &str) {
        if let Some(dir) = armed(env, point) {
            let _ = std::fs::write(dir.join(format!("{point}.reached")), b"reached");
        }
    }
}

use orbit_common::{Env, OrbitError};
use orbit_config::{
    ConfigRoots, ConfigScope, ConfigStore, ConfigValueSourceKind, WorkspaceInitMode,
    admit_config_key, load_effective_config,
};
use orbit_types::task::DecisionRequest;
use orbit_types::workflow::ResidentRight;
use serde_json::{Map, Value as JsonValue, json};
use std::path::PathBuf;

use super::path::{config_roots, global_config_path, workspace_config_path};
use super::provenance::fallback_preserves_effective;
use super::row::{CREW_FIELDS, CREW_REFERENCE_KEYS, crew_rows, effective_row};
use super::view::{crew_value, effective_value};
use crate::app::resident::{
    DefaultRightsCommit, DefaultRightsPlanInput, DefaultRightsWritePlan,
    RESIDENT_DEFAULT_RIGHTS_KEY, RESIDENT_SEATS_KEY, ResidentGrantCaller, ResidentSeats,
    plan_default_rights_change, raise_default_rights_grant_request, save_default_rights_record,
    sync_default_rights_holder_after_commit,
};
use crate::runtime::Base;
use crate::runtime::Host;
#[cfg(feature = "test-support")]
use crate::runtime::Run;
use crate::{ActorIdentity, Core};

/// How a write initializes a workspace `config.toml` that does not exist yet.
///
/// The default is fail-closed for the same reason `orbit config set` is: the
/// first workspace file switches the security-sensitive `execution.*` keys
/// away from global policy, so it is never created as a side effect of an
/// unrelated edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfigWriteInit {
    #[default]
    RequireExisting,
    SeedFromGlobal,
    Fresh,
}

impl ConfigWriteInit {
    /// Parse the wire token a caller sends, or `None` for an unknown one.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "" | "require-existing" => Some(Self::RequireExisting),
            "seed-from-global" => Some(Self::SeedFromGlobal),
            "fresh" => Some(Self::Fresh),
            _ => None,
        }
    }

    fn mode(self) -> WorkspaceInitMode {
        match self {
            Self::RequireExisting => WorkspaceInitMode::RequireExisting,
            Self::SeedFromGlobal => WorkspaceInitMode::SeedFromGlobal,
            Self::Fresh => WorkspaceInitMode::Fresh,
        }
    }
}

/// What one accepted write changed, for the caller's audit record and for the
/// row it re-renders.
#[derive(Debug, Clone)]
pub struct ConfigWriteOutcome {
    /// Value in force before the write, as JSON.
    pub old_value: JsonValue,
    /// Value in force after it.
    pub new_value: JsonValue,
    /// `global` or `workspace`: the file that was written.
    pub scope: &'static str,
    /// The written file.
    pub path: PathBuf,
    /// The re-resolved rows for the keys this write touched.
    pub rows: Vec<JsonValue>,
    /// Post-write diagnostic warnings (for example, `crews.<name>.env` sources
    /// missing from the current shell or a managed service).
    pub warnings: Vec<String>,
    /// Open or deduplicated `resident_authority` request when widening
    /// `resident.default_rights` from a non-operator caller changed nothing on disk.
    pub request: Option<Box<DecisionRequest>>,
    /// `true` when `request` reused an already-open equivalent request.
    pub deduplicated: bool,
}

/// Why a guarded config removal refused to clear a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigUnsetRefusal {
    /// Stable machine-readable refusal code.
    pub code: &'static str,
    /// Human-readable reason explaining why the value was preserved.
    pub message: String,
}

/// Result of a guarded config key removal that requires preserving the
/// effective value.
#[derive(Debug, Clone)]
pub enum GuardedConfigUnset {
    /// The key was cleared without changing the effective value.
    Unset(Box<ConfigWriteOutcome>),
    /// The key was preserved because removal would change or cannot predict
    /// the effective value.
    Refused(ConfigUnsetRefusal),
}

enum ConditionalEdit<T, R> {
    Save {
        value: T,
        default_rights_commit: Option<Box<DefaultRightsCommit>>,
    },
    Abort(R),
}

enum ConditionalWrite<T, R> {
    Saved(Box<ConfigStore>, T, Option<Box<DefaultRightsCommit>>),
    Aborted(R),
}

/// Whether a workspace transaction also holds the global file's write lock.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FallbackLock {
    /// Lock only the target file.
    Skip,
    /// For a workspace target, hold the global write lock around the whole
    /// transaction, so every global writer either saved before `edit` read
    /// the global fallback or waits until the workspace file is saved.
    Hold,
}

struct DefaultRightsEditArgs<'a, T> {
    env: &'a Env,
    roots: &'a ConfigRoots,
    actor: &'a ActorIdentity,
    caller: &'a ResidentGrantCaller,
    key: &'a str,
    scope: ConfigScope,
    init_mode: WorkspaceInitMode,
    before_layer_rights: Vec<ResidentRight>,
    before_effective: &'a JsonValue,
    old_value: T,
}

/// Write one key into `scope`'s file, admitting it exactly as `orbit config
/// set` would.
#[cfg(feature = "test-support")]
pub fn set_key(
    runtime: &Run,
    key: &str,
    value: &JsonValue,
    scope: ConfigScope,
    init: ConfigWriteInit,
) -> Result<ConfigWriteOutcome, OrbitError> {
    let core = crate::composition::core_for_command(crate::runtime::from_run(runtime.clone()));
    set_key_for_caller(
        &core,
        &ResidentGrantCaller::default(),
        key,
        value,
        scope,
        init,
    )
}

/// Write one key into `scope`'s file with caller context for policy-gated keys.
pub fn set_key_for_caller(
    core: &Core,
    caller: &ResidentGrantCaller,
    key: &str,
    value: &JsonValue,
    scope: ConfigScope,
    init: ConfigWriteInit,
) -> Result<ConfigWriteOutcome, OrbitError> {
    set_key_bound_for_caller(core, caller, key, value, scope, init, None)
}

pub(super) fn set_key_bound_for_caller(
    core: &Core,
    caller: &ResidentGrantCaller,
    key: &str,
    value: &JsonValue,
    scope: ConfigScope,
    init: ConfigWriteInit,
    expected: Option<&JsonValue>,
) -> Result<ConfigWriteOutcome, OrbitError> {
    admit_config_key(key)?;
    let literal = toml_literal(value)?;
    set_key_literal_bound_for_caller(core, caller, key, &literal, scope, init, expected)
}

/// Write a raw TOML literal, falling back to a plain string when it does not
/// parse as one. This preserves the local CLI's value syntax while sharing
/// the typed JSON write's admission, transaction, and outcome.
#[cfg(feature = "test-support")]
pub fn set_key_literal(
    runtime: &Run,
    key: &str,
    literal: &str,
    scope: ConfigScope,
    init: ConfigWriteInit,
) -> Result<ConfigWriteOutcome, OrbitError> {
    let core = crate::composition::core_for_command(crate::runtime::from_run(runtime.clone()));
    set_key_literal_for_caller(
        &core,
        &ResidentGrantCaller::default(),
        key,
        literal,
        scope,
        init,
    )
}

/// Write a raw TOML literal with caller context for policy-gated keys such as
/// `resident.default_rights`.
pub fn set_key_literal_for_caller(
    core: &Core,
    caller: &ResidentGrantCaller,
    key: &str,
    literal: &str,
    scope: ConfigScope,
    init: ConfigWriteInit,
) -> Result<ConfigWriteOutcome, OrbitError> {
    set_key_literal_bound_for_caller(core, caller, key, literal, scope, init, None)
}

fn set_key_literal_bound_for_caller(
    core: &Core,
    caller: &ResidentGrantCaller,
    key: &str,
    literal: &str,
    scope: ConfigScope,
    init: ConfigWriteInit,
    expected: Option<&JsonValue>,
) -> Result<ConfigWriteOutcome, OrbitError> {
    write_scalar_key_for_caller(core, caller, key, scope, init, expected, |store, roots| {
        store.set_value(key, literal)?;
        match scope {
            ConfigScope::Global => {
                store.validate()?;
                store.validate_global_for_set(key, roots.workspace())?;
            }
            ConfigScope::Workspace => {
                store.validate_workspace_for_set(key, roots.global())?;
            }
        }
        if key == RESIDENT_SEATS_KEY {
            let staged_seats = match scope {
                ConfigScope::Global => store.snapshot()?.resident_seats,
                ConfigScope::Workspace => store
                    .staged_workspace_effective_value(key, roots.global())?
                    .map(serde_json::from_value::<std::collections::BTreeMap<String, String>>)
                    .transpose()
                    .map_err(|error| {
                        OrbitError::InvalidInput(format!("invalid {RESIDENT_SEATS_KEY}: {error}"))
                    })?
                    .unwrap_or_default(),
            };
            ResidentSeats(core.runtime()).validate_owned_seats(&staged_seats)?;
        }
        Ok(())
    })
}

/// Clear one key from `scope`'s file so the layer below takes over again.
#[cfg(feature = "test-support")]
pub fn unset_key(
    runtime: &Run,
    key: &str,
    scope: ConfigScope,
) -> Result<ConfigWriteOutcome, OrbitError> {
    let core = crate::composition::core_for_command(crate::runtime::from_run(runtime.clone()));
    unset_key_for_caller(&core, &ResidentGrantCaller::default(), key, scope)
}

/// Clear one key from `scope`'s file with caller context for policy-gated keys.
pub fn unset_key_for_caller(
    core: &Core,
    caller: &ResidentGrantCaller,
    key: &str,
    scope: ConfigScope,
) -> Result<ConfigWriteOutcome, OrbitError> {
    write_scalar_key_for_caller(
        core,
        caller,
        key,
        scope,
        ConfigWriteInit::RequireExisting,
        None,
        |store, roots| {
            if !store.unset_value(key)? {
                return Err(OrbitError::InvalidInput(format!(
                    "'{key}' is not set in the {} config; nothing to clear",
                    scope.label()
                )));
            }
            validate_store(roots, scope, store)
        },
    )
}

fn write_scalar_key_for_caller(
    core: &Core,
    caller: &ResidentGrantCaller,
    key: &str,
    scope: ConfigScope,
    init: ConfigWriteInit,
    expected: Option<&JsonValue>,
    mutate: impl FnOnce(&mut ConfigStore, &ConfigRoots) -> Result<(), OrbitError>,
) -> Result<ConfigWriteOutcome, OrbitError> {
    admit_config_key(key)?;
    let runtime = core.runtime();
    let roots = config_roots(runtime.base());
    let result = write_store_conditional(
        runtime.base(),
        scope,
        init,
        if expected.is_some() {
            FallbackLock::Hold
        } else {
            default_rights_fallback_lock(key)
        },
        |store| {
            let old_value = effective_value(runtime.base(), key)?;
            if expected.is_some_and(|expected| expected != &old_value) {
                return Err(OrbitError::PolicyDenied(format!(
                    "consensus_lapsed: `{key}` changed since the request named its old value"
                )));
            }
            let before_layer_rights = default_rights_layer_before(key, store)?;
            mutate(store, &roots)?;
            finish_default_rights_edit(
                DefaultRightsEditArgs {
                    env: runtime.base().env(),
                    roots: &roots,
                    actor: runtime.base().actor(),
                    caller,
                    key,
                    scope,
                    init_mode: init.mode(),
                    before_layer_rights,
                    before_effective: &old_value,
                    old_value: old_value.clone(),
                },
                store,
            )
        },
    )?;
    match result {
        ConditionalWrite::Saved(store, old_value, commit) => {
            if let Some(commit) = &commit {
                sync_default_rights_holder_after_commit(core, commit);
            }
            write_outcome(
                runtime.host(),
                scope,
                store.path().to_path_buf(),
                old_value,
                &[key.to_string()],
                None,
                false,
            )
        }
        ConditionalWrite::Aborted((old_value, plan)) => {
            let (request, deduplicated) = raise_default_rights_grant_request(core, caller, plan)?;
            write_outcome(
                runtime.host(),
                scope,
                scope_config_path(&roots, scope),
                old_value,
                &[key.to_string()],
                Some(Box::new(request)),
                deduplicated,
            )
        }
    }
}

/// Clear one key from `scope`'s file only when its admitted current effective
/// value still equals its admitted current removal fallback.
///
/// Re-resolves the layered configuration under the target file's write lock,
/// and for a workspace target under the global file's write lock as well, so a
/// concurrent edit to either layer cannot turn bulk cleanup into a silent
/// effective-value change: a global write either lands before the fallback is
/// read (and the unset refuses) or waits until the workspace file is saved.
/// An unknown (`None`) or mismatched fallback refuses without modifying the
/// file.
pub fn unset_key_preserving_effective(
    core: &Core,
    key: &str,
    scope: ConfigScope,
) -> Result<GuardedConfigUnset, OrbitError> {
    let runtime = core.runtime();
    admit_config_key(key)?;
    let expected_layer = match scope {
        ConfigScope::Workspace if runtime.base().shared_root() != runtime.base().global_root() => {
            ConfigValueSourceKind::Workspace
        }
        _ => ConfigValueSourceKind::Global,
    };
    let result = write_store_conditional(
        runtime.base(),
        scope,
        ConfigWriteInit::RequireExisting,
        FallbackLock::Hold,
        |store| {
            if !store.is_key_set(key) {
                return Err(OrbitError::InvalidInput(format!(
                    "'{key}' is not set in the {} config; nothing to clear",
                    scope.label()
                )));
            }
            let effective = load_effective_config(
                runtime.base().execution_env_policy().process_env(),
                &config_roots(runtime.base()),
            )?;
            let Some(entry) = effective.values().iter().find(|entry| entry.key == key) else {
                return Ok(ConditionalEdit::Abort(ConfigUnsetRefusal {
                    code: "unknown_fallback",
                    message: format!(
                        "removal fallback for '{key}' is unknown; {} value preserved",
                        scope.label()
                    ),
                }));
            };
            if entry.source.kind() != expected_layer {
                return Ok(ConditionalEdit::Abort(ConfigUnsetRefusal {
                    code: "effective_source_changed",
                    message: format!(
                        "'{key}' currently resolves from {} rather than {}; {} value preserved",
                        entry.source.kind().label(),
                        expected_layer.label(),
                        scope.label()
                    ),
                }));
            }
            let Some(fallback) = entry.fallback.as_ref() else {
                return Ok(ConditionalEdit::Abort(ConfigUnsetRefusal {
                    code: "unknown_fallback",
                    message: format!(
                        "removal fallback for '{key}' is unknown; {} value preserved",
                        scope.label()
                    ),
                }));
            };
            if !fallback_preserves_effective(entry, expected_layer) {
                return Ok(ConditionalEdit::Abort(ConfigUnsetRefusal {
                    code: "effective_value_would_change",
                    message: format!(
                        "removing '{key}' from the {} config would change the effective value from {} to {} ({}); value preserved",
                        scope.label(),
                        entry.value,
                        fallback.value,
                        fallback.layer.label()
                    ),
                }));
            }
            let old_value = entry.value.clone();
            let before_layer_rights = default_rights_layer_before(key, store)?;
            if !store.unset_value(key)? {
                return Err(OrbitError::InvalidInput(format!(
                    "'{key}' is not set in the {} config; nothing to clear",
                    scope.label()
                )));
            }
            let effective_change_refusal = || ConfigUnsetRefusal {
                code: "effective_value_would_change",
                message: format!(
                    "removing '{key}' from the {} config would change the effective configuration; value preserved",
                    scope.label()
                ),
            };
            // The staged document is what a reload will see: the removal
            // can empty an implicit dotted table that serialization
            // omits, leaving a file that no longer layers as policy. That
            // is judged before admission, because the admission reload
            // then discards the file and may reject a global value it had
            // masked; the refusal must not depend on that error.
            if scope == ConfigScope::Workspace && !store.staged_workspace_sets_policy() {
                return Ok(ConditionalEdit::Abort(effective_change_refusal()));
            }
            let roots = config_roots(runtime.base());
            validate_store(&roots, scope, store)?;
            if scope == ConfigScope::Workspace {
                let staged_value =
                    store.staged_workspace_effective_value(key, &runtime.base().global_root())?;
                if staged_value.is_some_and(|value| value != old_value) {
                    return Ok(ConditionalEdit::Abort(effective_change_refusal()));
                }
            }
            let caller = ResidentGrantCaller::default();
            match finish_default_rights_edit(
                DefaultRightsEditArgs {
                    env: runtime.base().env(),
                    roots: &roots,
                    actor: runtime.base().actor(),
                    caller: &caller,
                    key,
                    scope,
                    init_mode: WorkspaceInitMode::RequireExisting,
                    before_layer_rights,
                    before_effective: &old_value,
                    old_value: (),
                },
                store,
            )? {
                ConditionalEdit::Save {
                    default_rights_commit,
                    ..
                } => Ok(ConditionalEdit::Save {
                    value: old_value,
                    default_rights_commit,
                }),
                ConditionalEdit::Abort(_) => Ok(ConditionalEdit::Abort(effective_change_refusal())),
            }
        },
    )?;
    match result {
        ConditionalWrite::Saved(store, old_value, commit) => {
            if let Some(commit) = &commit {
                sync_default_rights_holder_after_commit(core, commit);
            }
            Ok(GuardedConfigUnset::Unset(Box::new(write_outcome(
                runtime.host(),
                scope,
                store.path().to_path_buf(),
                old_value,
                &[key.to_string()],
                None,
                false,
            )?)))
        }
        ConditionalWrite::Aborted(refusal) => Ok(GuardedConfigUnset::Refused(refusal)),
    }
}

/// Create or edit one crew table. Only the supplied fields are written; a
/// field whose value is JSON null is cleared.
pub fn set_crew(
    runtime: &Host,
    name: &str,
    fields: &Map<String, JsonValue>,
    scope: ConfigScope,
    init: ConfigWriteInit,
) -> Result<ConfigWriteOutcome, OrbitError> {
    if fields.is_empty() {
        return Err(OrbitError::InvalidInput(format!(
            "no crew fields supplied for '{name}'; expected one of: {}",
            CREW_FIELDS.join(", ")
        )));
    }
    let keys = fields
        .keys()
        .map(|field| format!("crews.{name}.{field}"))
        .collect::<Vec<_>>();
    for key in &keys {
        admit_config_key(key)?;
    }
    let (store, old_value) = write_store(runtime.base(), scope, init, |store| {
        let old_value = crew_value(runtime, name)?;
        for (field, value) in fields {
            let key = format!("crews.{name}.{field}");
            if value.is_null() {
                store.unset_value(&key)?;
            } else {
                store.set_value(&key, &toml_literal(value)?)?;
            }
        }
        validate_store(&config_roots(runtime.base()), scope, store)?;
        for key in &keys {
            match scope {
                ConfigScope::Global => {
                    store.validate_global_for_set(key, &runtime.base().shared_root())?;
                }
                ConfigScope::Workspace => {
                    let global_root = runtime.base().global_root();
                    store.validate_workspace_for_set(key, &global_root)?;
                }
            }
        }
        Ok(old_value)
    })?;
    write_outcome(
        runtime,
        scope,
        store.path().to_path_buf(),
        old_value,
        &keys,
        None,
        false,
    )
}

/// Delete one crew table, refusing while a `workflow.*` key still names it.
pub fn delete_crew(
    runtime: &Host,
    name: &str,
    scope: ConfigScope,
) -> Result<ConfigWriteOutcome, OrbitError> {
    let (store, old_value) = write_store(
        runtime.base(),
        scope,
        ConfigWriteInit::RequireExisting,
        |store| {
            let effective = load_effective_config(
                runtime.base().execution_env_policy().process_env(),
                &config_roots(runtime.base()),
            )?;
            let referenced_by = CREW_REFERENCE_KEYS
                .iter()
                .filter(|key| {
                    effective
                        .value_for(key)
                        .and_then(|value| value.as_str().map(str::to_string))
                        .as_deref()
                        == Some(name)
                })
                .copied()
                .collect::<Vec<_>>();
            if !referenced_by.is_empty() {
                return Err(OrbitError::InvalidInput(format!(
                    "crew '{name}' is named by {}; point {} at another crew before deleting it",
                    referenced_by.join(" and "),
                    if referenced_by.len() == 1 {
                        "it"
                    } else {
                        "them"
                    },
                )));
            }
            let old_value = crew_value(runtime, name)?;
            if !store.remove_crew_table(name)? {
                return Err(OrbitError::InvalidInput(format!(
                    "crew '{name}' is not defined in the {} config",
                    scope.label()
                )));
            }
            validate_store(&config_roots(runtime.base()), scope, store)?;
            Ok(old_value)
        },
    )?;
    write_outcome(
        runtime,
        scope,
        store.path().to_path_buf(),
        old_value,
        &[],
        None,
        false,
    )
}

fn validate_store(
    roots: &ConfigRoots,
    scope: ConfigScope,
    store: &ConfigStore,
) -> Result<(), OrbitError> {
    match scope {
        ConfigScope::Global => {
            store.validate()?;
            store.validate_global_with_workspace(roots.workspace())
        }
        ConfigScope::Workspace => store.validate_workspace_with_global(roots.global()),
    }
}

/// One write of `scope`'s file as a transaction: under the file's write lock,
/// open it, let `edit` mutate and validate the staged document, then save
/// exactly what was validated. A concurrent writer of the same file waits for
/// the lock, so neither edit erases the other.
fn write_store<T>(
    runtime: &Base,
    scope: ConfigScope,
    init: ConfigWriteInit,
    edit: impl FnOnce(&mut ConfigStore) -> Result<T, OrbitError>,
) -> Result<(ConfigStore, T), OrbitError> {
    match write_store_conditional(runtime, scope, init, FallbackLock::Skip, |store| {
        edit(store).map(
            |value| ConditionalEdit::<T, std::convert::Infallible>::Save {
                value,
                default_rights_commit: None,
            },
        )
    })? {
        ConditionalWrite::Saved(store, value, _) => Ok((*store, value)),
        ConditionalWrite::Aborted(never) => match never {},
    }
}

/// Locked config transaction whose `edit` may refuse before saving, leaving
/// the underlying file untouched.
fn write_store_conditional<T, R>(
    runtime: &Base,
    scope: ConfigScope,
    init: ConfigWriteInit,
    fallback_lock: FallbackLock,
    edit: impl FnOnce(&mut ConfigStore) -> Result<ConditionalEdit<T, R>, OrbitError>,
) -> Result<ConditionalWrite<T, R>, OrbitError> {
    if scope == ConfigScope::Workspace {
        let cwd = std::env::current_dir().map_err(|err| OrbitError::Io(err.to_string()))?;
        // `--root` pins global and shared to one directory. `ORBIT_ROOT` is
        // detected inside the refusal. Either one may name the workspace, as
        // may an explicit workspace selector the composition layer resolved.
        let explicit_root = runtime.global_root() == runtime.shared_root()
            || runtime.workspace_explicitly_selected();
        crate::runtime::refuse_indirect_uninitialized_caller_orbit(
            runtime.env(),
            &cwd,
            &runtime.shared_root(),
            explicit_root,
        )?;
    }
    let path = match scope {
        ConfigScope::Global => global_config_path(runtime),
        ConfigScope::Workspace => workspace_config_path(runtime),
    };
    #[cfg(feature = "test-support")]
    let env = runtime.execution_env_policy().process_env();
    let transaction = || {
        ConfigStore::with_write_lock(&path, || {
            let mut store = match scope {
                ConfigScope::Global => ConfigStore::open(
                    runtime.execution_env_policy().process_env(),
                    ConfigScope::Global,
                    path.clone(),
                )?,
                ConfigScope::Workspace => ConfigStore::open_for_workspace_set(
                    runtime.execution_env_policy().process_env(),
                    path.clone(),
                    &global_config_path(runtime),
                    init.mode(),
                )?,
            };
            match edit(&mut store)? {
                ConditionalEdit::Save {
                    value: edited,
                    default_rights_commit,
                } => {
                    #[cfg(feature = "test-support")]
                    write_gate::wait(
                        env,
                        match scope {
                            ConfigScope::Global => "global-before-save",
                            ConfigScope::Workspace => "workspace-before-save",
                        },
                    );
                    store.save()?;
                    if let Some(commit) = &default_rights_commit {
                        save_default_rights_record(commit)?;
                    }
                    Ok(ConditionalWrite::Saved(
                        Box::new(store),
                        edited,
                        default_rights_commit,
                    ))
                }
                ConditionalEdit::Abort(refusal) => Ok(ConditionalWrite::Aborted(refusal)),
            }
        })
    };
    if scope == ConfigScope::Workspace && fallback_lock == FallbackLock::Hold {
        // Global before workspace, the order every multi-file config writer
        // takes, so two such writers never wait on each other. The lock is
        // reentrant when both scopes name one file.
        #[cfg(feature = "test-support")]
        write_gate::signal(env, "workspace-fallback-lock");
        ConfigStore::with_write_lock(&global_config_path(runtime), transaction)
    } else {
        transaction()
    }
}

fn write_outcome(
    runtime: &Host,
    scope: ConfigScope,
    path: PathBuf,
    old_value: JsonValue,
    keys: &[String],
    request: Option<Box<DecisionRequest>>,
    deduplicated: bool,
) -> Result<ConfigWriteOutcome, OrbitError> {
    let env = runtime.base().env();
    let effective = load_effective_config(env, &config_roots(runtime.base()))?;
    let values = effective.values();
    let rows = keys
        .iter()
        .filter_map(|key| values.iter().find(|entry| &entry.key == key))
        .map(effective_row)
        .collect::<Vec<_>>();
    let new_value = match keys.first() {
        Some(key) if keys.len() == 1 => effective.value_for(key).unwrap_or(JsonValue::Null),
        Some(key) => {
            let name = key
                .strip_prefix("crews.")
                .and_then(|rest| rest.rsplit_once('.'))
                .map(|(name, _)| name)
                .unwrap_or_default();
            crew_rows(runtime, values)
                .into_iter()
                .find(|crew| crew["name"] == json!(name))
                .unwrap_or(JsonValue::Null)
        }
        None => JsonValue::Null,
    };
    let warnings = if request.is_none() {
        let global_root = runtime.base().global_root();
        keys.iter()
            .filter_map(|key| effective.value_for(key).map(|value| (key, value)))
            .flat_map(|(key, value)| {
                orbit_runtime::host::service_environment::crew_env_config_write_warnings_for_root(
                    &global_root,
                    key,
                    &value,
                    env,
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(ConfigWriteOutcome {
        old_value,
        new_value,
        scope: scope.label(),
        path,
        rows,
        warnings,
        request,
        deduplicated,
    })
}

fn scope_config_path(roots: &ConfigRoots, scope: ConfigScope) -> PathBuf {
    match scope {
        ConfigScope::Global => roots.global().join("config.toml"),
        ConfigScope::Workspace => roots.workspace().join("config.toml"),
    }
}

fn default_rights_fallback_lock(key: &str) -> FallbackLock {
    if key == RESIDENT_DEFAULT_RIGHTS_KEY {
        FallbackLock::Hold
    } else {
        FallbackLock::Skip
    }
}

fn default_rights_layer_before(
    key: &str,
    store: &ConfigStore,
) -> Result<Vec<ResidentRight>, OrbitError> {
    if key != RESIDENT_DEFAULT_RIGHTS_KEY {
        return Ok(Vec::new());
    }
    Ok(store.snapshot()?.resident_default_rights)
}

fn rights_from_json(value: &JsonValue) -> Result<Vec<ResidentRight>, OrbitError> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    serde_json::from_value(value.clone()).map_err(|err| {
        OrbitError::InvalidInput(format!(
            "invalid {RESIDENT_DEFAULT_RIGHTS_KEY} value: {err}"
        ))
    })
}

fn finish_default_rights_edit<T>(
    args: DefaultRightsEditArgs<'_, T>,
    store: &ConfigStore,
) -> Result<ConditionalEdit<T, (T, DefaultRightsWritePlan)>, OrbitError> {
    if args.key != RESIDENT_DEFAULT_RIGHTS_KEY {
        return Ok(ConditionalEdit::Save {
            value: args.old_value,
            default_rights_commit: None,
        });
    }
    let after_layer_rights = store.snapshot()?.resident_default_rights;
    let (before_rights, after_effective_rights) = match args.scope {
        ConfigScope::Global => (args.before_layer_rights.clone(), after_layer_rights.clone()),
        ConfigScope::Workspace => {
            let before_rights = rights_from_json(args.before_effective)?;
            let after_effective_rights =
                match store.staged_workspace_effective_value(args.key, args.roots.global())? {
                    Some(value) => rights_from_json(&value)?,
                    None => after_layer_rights.clone(),
                };
            (before_rights, after_effective_rights)
        }
    };
    let plan = plan_default_rights_change(
        args.caller,
        DefaultRightsPlanInput {
            env: args.env,
            roots: args.roots,
            actor: args.actor,
            scope: args.scope,
            init_mode: args.init_mode,
            before_rights: &before_rights,
            before_layer_rights: &args.before_layer_rights,
            after_effective_rights: &after_effective_rights,
            after_layer_rights: &after_layer_rights,
        },
    )?;
    match plan {
        DefaultRightsWritePlan::Apply(commit) => Ok(ConditionalEdit::Save {
            value: args.old_value,
            default_rights_commit: Some(Box::new(commit)),
        }),
        plan @ DefaultRightsWritePlan::RaiseRequest { .. } => {
            Ok(ConditionalEdit::Abort((args.old_value, plan)))
        }
    }
}

/// Render a JSON value as the TOML literal `ConfigStore::set_value` parses.
///
/// Typed input stays typed: a JSON string is quoted so a value like `"true"`
/// is written as a string rather than inferred as a boolean, and an array is
/// written as a TOML array rather than as its debug spelling.
fn toml_literal(value: &JsonValue) -> Result<String, OrbitError> {
    Ok(json_to_toml(value)?.to_string())
}

fn json_to_toml(value: &JsonValue) -> Result<toml::Value, OrbitError> {
    Ok(match value {
        JsonValue::Null => {
            return Err(OrbitError::InvalidInput(
                "value is not representable in config.toml: TOML has no null value".into(),
            ));
        }
        JsonValue::Bool(value) => toml::Value::Boolean(*value),
        JsonValue::Number(number) => {
            if let Some(integer) = number.as_i64() {
                toml::Value::Integer(integer)
            } else if let Some(float) = number.as_f64().filter(|_| number.is_f64()) {
                toml::Value::Float(float)
            } else {
                return Err(OrbitError::InvalidInput(
                    "value is not representable in config.toml: integer is outside the signed 64-bit range"
                        .into(),
                ));
            }
        }
        JsonValue::String(value) => toml::Value::String(value.clone()),
        JsonValue::Array(values) => {
            toml::Value::Array(values.iter().map(json_to_toml).collect::<Result<_, _>>()?)
        }
        // Build tables from JSON keys directly so only JSON value types cross this boundary.
        JsonValue::Object(fields) => toml::Value::Table(
            fields
                .iter()
                .map(|(key, value)| json_to_toml(value).map(|value| (key.clone(), value)))
                .collect::<Result<_, _>>()?,
        ),
    })
}

#[cfg(feature = "test-support")]
use super::write_gate;
use super::{
    ActorIdentity, Base, ConfigRoots, ConfigScope, ConfigStore, ConfigWriteInit,
    ConfigWriteOutcome, DecisionRequest, DefaultRightsCommit, DefaultRightsPlanInput,
    DefaultRightsWritePlan, EnvSnapshot, Host, JsonValue, OrbitError, PathBuf,
    RESIDENT_DEFAULT_RIGHTS_KEY, ResidentGrantCaller, ResidentRight, WorkspaceInitMode,
    config_roots, crew_rows, effective_row, global_config_path, json, plan_default_rights_change,
    save_default_rights_record, workspace_config_path,
};

pub(super) enum ConditionalEdit<T, R> {
    Save {
        value: T,
        default_rights_commit: Option<Box<DefaultRightsCommit>>,
    },
    Abort(R),
}

pub(super) enum ConditionalWrite<T, R> {
    Saved(Box<ConfigStore>, T, Option<Box<DefaultRightsCommit>>),
    Aborted(R),
}

/// Whether a workspace transaction also holds the global file's write lock.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FallbackLock {
    /// Lock only the target file.
    Skip,
    /// For a workspace target, hold the global write lock around the whole
    /// transaction, so every global writer either saved before `edit` read
    /// the global fallback or waits until the workspace file is saved.
    Hold,
}

pub(super) struct DefaultRightsEditArgs<'a, T> {
    pub(super) env: &'a EnvSnapshot,
    pub(super) roots: &'a ConfigRoots,
    pub(super) actor: &'a ActorIdentity,
    pub(super) caller: &'a ResidentGrantCaller,
    pub(super) key: &'a str,
    pub(super) scope: ConfigScope,
    pub(super) init_mode: WorkspaceInitMode,
    pub(super) before_layer_rights: Vec<ResidentRight>,
    pub(super) before_effective: &'a JsonValue,
    pub(super) old_value: T,
}

pub(super) fn validate_store(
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
pub(super) fn write_store<T>(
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
pub(super) fn write_store_conditional<T, R>(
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
    let write_gate = runtime.environment().config_write_gate.as_deref();
    let transaction = || {
        ConfigStore::with_write_lock(&path, || {
            let mut store = match scope {
                ConfigScope::Global => runtime
                    .environment()
                    .config()
                    .open_config(ConfigScope::Global, path.clone())?,
                ConfigScope::Workspace => runtime.environment().config().open_workspace_config(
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
                        write_gate,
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
        write_gate::signal(write_gate, "workspace-fallback-lock");
        ConfigStore::with_write_lock(&global_config_path(runtime), transaction)
    } else {
        transaction()
    }
}

pub(super) fn write_outcome(
    runtime: &Host,
    scope: ConfigScope,
    path: PathBuf,
    old_value: JsonValue,
    keys: &[String],
    request: Option<Box<DecisionRequest>>,
    deduplicated: bool,
) -> Result<ConfigWriteOutcome, OrbitError> {
    let env = runtime.base().env();
    let effective = runtime
        .base()
        .environment()
        .config()
        .effective_config(&config_roots(runtime.base()))?;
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

pub(super) fn scope_config_path(roots: &ConfigRoots, scope: ConfigScope) -> PathBuf {
    match scope {
        ConfigScope::Global => roots.global().join("config.toml"),
        ConfigScope::Workspace => roots.workspace().join("config.toml"),
    }
}

pub(super) fn default_rights_fallback_lock(key: &str) -> FallbackLock {
    if key == RESIDENT_DEFAULT_RIGHTS_KEY {
        FallbackLock::Hold
    } else {
        FallbackLock::Skip
    }
}

pub(super) fn default_rights_layer_before(
    key: &str,
    store: &ConfigStore,
) -> Result<Vec<ResidentRight>, OrbitError> {
    if key != RESIDENT_DEFAULT_RIGHTS_KEY {
        return Ok(Vec::new());
    }
    Ok(store.snapshot()?.resident_default_rights)
}

pub(super) fn rights_from_json(value: &JsonValue) -> Result<Vec<ResidentRight>, OrbitError> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    serde_json::from_value(value.clone()).map_err(|err| {
        OrbitError::InvalidInput(format!(
            "invalid {RESIDENT_DEFAULT_RIGHTS_KEY} value: {err}"
        ))
    })
}

pub(super) fn finish_default_rights_edit<T>(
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

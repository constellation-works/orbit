#[cfg(feature = "test-support")]
use super::Run;
use super::{
    ConditionalEdit, ConditionalWrite, ConfigRoots, ConfigScope, ConfigStore,
    ConfigValueSourceKind, Core, DecisionRequest, DefaultRightsEditArgs, FallbackLock, JsonValue,
    OrbitError, PathBuf, RESIDENT_SEATS_KEY, ResidentGrantCaller, ResidentSeats, WorkspaceInitMode,
    admit_config_key, config_roots, default_rights_fallback_lock, default_rights_layer_before,
    effective_value, fallback_preserves_effective, finish_default_rights_edit,
    raise_default_rights_grant_request, scope_config_path, sync_default_rights_holder_after_commit,
    validate_store, write_outcome, write_store_conditional,
};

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

    pub(super) fn mode(self) -> WorkspaceInitMode {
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

/// The setting that lets an agent session link a pull request to a task.
const AGENT_LINK_KEY: &str = "machine.delivery.agent_link";

/// Only the operator's own command changes [`AGENT_LINK_KEY`]. The setting
/// widens who may write a delivery link, so a session, a tool call or an
/// agent's shell that could set it would admit itself.
fn admit_key_writer(
    env: &orbit_common::Env,
    caller: &ResidentGrantCaller,
    key: &str,
) -> Result<(), OrbitError> {
    if key != AGENT_LINK_KEY || caller.is_native_operator(env) {
        return Ok(());
    }
    Err(OrbitError::CapabilityDenied(format!(
        "only the operator changes `{AGENT_LINK_KEY}`, with their own `orbit config set \
         --global {AGENT_LINK_KEY} <true|false>`"
    )))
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
    let core = crate::composition::core_for_command(runtime.clone());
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

pub(in crate::app::config) fn set_key_bound_for_caller(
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
    let core = crate::composition::core_for_command(runtime.clone());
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
            ResidentSeats(core.run()?).validate_owned_seats(&staged_seats)?;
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
    let core = crate::composition::core_for_command(runtime.clone());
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
    let runtime = core.host()?;
    admit_key_writer(
        runtime.base().environment().tool_dispatch_environment(),
        caller,
        key,
    )?;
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
                    "config_lapsed: `{key}` changed since the request named its old value"
                )));
            }
            let before_layer_rights = default_rights_layer_before(key, store)?;
            mutate(store, &roots)?;
            finish_default_rights_edit(
                DefaultRightsEditArgs {
                    env: runtime.base().environment().tool_dispatch_environment(),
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
                runtime,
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
                runtime,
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
    let runtime = core.host()?;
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
            let effective = runtime
                .base()
                .environment()
                .config()
                .effective_config(&config_roots(runtime.base()))?;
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
                    env: runtime.base().environment().tool_dispatch_environment(),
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
                runtime,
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

/// Render a JSON value as the TOML literal `ConfigStore::set_value` parses.
///
/// Typed input stays typed: a JSON string is quoted so a value like `"true"`
/// is written as a string rather than inferred as a boolean, and an array is
/// written as a TOML array rather than as its debug spelling.
pub(super) fn toml_literal(value: &JsonValue) -> Result<String, OrbitError> {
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

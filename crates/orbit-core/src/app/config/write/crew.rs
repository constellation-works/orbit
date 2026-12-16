use super::{
    CREW_FIELDS, CREW_REFERENCE_KEYS, ConfigScope, ConfigWriteInit, ConfigWriteOutcome, Host,
    JsonValue, Map, OrbitError, admit_config_key, config_roots, crew_value, toml_literal,
    validate_store, write_outcome, write_store,
};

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
            let effective = runtime
                .base()
                .environment()
                .config()
                .effective_config(&config_roots(runtime.base()))?;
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

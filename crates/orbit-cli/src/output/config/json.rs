use orbit_config::{
    ConfigKeyTier, ConfigSection, ConfigSnapshot, ConfigStore, EffectiveConfigValue,
    describe_config_key,
};
use orbit_core::app::config::ConfigShowRoots;
use serde_json::{Map, Value as JsonValue, json};

use super::text::scoped_state;

pub(super) fn effective_json(
    roots: &ConfigShowRoots,
    values: &[EffectiveConfigValue],
) -> JsonValue {
    let mut settings = Map::new();
    let mut provenance = Map::new();
    for entry in values {
        settings.insert(entry.key.clone(), entry.value.clone());
        // `provenance` is the per-key record: the pre-existing `scope`/`path`
        // fields keep their meaning and position, and the grouping, registry
        // description, three-way state, and shadowed layers are added
        // alongside them rather than in a parallel map.
        provenance.insert(entry.key.clone(), effective_provenance_json(entry));
    }
    let global_path = roots.global_root.join("config.toml");
    let workspace_path = roots.shared_root.join("config.toml");
    let global_exists = roots.global_exists;
    let workspace_exists = roots.workspace_exists;
    let config_path = if workspace_exists {
        &workspace_path
    } else {
        &global_path
    };

    json!({
        "source": {
            "scope": "effective",
            "global_path": global_path.to_string_lossy(),
            "global_exists": global_exists,
            "workspace_path": workspace_path.to_string_lossy(),
            "workspace_exists": workspace_exists,
        },
        "shadowed_global_path": JsonValue::Null,
        "settings": settings,
        "provenance": provenance,
        "workspace_binding": workspace_binding_json(roots),
        "execution_env_inherit": false,
        "global_root": roots.global_root.to_string_lossy(),
        "shared_root": roots.shared_root.to_string_lossy(),
        "local_root": roots.local_root.to_string_lossy(),
        "config_path": config_path.to_string_lossy(),
        "persistence": roots.persistence,
    })
}

pub(super) fn scoped_json(
    roots: &ConfigShowRoots,
    store: &ConfigStore,
    snapshot: &ConfigSnapshot,
    settings: &[(&'static str, JsonValue)],
) -> JsonValue {
    let mut settings_obj = Map::new();
    let mut provenance = Map::new();
    for (key, value) in settings {
        settings_obj.insert((*key).to_string(), value.clone());
        provenance.insert(
            (*key).to_string(),
            scoped_provenance_json(store, key, value),
        );
    }

    // `global_root`/`shared_root`/`local_root`/`config_path`/`persistence`
    // stay top-level (not nested under a `derived` object) because an
    // existing contract test (`worktree_resolution.rs`) already asserts on
    // `shared_root`/`local_root` at the top level of `config show --json`,
    // and explicitly forbids reintroducing renamed aliases for them. The
    // grouped `Paths` section the task asks for is rendered in the human-
    // readable text output below; the JSON shape keeps these pre-existing
    // field names and positions unchanged.
    json!({
        "source": {
            "scope": store.scope().label(),
            "path": store.path().to_string_lossy(),
            "exists": roots.store_exists,
        },
        "shadowed_global_path": JsonValue::Null,
        "settings": settings_obj,
        "provenance": provenance,
        "workspace_binding": workspace_binding_json(roots),
        "execution_env_inherit": snapshot.execution_env_inherit,
        "global_root": roots.global_root.to_string_lossy(),
        "shared_root": roots.shared_root.to_string_lossy(),
        "local_root": roots.local_root.to_string_lossy(),
        "config_path": store.path().to_string_lossy(),
        "persistence": roots.persistence,
    })
}

/// Per-key metadata for `--json`: the existing `scope`/`path` provenance plus
/// the section, description, state, and shadowed layers the text view reads.
fn effective_provenance_json(entry: &EffectiveConfigValue) -> JsonValue {
    let mut object = Map::new();
    object.insert(
        "scope".to_string(),
        json!(entry.source.kind().label().to_string()),
    );
    object.insert(
        "path".to_string(),
        match entry.source.path() {
            Some(path) => json!(path.to_string_lossy()),
            None => JsonValue::Null,
        },
    );
    object.insert("section".to_string(), section_token(&entry.key));
    object.insert("tier".to_string(), tier_json(&entry.key));
    object.insert("description".to_string(), description_json(&entry.key));
    object.insert("allowed".to_string(), allowed_json(&entry.key));
    object.insert("state".to_string(), json!(entry.state().label()));
    object.insert(
        "shadowed_by".to_string(),
        JsonValue::Array(
            entry
                .shadowed_by
                .iter()
                .map(|shadow| {
                    json!({
                        "layer": shadow.layer.label(),
                        "value": shadow.value,
                        "reason": shadow.reason.label(),
                    })
                })
                .collect(),
        ),
    );
    JsonValue::Object(object)
}

/// Per-key metadata for scoped `--json`. A scoped view has one layer, so the
/// state is `set` when the file defines the key and `default`/`unset`
/// otherwise, and nothing can be shadowed.
fn scoped_provenance_json(store: &ConfigStore, key: &str, value: &JsonValue) -> JsonValue {
    let path = if store.is_key_set(key) {
        json!(store.path().to_string_lossy())
    } else {
        JsonValue::Null
    };
    json!({
        "scope": scoped_state(store, key, value).0,
        "path": path,
        "section": section_token(key),
        "tier": tier_json(key),
        "description": description_json(key),
        "allowed": allowed_json(key),
        "state": scoped_state(store, key, value).1,
        "shadowed_by": JsonValue::Array(Vec::new()),
    })
}

/// The registered base branch and ship mode, which delivery reads instead of
/// `workflow.base_branch`. Null for an unregistered checkout.
fn workspace_binding_json(roots: &ConfigShowRoots) -> JsonValue {
    match &roots.workspace_binding {
        Some(binding) => json!({
            "base_branch": binding.base_branch,
            "ship_mode": binding.ship_mode.as_input_value(),
            "repo_root": binding.repo_root.to_string_lossy(),
            "source": "workspace-registry",
        }),
        None => JsonValue::Null,
    }
}

/// Display metadata for registered keys and dynamic crew fields.
fn tier_json(key: &str) -> JsonValue {
    json!(
        describe_config_key(key)
            .map_or(ConfigKeyTier::Standard, |entry| entry.tier)
            .token()
    )
}

fn section_token(key: &str) -> JsonValue {
    if key.starts_with("crews.") {
        return json!(ConfigSection::Crews.token());
    }
    match describe_config_key(key) {
        Some(descriptor) => json!(descriptor.section.token()),
        None => JsonValue::Null,
    }
}

fn description_json(key: &str) -> JsonValue {
    match describe_config_key(key) {
        Some(descriptor) => json!(descriptor.description),
        None => JsonValue::Null,
    }
}

/// The key's accepted values, in the shape `orbit config keys --json` uses.
fn allowed_json(key: &str) -> JsonValue {
    describe_config_key(key).map_or(JsonValue::Null, |descriptor| descriptor.allowed.to_json())
}

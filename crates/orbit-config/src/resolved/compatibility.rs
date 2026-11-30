//! Retired configuration keys, migration refusals and compatibility warnings.

use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_home_dir;
use orbit_types::workflow::activity_job::{
    RETIRED_BACKEND_MIGRATION, RETIRED_PROVIDER_MIGRATION, check_retired_backend_value,
    retired_provider_id,
};
use std::path::Path;

use crate::config_document;
use crate::registry;

// compat-until: 2026-09-14 (fa44a7107e0e, ORB-10801)
/// The retired invocation-level agent backend override.
pub(crate) use orbit_common::env_vars::ORBIT_BACKEND as RETIRED_BACKEND_ENV;

/// [ORB-12723] A key retired from the registry is accepted and ignored for
/// one release so an existing `config.toml` keeps loading; delete the
/// [`registry::REMOVED_CONFIG_KEYS`] entry after that, when the key becomes
/// an ordinary unknown setting.
pub(crate) const REMOVED_CONFIG_KEY_WARNING: &str =
    "config key is removed and ignored; delete it from config.toml";

/// [ORB-13992] A deprecated key still loads — translated into its
/// replacement when the document is read ([`crate::alias`]), or ignored
/// where its note says so (`workflow.system_crew`, [ORB-15663]) — and is
/// warned on every load.
/// The note names the replacement. A later release makes it an error; delete
/// its [`registry::DEPRECATED_CONFIG_KEYS`] entry and translation then.
pub(crate) const DEPRECATED_CONFIG_KEY_WARNING: &str = "config key is deprecated; its note says \
     how this release reads it — move it to its replacement before a later release makes it \
     an error";

// compat-until: 2026-12-01 (9365d1f462ba)
/// [ORB-12236] Registering an owner checkout is the automation opt-in, so the
/// versioned `[routines] role` key no longer selects anything. Accepted and
/// ignored for one release; delete this guard after 2026-12-01, when the key
/// becomes an ordinary unknown section.
pub(crate) const RETIRED_ROUTINES_CONFIG_WARNING: &str = "[routines] is retired and ignored; every registered owner checkout is a routine source — \
     remove the section from config.toml";

pub(super) struct CompatibilityKeys {
    pub(super) retired_routines: bool,
    /// Fixed keys from [`registry::REMOVED_CONFIG_KEYS`] the document still
    /// sets, with their migration notes.
    pub(super) removed_keys: Vec<(&'static str, &'static str)>,
    /// Keys from [`registry::DEPRECATED_CONFIG_KEYS`] the document still
    /// sets: translated on load, with their deprecation notes.
    pub(super) deprecated_keys: Vec<(&'static str, &'static str)>,
}

impl CompatibilityKeys {
    pub(super) fn warn(&self, config_path: &Path) {
        if self.retired_routines {
            warn_retired_routines_config(config_path);
        }
        for (key, note) in &self.removed_keys {
            warn_removed_key(config_path, key, note);
        }
        for (key, note) in &self.deprecated_keys {
            warn_deprecated_key(config_path, key, note);
        }
    }
}

/// Whether a key load still accepts is removed (ignored) or deprecated (still read).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompatibilityConfigKeyDisposition {
    /// Load ignores the key and warns. `orbit config get` and `set` refuse it.
    Removed,
    /// Load still reads the key and warns. `orbit config get` and `set` refuse it.
    Deprecated,
    /// A live key written in a deprecated value form: load still reads it and
    /// warns, and the repair rewrites the value rather than deleting the key.
    DeprecatedValue,
}

/// One retired or deprecated registry key still set in a config document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompatibilityConfigKey {
    /// Dotted registry key, or a table name such as `assistance`.
    pub key: &'static str,
    /// Migration note shown when the key is warned about or refused.
    pub note: &'static str,
    /// Whether load ignores the key or still translates it.
    pub disposition: CompatibilityConfigKeyDisposition,
}

// compat-until: 2026-09-14 (fa44a7107e0e, ORB-10801)
/// [ORB-10801] `ORBIT_BACKEND` and `[runtime] backend` were tiers 2 and 3 of
/// the retired agent-loop backend precedence chain. Both are refused rather
/// than ignored: an operator who still pins `http` must be told their runs are
/// now CLI-agent runs instead of having that substitution made for them.
/// `cli` named the surviving path, so it stays accepted and inert.
pub(super) fn reject_retired_backend_overrides(
    document: &toml::Value,
    env_value: Option<&str>,
) -> Result<(), OrbitError> {
    if let Some(raw) = env_value.map(str::trim).filter(|value| !value.is_empty()) {
        check_retired_backend_value(raw).map_err(|error| {
            OrbitError::InvalidInput(format!("{RETIRED_BACKEND_ENV} is retired: {error}"))
        })?;
    }
    let Some(value) = config_document::config_value_at_path(document, "runtime.backend") else {
        return Ok(());
    };
    let raw = value.as_str().ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "[runtime] backend must be a string; {RETIRED_BACKEND_MIGRATION}"
        ))
    })?;
    check_retired_backend_value(raw)
        .map_err(|error| OrbitError::InvalidInput(format!("[runtime] {error}")))
}

/// A crew naming a retired provider (`cursor`, `pi`, `opencode`) fails to
/// load naming the crew, the retired provider and the remedy — never a
/// generic unknown-provider error (ORB-18096).
pub(super) fn reject_retired_crew_provider(
    crew: &str,
    raw: Option<&str>,
) -> Result<(), OrbitError> {
    let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    match retired_provider_id(value) {
        Some(retired) => Err(OrbitError::InvalidInput(format!(
            "[crews.{crew}] provider '{retired}' is retired and no longer supported; {RETIRED_PROVIDER_MIGRATION}"
        ))),
        None => Ok(()),
    }
}

// compat-until: 2026-09-14 (fa44a7107e0e, ORB-10801)
/// [ORB-10801] `[crews.<name>] backend` selected the agent execution backend.
/// Only the CLI agent path survives, so `cli` stays accepted and inert while
/// the removed values are refused: remapping `http` onto the CLI agent would
/// change which runtime the crew dispatches to without saying so.
pub(super) fn reject_retired_crew_backend(crew: &str, raw: Option<&str>) -> Result<(), OrbitError> {
    let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    check_retired_backend_value(value)
        .map_err(|error| OrbitError::InvalidInput(format!("[crews.{crew}] {error}")))
}

pub(crate) fn warn_compatibility_keys(document: &toml::Value, config_path: &Path) {
    crate::unknown::warn_unknown_keys(document, config_path);
    CompatibilityKeys {
        retired_routines: config_document::config_value_at_path(document, "routines").is_some(),
        removed_keys: removed_keys_present(document),
        deprecated_keys: deprecated_keys_present(document),
    }
    .warn(config_path);
    warn_deprecated_review_timing_value(document, config_path);
}

/// Bounded deprecation warning for an explicit `review.timing = before_pr`
/// value (canonical `before_pr` or alias `before-pr`) [ORB-20099].
///
/// The value keeps before-PR semantics; the warning names the deciding key,
/// the written value, and the physical file so an operator can migrate it
/// with an explicit `orbit config set review.timing before_landing`.
/// Invalid values fail load elsewhere, so they never warn here.
fn warn_deprecated_review_timing_value(document: &toml::Value, config_path: &Path) {
    let Some(raw) =
        config_document::config_value_at_path(document, crate::operation::REVIEW_TIMING_KEY)
            .and_then(|value| value.as_str())
    else {
        return;
    };
    let Ok(timing) = crate::operation::ReviewTimingSetting::parse(raw) else {
        return;
    };
    if !timing.is_deprecated() {
        return;
    }
    let path = redact_home_dir(&config_path.display().to_string());
    tracing::warn!(
        config = %path,
        key = crate::operation::REVIEW_TIMING_KEY,
        value = raw,
        note = crate::operation::BEFORE_PR_VALUE_DEPRECATION_NOTE,
        "review timing value is deprecated but still honoured as before-PR",
    );
}

pub(super) fn removed_keys_present(document: &toml::Value) -> Vec<(&'static str, &'static str)> {
    keys_present(registry::REMOVED_CONFIG_KEYS, document)
}

pub(super) fn deprecated_keys_present(document: &toml::Value) -> Vec<(&'static str, &'static str)> {
    let mut keys = keys_present(registry::DEPRECATED_CONFIG_KEYS, document);
    keys.extend(deprecated_value_forms_present(document));
    keys
}

/// Registry keys `document` writes in a deprecated value form; today only a
/// boolean `machine.worker_containment`.
fn deprecated_value_forms_present(document: &toml::Value) -> Vec<(&'static str, &'static str)> {
    registry::DEPRECATED_VALUE_FORMS
        .iter()
        .copied()
        .filter(|_| crate::alias::has_legacy_worker_containment(document))
        .collect()
}

/// Retired and deprecated registry keys `document` still sets.
///
/// Removed keys come first, then deprecated keys, then deprecated value
/// forms, each in registry order.
pub fn compatibility_config_keys_present(document: &toml::Value) -> Vec<CompatibilityConfigKey> {
    let mut keys = Vec::new();
    for (key, note) in removed_keys_present(document) {
        keys.push(CompatibilityConfigKey {
            key,
            note,
            disposition: CompatibilityConfigKeyDisposition::Removed,
        });
    }
    for (key, note) in keys_present(registry::DEPRECATED_CONFIG_KEYS, document) {
        keys.push(CompatibilityConfigKey {
            key,
            note,
            disposition: CompatibilityConfigKeyDisposition::Deprecated,
        });
    }
    for (key, note) in deprecated_value_forms_present(document) {
        keys.push(CompatibilityConfigKey {
            key,
            note,
            disposition: CompatibilityConfigKeyDisposition::DeprecatedValue,
        });
    }
    keys
}

/// Retired and deprecated registry keys set in the config file at `path`.
///
/// A missing or empty file has none. The read uses the same no-follow path
/// check as other config loads, so a symlink is refused rather than followed.
pub fn compatibility_config_keys_at(
    path: &Path,
) -> Result<Vec<CompatibilityConfigKey>, OrbitError> {
    let Some(document) = crate::config_toml::read_config_toml(path)? else {
        return Ok(Vec::new());
    };
    Ok(compatibility_config_keys_present(&document))
}

fn keys_present(
    keys: &[(&'static str, &'static str)],
    document: &toml::Value,
) -> Vec<(&'static str, &'static str)> {
    keys.iter()
        .copied()
        .filter(|(key, _)| config_document::config_value_at_path(document, key).is_some())
        .collect()
}

fn warn_removed_key(config_path: &Path, key: &str, note: &str) {
    let path = redact_home_dir(&config_path.display().to_string());
    tracing::warn!(
        config = %path,
        key,
        note,
        REMOVED_CONFIG_KEY_WARNING,
    );
}

fn warn_deprecated_key(config_path: &Path, key: &str, note: &str) {
    let path = redact_home_dir(&config_path.display().to_string());
    tracing::warn!(
        config = %path,
        key,
        note,
        DEPRECATED_CONFIG_KEY_WARNING,
    );
}

fn warn_retired_routines_config(config_path: &Path) {
    let path = redact_home_dir(&config_path.display().to_string());
    tracing::warn!(
        config = %path,
        RETIRED_ROUTINES_CONFIG_WARNING,
    );
}

/// Legacy lookup for local pilot-block-patterns templates that use the old
/// mapping to find an issue directory. Invalid values are ignored at load.
pub(super) fn legacy_pilot_corpus_mapping(
    document: &toml::Value,
) -> Option<std::collections::BTreeMap<String, String>> {
    let table = document.get("workflow")?.get("agent_corpus")?.as_table()?;
    if table.len() > 32 {
        return None;
    }
    let mut mapping = std::collections::BTreeMap::<String, String>::new();
    for (activity, value) in table {
        if activity.is_empty()
            || !activity
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return None;
        }
        let index = crate::tag_instructions::repository_path(value.as_str()?).ok()?;
        if index.len() > 512
            || !index.ends_with("/INDEX.md")
            || mapping.values().next().is_some_and(|first| first != &index)
        {
            return None;
        }
        mapping.insert(activity.clone(), index);
    }
    Some(mapping)
}

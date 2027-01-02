//! Retired configuration keys, migration refusals and compatibility warnings.

use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_home_dir;
use orbit_types::workflow::activity_job::{RETIRED_PROVIDER_MIGRATION, retired_provider_id};
use std::path::Path;

use crate::config_document;
use crate::operation::ReviewTimingSetting;
use crate::registry;

/// [ORB-12723] A key retired from the registry is accepted and ignored for
/// one release so an existing `config.toml` keeps loading; delete the
/// [`registry::REMOVED_CONFIG_KEYS`] entry after that, when the key becomes
/// an ordinary unknown setting.
///
/// The warning names the repair, not a deletion by hand, because the repair
/// keeps what a key such as `tasks.id_start` still holds.
pub(crate) const REMOVED_CONFIG_KEY_WARNING: &str =
    "config key is removed and ignored; run `orbit doctor --fix-retired-config-keys` to delete it";

/// [ORB-13992] A deprecated key still loads and is warned on every load.
/// The note names the replacement. A later release makes it an error; delete
/// its [`registry::DEPRECATED_CONFIG_KEYS`] entry then.
pub(crate) const DEPRECATED_CONFIG_KEY_WARNING: &str = "config key is deprecated; its note says \
     how this release reads it — move it to its replacement before a later release makes it \
     an error";

pub(super) struct CompatibilityKeys {
    /// Fixed keys from [`registry::REMOVED_CONFIG_KEYS`] the document still
    /// sets, with their migration notes.
    pub(super) removed_keys: Vec<(&'static str, &'static str)>,
    /// Keys from [`registry::DEPRECATED_CONFIG_KEYS`] the document still
    /// sets, with their deprecation notes.
    pub(super) deprecated_keys: Vec<(&'static str, &'static str)>,
}

impl CompatibilityKeys {
    pub(super) fn warn(&self, config_path: &Path) {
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

/// Refuse boolean `machine.worker_containment` and retired enabled
/// review-gate keys unless the same document already declares an explicit
/// canonical replacement.
///
/// Shared by config load (which retains read-time compatibility for deprecated
/// `machine.worker_containment_strict` via
/// [`crate::alias::translate_worker_containment_strict`]) and
/// [`reject_retired_strict_or_review_gate_keys`] (used by `orbit doctor
/// --fix-retired-config-keys`).
pub(crate) fn reject_boolean_containment_and_review_gates(
    document: &toml::Value,
    config_path: &Path,
) -> Result<(), OrbitError> {
    let strict_flag =
        config_document::config_value_at_path(document, "machine.worker_containment_strict")
            .and_then(toml::Value::as_bool)
            == Some(true);
    if let Some(value) =
        config_document::config_value_at_path(document, crate::alias::WORKER_CONTAINMENT_KEY)
        && let Some(enabled) = value.as_bool()
    {
        if !enabled && strict_flag {
            return Err(config_document::invalid_runtime_config(
                config_path,
                "boolean machine.worker_containment = false conflicts with retired \
                 machine.worker_containment_strict = true; set machine.worker_containment = \
                 \"strict\" (or \"off\"/\"warn\") explicitly, then remove \
                 machine.worker_containment_strict",
            ));
        }
        let replacement = match (enabled, strict_flag) {
            (true, true) => "strict",
            (true, false) => "warn",
            (false, false) => "off",
            (false, true) => unreachable!(),
        };
        let suffix = if enabled && strict_flag {
            "; then remove machine.worker_containment_strict"
        } else {
            ""
        };
        return Err(config_document::invalid_runtime_config(
            config_path,
            format!(
                "boolean machine.worker_containment = {enabled} is no longer supported; \
                 set machine.worker_containment = \"{replacement}\" explicitly \
                 (allowed values: \"off\", \"warn\", \"strict\"){suffix}"
            ),
        ));
    }
    let timing =
        config_document::config_value_at_path(document, crate::operation::REVIEW_TIMING_KEY)
            .and_then(toml::Value::as_str)
            .and_then(|raw| ReviewTimingSetting::parse(raw).ok());
    let has_before_pr_or_landing = matches!(
        timing,
        Some(ReviewTimingSetting::BeforePr | ReviewTimingSetting::BeforeLanding)
    );
    let has_before_landing = matches!(timing, Some(ReviewTimingSetting::BeforeLanding));
    if config_document::config_value_at_path(document, "operation.review_policy")
        .and_then(toml::Value::as_str)
        .is_some_and(|raw| matches!(raw.trim(), "before-pr" | "before_pr"))
        && !has_before_pr_or_landing
    {
        return Err(config_document::invalid_runtime_config(
            config_path,
            "retired operation.review_policy = \"before-pr\" is no longer translated and would \
             weaken review gating to 'off'; set review.timing = \"before_landing\" (recommended) \
             or \"before_pr\" explicitly before removing operation.review_policy",
        ));
    }
    if config_document::config_value_at_path(document, "review.before_pr")
        .and_then(toml::Value::as_bool)
        == Some(true)
        && !has_before_pr_or_landing
    {
        return Err(config_document::invalid_runtime_config(
            config_path,
            "retired review.before_pr = true is no longer translated and would weaken review \
             gating to 'off'; set review.timing = \"before_landing\" (recommended) or \
             \"before_pr\" explicitly before removing review.before_pr",
        ));
    }
    if config_document::config_value_at_path(document, "review.before_landing")
        .and_then(toml::Value::as_bool)
        == Some(true)
        && !has_before_landing
    {
        return Err(config_document::invalid_runtime_config(
            config_path,
            "retired review.before_landing = true is no longer translated and would weaken \
             review gating to 'off'; set review.timing = \"before_landing\" explicitly before \
             removing review.before_landing",
        ));
    }
    Ok(())
}

/// Refuse boolean `machine.worker_containment`, deprecated
/// `machine.worker_containment_strict = true` without explicit
/// `machine.worker_containment = "strict"` in the same file, and retired
/// enabled review-gate keys unless the same document already declares an
/// explicit canonical replacement.
///
/// Used by `orbit doctor --fix-retired-config-keys` before any backup or write
/// so blind cleanup can never weaken strict containment or review gating.
pub fn reject_retired_strict_or_review_gate_keys(
    document: &toml::Value,
    config_path: &Path,
) -> Result<(), OrbitError> {
    reject_boolean_containment_and_review_gates(document, config_path)?;
    if config_document::config_value_at_path(
        document,
        crate::alias::LEGACY_WORKER_CONTAINMENT_STRICT_KEY,
    )
    .and_then(toml::Value::as_bool)
        == Some(true)
    {
        let canonical =
            config_document::config_value_at_path(document, crate::alias::WORKER_CONTAINMENT_KEY)
                .and_then(toml::Value::as_str)
                .map(str::trim);
        if canonical != Some("strict") {
            return Err(config_document::invalid_runtime_config(
                config_path,
                "removing deprecated machine.worker_containment_strict = true without explicit \
                 machine.worker_containment = \"strict\" would weaken containment to 'warn'; set \
                 machine.worker_containment = \"strict\" explicitly in this file before removing \
                 machine.worker_containment_strict",
            ));
        }
    }
    Ok(())
}

pub(crate) fn warn_compatibility_keys(document: &toml::Value, config_path: &Path) {
    crate::unknown::warn_unknown_keys(document, config_path);
    CompatibilityKeys {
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
    let Ok(timing) = ReviewTimingSetting::parse(raw) else {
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
    keys_present(registry::DEPRECATED_CONFIG_KEYS, document)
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
        "{REMOVED_CONFIG_KEY_WARNING}",
    );
}

fn warn_deprecated_key(config_path: &Path, key: &str, note: &str) {
    let path = redact_home_dir(&config_path.display().to_string());
    tracing::warn!(
        config = %path,
        key,
        note,
        "{DEPRECATED_CONFIG_KEY_WARNING}",
    );
}

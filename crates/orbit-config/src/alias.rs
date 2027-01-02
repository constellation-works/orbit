//! Canonical key names, mode parsers and retained compatibility translations.

use orbit_common::OrbitError;
use std::path::Path;

use crate::config_document;

/// Worker containment mode: `off`, `warn` or `strict`.
pub(crate) const WORKER_CONTAINMENT_KEY: &str = "machine.worker_containment";

/// Deprecated strict-containment toggle retained for read-time compatibility
/// (follow-up to Wave 1).
pub(crate) const LEGACY_WORKER_CONTAINMENT_STRICT_KEY: &str = "machine.worker_containment_strict";

/// `machine.worker_containment`: how detached pipeline workers are bounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkerContainmentMode {
    /// Launch workers in the caller's cgroup.
    Off,
    /// Launch each worker in its own scope, or in the caller's cgroup with a
    /// warning when no user manager is reachable (the default).
    Warn,
    /// Refuse a launch that cannot get its own scope.
    Strict,
}

impl WorkerContainmentMode {
    /// Every value `worker_containment` admits.
    pub const CHOICES: &'static [&'static str] = &["off", "warn", "strict"];

    /// The configured spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Warn => "warn",
            Self::Strict => "strict",
        }
    }

    /// The mode a configured spelling names.
    pub fn parse(raw: &str) -> Result<Self, OrbitError> {
        match raw.trim() {
            "off" => Ok(Self::Off),
            "warn" => Ok(Self::Warn),
            "strict" => Ok(Self::Strict),
            other => Err(OrbitError::InvalidInput(format!(
                "{WORKER_CONTAINMENT_KEY} has invalid value '{other}'; expected one of: {}",
                Self::CHOICES.join(", ")
            ))),
        }
    }
}

/// Translate the deprecated `machine.worker_containment_strict` boolean into
/// `machine.worker_containment` when no explicit string mode is set.
///
/// Leaves `machine.worker_containment_strict` in the document so
/// compatibility diagnostics continue to warn on every load. Non-boolean
/// values fail closed; boolean `machine.worker_containment` is refused by the
/// shared load check before translation.
pub(crate) fn translate_worker_containment_strict(
    document: &mut toml::Value,
    config_path: &Path,
) -> Result<(), OrbitError> {
    let Some(strict) = config_document::read_typed_config_value::<bool>(
        document,
        LEGACY_WORKER_CONTAINMENT_STRICT_KEY,
        config_path,
    )?
    else {
        return Ok(());
    };
    match config_document::config_value_at_path(document, WORKER_CONTAINMENT_KEY) {
        // An explicit string mode wins over the deprecated switch; load still
        // emits the deprecation warning for the legacy key.
        Some(toml::Value::String(_)) => return Ok(()),
        Some(toml::Value::Boolean(_)) => {
            return Err(config_document::invalid_runtime_config(
                config_path,
                format!(
                    "boolean {WORKER_CONTAINMENT_KEY} is no longer supported; set \
                     {WORKER_CONTAINMENT_KEY} to \"off\", \"warn\", or \"strict\" explicitly"
                ),
            ));
        }
        Some(_) => {
            return Err(config_document::invalid_runtime_config(
                config_path,
                format!("{WORKER_CONTAINMENT_KEY} must be one of off, warn, strict"),
            ));
        }
        None => {}
    }
    let mode = if strict { "strict" } else { "warn" };
    config_document::set_config_value_at_path(
        document,
        WORKER_CONTAINMENT_KEY,
        toml::Value::String(mode.to_string()),
    );
    Ok(())
}

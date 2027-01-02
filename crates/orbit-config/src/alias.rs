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

/// Every translation a document takes before admission. Only the global file
/// may carry the keys it reads.
pub(crate) fn translate_deprecated_keys(
    document: &mut toml::Value,
    config_path: &Path,
) -> Result<(), OrbitError> {
    translate_worker_containment_strict(document, config_path)?;
    translate_acts_table(document, config_path)
}

/// Translate the deprecated `[acts]` table into `[decision]`.
///
/// `acts.host_workspace` and `acts.env_pass` fill a replacement key the file
/// leaves unset. The council keys carry over as a whole, and only while the
/// file has no `[decision.council]` table, so an old ceiling never mixes into
/// a council the operator wrote anew. The crews carry over only from
/// `acts.machine_approval = "on"`: an upgrade never turns on a council that
/// was off or only recorded its ballots. The approval thresholds and the
/// ceiling's network have no replacement: every crew must approve, and the
/// sandbox has no network.
///
/// Leaves `[acts]` in the document so the load warns about each key.
fn translate_acts_table(document: &mut toml::Value, config_path: &Path) -> Result<(), OrbitError> {
    for (old, new) in [
        ("acts.host_workspace", "decision.host_workspace"),
        ("acts.env_pass", "decision.env_pass"),
    ] {
        copy_unset_key(document, old, new);
    }
    if config_document::config_value_at_path(document, "decision.council").is_some() {
        return Ok(());
    }
    let sandbox = match read_choice(document, "acts.council_runs", config_path)?.as_deref() {
        None => None,
        Some("sandbox") => Some(true),
        Some("host") => Some(false),
        Some(other) => {
            return Err(unknown_choice(
                config_path,
                "acts.council_runs",
                other,
                "sandbox, host",
            ));
        }
    };
    let approves = match read_choice(document, "acts.machine_approval", config_path)?.as_deref() {
        None | Some("off" | "shadow") => false,
        Some("on") => true,
        Some(other) => {
            return Err(unknown_choice(
                config_path,
                "acts.machine_approval",
                other,
                "off, shadow, on",
            ));
        }
    };
    if approves {
        copy_unset_key(document, "acts.council", "decision.council.crews");
    }
    if let Some(sandbox) = sandbox {
        config_document::set_config_value_at_path(
            document,
            "decision.council.sandbox",
            toml::Value::Boolean(sandbox),
        );
    }
    for (old, new) in [
        (
            "acts.council_ceiling.write_roots",
            "decision.council.write_roots",
        ),
        ("acts.council_ceiling.env_pass", "decision.council.env_pass"),
    ] {
        copy_unset_key(document, old, new);
    }
    Ok(())
}

/// The `[decision]` keys that keep what the deprecated `[acts]` table of
/// `document`, the global file at `config_path`, still means: what a repair
/// writes before it deletes the old keys. The list of pre-approved lines is
/// not among them.
pub fn decision_keys_replacing_acts(
    document: &toml::Value,
    config_path: &Path,
) -> Result<Vec<(&'static str, toml::Value)>, OrbitError> {
    let mut translated = document.clone();
    translate_acts_table(&mut translated, config_path)?;
    Ok([
        "decision.host_workspace",
        "decision.env_pass",
        "decision.council.crews",
        "decision.council.sandbox",
        "decision.council.write_roots",
        "decision.council.env_pass",
    ]
    .into_iter()
    .filter(|key| config_document::config_value_at_path(document, key).is_none())
    .filter_map(|key| {
        config_document::config_value_at_path(&translated, key)
            .cloned()
            .map(|value| (key, value))
    })
    .collect())
}

fn copy_unset_key(document: &mut toml::Value, old: &str, new: &str) {
    if config_document::config_value_at_path(document, new).is_some() {
        return;
    }
    if let Some(value) = config_document::config_value_at_path(document, old).cloned() {
        config_document::set_config_value_at_path(document, new, value);
    }
}

fn read_choice(
    document: &toml::Value,
    key: &str,
    config_path: &Path,
) -> Result<Option<String>, OrbitError> {
    let raw = config_document::read_typed_config_value::<String>(document, key, config_path)?;
    Ok(raw.map(|value| value.trim().to_string()))
}

fn unknown_choice(config_path: &Path, key: &str, value: &str, choices: &str) -> OrbitError {
    config_document::invalid_runtime_config(
        config_path,
        format!("{key} has invalid value '{value}'; expected one of: {choices}"),
    )
}

/// Translate the deprecated `machine.worker_containment_strict` boolean into
/// `machine.worker_containment` when no explicit string mode is set.
///
/// Leaves `machine.worker_containment_strict` in the document so
/// compatibility diagnostics continue to warn on every load. Non-boolean
/// values fail closed; boolean `machine.worker_containment` is refused by the
/// shared load check before translation.
fn translate_worker_containment_strict(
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

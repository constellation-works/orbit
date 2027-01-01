//! Whether a global Orbit root already carries this binary's managed defaults.
//!
//! Reconciling the shipped defaults renders, hashes, and re-reads every managed
//! skill, activity, job, executor, and policy. That work only changes anything
//! when the embedded asset set — or the root it renders into — differs from the
//! last reconciliation, yet implicit bootstrap ran it on every runtime open.
//!
//! Each completed global-scope reconciliation therefore records a stamp naming
//! the asset set it installed. A later open compares that stamp against the
//! running binary and skips the whole pass when they agree, so a warm open
//! performs no managed-asset reads or digests at all.
//!
//! The stamp answers exactly one question: *did this binary already reconcile
//! this root?* It deliberately says nothing about what the root looks like now.
//! Repairing a root whose managed files were edited or deleted by hand belongs
//! to the explicit paths — `orbit init` and `orbit workspace sync` — which
//! never consult the stamp. `orbit doctor` also never consults the stamp: it
//! compares each previously reconciled managed catalog against the embedded
//! default set and reports a missing shipped default instead of calling the
//! root healthy. Restoration remains `orbit init` / `orbit workspace sync`.

use orbit_common::OrbitError;
use orbit_common::fs::io::atomic_write_text;
use orbit_types::identity::lower_hex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::app::run::DEFAULT_JOB_FILES;
use crate::app::skill::DEFAULT_SKILL_FILES;
use crate::bootstrap::policy::DEFAULT_POLICY_FILES;
use crate::runtime::assets::DEFAULT_ACTIVITY_FILES;
use crate::unit::executor::DEFAULT_EXECUTOR_FILES;

const GLOBAL_DEFAULTS_STAMP_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GlobalDefaultsStamp {
    schema_version: u32,
    defaults_digest: String,
}

/// Whether `global_root` was already reconciled against the defaults this
/// binary embeds. An absent, unreadable, or unrecognized stamp reads as stale,
/// so an unusable stamp costs one reconciliation rather than correctness.
pub(crate) fn global_defaults_are_current(global_root: &Path) -> bool {
    let Ok(path) = validated_stamp_path(global_root) else {
        return false;
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(stamp) = serde_json::from_str::<GlobalDefaultsStamp>(&raw) else {
        return false;
    };

    stamp.schema_version == GLOBAL_DEFAULTS_STAMP_SCHEMA_VERSION
        && stamp.defaults_digest == installed_defaults_digest(global_root)
}

/// Record that a global-scope reconciliation just installed this binary's
/// defaults into `global_root`. Callers invoke this only after every default
/// landed, so a partial or failed seed leaves the next open reconciling.
pub(crate) fn record_global_defaults_reconciled(global_root: &Path) -> Result<(), OrbitError> {
    record_global_defaults_reconciled_at(global_root, global_root)
}

/// Write the defaults stamp beneath `target_root` using the digest computed for
/// `display_root`, so staged resets commit the stamp before swapping.
pub(crate) fn record_global_defaults_reconciled_at(
    target_root: &Path,
    display_root: &Path,
) -> Result<(), OrbitError> {
    let stamp = GlobalDefaultsStamp {
        schema_version: GLOBAL_DEFAULTS_STAMP_SCHEMA_VERSION,
        defaults_digest: installed_defaults_digest(display_root),
    };
    let mut encoded = serde_json::to_string_pretty(&stamp)
        .map_err(|error| OrbitError::Store(format!("serialize global defaults stamp: {error}")))?;
    encoded.push('\n');

    let path = validated_stamp_path(target_root)?;
    atomic_write_text(&path, &encoded).map_err(|error| {
        OrbitError::io_with_context(
            &error,
            format!("write global defaults stamp '{}': {error}", path.display()),
        )
    })
}

/// Resolve the defaults stamp beneath the canonical global root.
///
/// The root can come from an explicit runtime override, but both the resources
/// directory and stamp filename are fixed. Resolving existing components and
/// requiring their expected locations prevents a symlink from redirecting a
/// stamp read or write outside the selected root.
fn validated_stamp_path(global_root: &Path) -> Result<PathBuf, OrbitError> {
    let canonical_root = fs::canonicalize(global_root).map_err(|error| {
        OrbitError::io_with_context(
            &error,
            format!(
                "resolve global defaults root {}: {error}",
                global_root.display()
            ),
        )
    })?;
    let expected_parent = canonical_root.join("resources");
    let expected_path = expected_parent.join(".orbit-global-defaults.json");

    let canonical_parent = match fs::canonicalize(&expected_parent) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(expected_path),
        Err(error) => {
            return Err(OrbitError::io_with_context(
                &error,
                format!(
                    "resolve global defaults directory {}: {error}",
                    expected_parent.display()
                ),
            ));
        }
    };
    if canonical_parent != expected_parent || !canonical_parent.is_dir() {
        return Err(OrbitError::InvalidInput(format!(
            "global defaults directory must be a regular directory directly under {}",
            canonical_root.display()
        )));
    }

    let canonical_path = match fs::canonicalize(&expected_path) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(expected_path),
        Err(error) => {
            return Err(OrbitError::io_with_context(
                &error,
                format!(
                    "resolve global defaults stamp {}: {error}",
                    expected_path.display()
                ),
            ));
        }
    };
    if canonical_path != expected_path || !canonical_path.is_file() {
        return Err(OrbitError::InvalidInput(format!(
            "global defaults stamp must be a regular file directly under {}",
            expected_parent.display()
        )));
    }

    Ok(canonical_path)
}

/// Identity of the defaults a global-scope bootstrap installs into one root.
///
/// The embedded set is the bulk of it, but rendering is root- and
/// platform-dependent — skill content carries the root path, and the shipped
/// executors are seeded per host OS — so both join the digest. Two Orbit
/// binaries sharing one root simply disagree and each reconciles once.
fn installed_defaults_digest(global_root: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(embedded_defaults_digest());
    hasher.update([0]);
    hasher.update(global_root.to_string_lossy().as_bytes());
    hasher.update([0]);
    hasher.update(std::env::consts::OS.as_bytes());
    lower_hex(hasher.finalize())
}

/// Digest of every embedded default a global-scope bootstrap seeds. The inputs
/// are compile-time constants, so this is computed once per process.
fn embedded_defaults_digest() -> &'static str {
    static DIGEST: OnceLock<String> = OnceLock::new();

    DIGEST.get_or_init(|| {
        let mut hasher = Sha256::new();
        for (asset_kind, assets) in [
            ("skill", DEFAULT_SKILL_FILES),
            ("activity", DEFAULT_ACTIVITY_FILES),
            ("job", DEFAULT_JOB_FILES),
            ("executor", DEFAULT_EXECUTOR_FILES),
            ("policy", DEFAULT_POLICY_FILES),
        ] {
            hasher.update(asset_kind.as_bytes());
            hasher.update([0]);
            for (name, content) in assets {
                hasher.update(name.as_bytes());
                hasher.update([0]);
                hasher.update(content.as_bytes());
                hasher.update([0]);
            }
        }
        lower_hex(hasher.finalize())
    })
}

//! Keep a build that is not the host's installed Orbit from migrating shared
//! state past what the installed executable can keep using.
//!
//! A development, candidate or QA build run under the operator's home opens
//! the same global store, and from a run worktree the same primary workspace
//! `.orbit`, as the installed binary. Generation admission only protects
//! processes that are live, and short-lived CLI commands rarely are, so such
//! a build could apply a breaking migration and lock every later installed
//! command out of the host [ORB-20262]. Before it can, this guard asks the
//! installed executable (in the managed install directory) which state it
//! supports, and refuses a migration that it could not keep writing through.

use orbit_common::OrbitError;
use orbit_common::fs::generation::{
    CompatibilityIdentity, LedgerCompatibility, authority_root,
    installed_executable_other_than_this_process, reported_compatibility,
};
use orbit_store::migrate::compiled_compatibility;
use orbit_store::migrate::layout::current_layout_version;
use std::path::Path;

use crate::unit::store_opener::StoreOpener;

/// One state ledger this process would migrate past the installed binary.
struct Advance {
    ledger: &'static str,
    location: String,
    current: u32,
    /// The newest migration this process would apply that older writers
    /// cannot keep writing through.
    breaking: u32,
    select: fn(&CompatibilityIdentity) -> LedgerCompatibility,
}

/// Refuse, before writing, a migration of the workspace layout under
/// `shared_root` or the store schema under `global_root` that the installed
/// Orbit could no longer write through (`shared_root` is `None` for an open
/// that migrates no workspace layout), when this process is not the
/// installed executable. Without an installed executable, or when it does not
/// report its compatibility, no migration verdict is refused.
///
/// The store-schema probe runs before the installed executable is asked to
/// report its compatibility, and before any breaking advance is established:
/// when `orbit.db` exists but cannot be inspected or read, the guard refuses
/// fail-closed without consulting the installed binary, so a later writable
/// open cannot migrate a store the installed binary could not keep using.
pub(crate) fn verify_installed_binary_keeps_state(
    env: &orbit_common::EnvSnapshot,
    global_root: &Path,
    shared_root: Option<&Path>,
    opener: StoreOpener,
) -> Result<(), OrbitError> {
    let Some(installed) = installed_executable_other_than_this_process(env) else {
        return Ok(());
    };
    let compiled = compiled_compatibility();
    let mut advances = Vec::new();
    if let Some(shared_root) = shared_root {
        let layout = current_layout_version(shared_root)?;
        if let Some(breaking) = breaking_advance(layout, compiled.workspace_layout) {
            advances.push(Advance {
                ledger: "workspace layout",
                location: shared_root.display().to_string(),
                current: layout,
                breaking,
                select: |identity| identity.workspace_layout,
            });
        }
    }
    // Derive the database under the validated authority root, so a caller-
    // selected root cannot redirect this observational open through traversal
    // or a symlinked root spelling. Fail closed on integrity: if the store
    // exists and cannot be inspected or read (for example SQLite busy or an
    // unreadable file), refuse rather than letting a later writable open
    // migrate the store past the installed binary.
    let database = authority_root(global_root)?.join("orbit.db");
    let database_exists = database.try_exists().map_err(|error| {
        OrbitError::Execution(format!(
            "upgrade admission refused: cannot inspect store at '{}' to verify that the \
             installed orbit '{}' can keep using it: {error}. Nothing was changed. Check that \
             the store directory is accessible and re-run",
            database.display(),
            installed.display(),
        ))
    })?;
    if database_exists {
        let schema = opener
            .open_read_only(&database)
            .and_then(|store| store.schema_version())
            .map_err(|error| {
                // A lock another connection still holds only needs a retry
                // once it lets go; anything else means the store cannot be
                // read at all. Each gets its own remedy (STD-02 §R26).
                let remedy = if error.is_lock_busy() {
                    "Another Orbit process may still hold the store lock: wait for it to finish \
                     (or stop it) and re-run"
                } else {
                    "The store file may be unreadable or damaged: keep it and any `-wal`/`-shm` \
                     sidecars in place and run `orbit doctor --deep` to recover it, then re-run"
                };
                OrbitError::Execution(format!(
                    "upgrade admission refused: cannot read store schema at '{}' to verify that \
                     the installed orbit '{}' can keep using it: {error}. Nothing was changed. \
                     {remedy}",
                    database.display(),
                    installed.display(),
                ))
            })?;
        if let Some(breaking) = breaking_advance(schema, compiled.store_schema) {
            advances.push(Advance {
                ledger: "store schema",
                location: database.display().to_string(),
                current: schema,
                breaking,
                select: |identity| identity.store_schema,
            });
        }
    }
    if advances.is_empty() {
        return Ok(());
    }
    let Some(installed_identity) = reported_compatibility(&installed) else {
        tracing::warn!(
            target: "orbit.core.bootstrap",
            installed = %installed.display(),
            "the installed orbit did not report its state compatibility; applying migrations \
             without checking that it can keep using the state"
        );
        return Ok(());
    };
    let running = std::env::current_exe().map_or_else(
        |_| "this orbit".to_string(),
        |path| format!("'{}'", path.display()),
    );
    for advance in advances {
        let supported = (advance.select)(&installed_identity).version;
        if advance.breaking > supported {
            return Err(OrbitError::Execution(format!(
                "upgrade admission refused: {running} is not the installed orbit '{installed}' \
                 and would migrate the {ledger} at '{location}' from v{current} past v{breaking}, \
                 which the installed orbit cannot keep using: it supports {ledger} v{supported}. \
                 Nothing was changed. Run development and QA builds under a disposable home with \
                 their own workspace, or install this build first with \
                 `orbit update --local-candidate` so the installed orbit applies the migration",
                installed = installed.display(),
                ledger = advance.ledger,
                location = advance.location,
                current = advance.current,
                breaking = advance.breaking,
            )));
        }
    }
    Ok(())
}

/// The newest migration above `current` that older writers cannot keep
/// writing through, when opening at `current` would apply one. A fresh ledger
/// (version 0) has no users yet.
fn breaking_advance(current: u32, compiled: LedgerCompatibility) -> Option<u32> {
    let breaking = compiled.writer_floor.max(compiled.reader_floor);
    (current > 0 && breaking > current).then_some(breaking)
}

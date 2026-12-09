//! The store database's ledger status: what this binary supports and which
//! registry migrations a database still owes, read without opening it for
//! writing.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::ledger::current_schema_version;
use std::path::Path;

use crate::contract::{ForwardCompatibleOpen, StateComponent, evaluate_newer_state};
use crate::driver::sqlite::host::schema::MIGRATIONS;

/// Highest schema version this binary knows how to produce. Public for
/// the future `orbit migrate` surface (P3.4), alongside
/// [`orbit_common::storage::sqlite::ledger::AppliedMigration`] and the
/// `Store` version accessors.
pub const SUPPORTED_SCHEMA_VERSION: u32 = 109;

/// Registry metadata for one schema migration not yet recorded as applied,
/// as surfaced by `orbit migrate --dry-run` (ORB-10012).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSchemaMigration {
    pub version: u32,
    pub name: &'static str,
}

/// Read-only view of a store database's migration ledger: the recorded
/// schema version plus the registry migrations still pending against it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaLedgerStatus {
    /// Schema version recorded in the ledger (0 for a fresh/pre-ledger or
    /// nonexistent database).
    pub current_version: u32,
    /// Registry migrations newer than `current_version`, in apply order.
    /// Empty when the database is current or newer than this binary
    /// (compare against [`SUPPORTED_SCHEMA_VERSION`] to distinguish).
    pub pending: Vec<PendingSchemaMigration>,
    /// Set when the database is newer than this binary supports but only by
    /// additive or read-compatible migrations, so it can still be opened —
    /// read-only unless [`ForwardCompatibleOpen::writable`] (ORB-12434).
    /// `None` also covers a newer database this binary must refuse — the
    /// open path carries that refusal and its reason.
    pub forward_compatible: Option<ForwardCompatibleOpen>,
}

/// Inspect the migration ledger of the store database at `db_path` without
/// opening it for writing — and therefore without triggering the automatic
/// migrations that [`crate::Store::open`] applies or creating SQLite sidecars.
/// A missing database reads as version 0 with every registry migration
/// pending (opening it would create and migrate it). Powers
/// `orbit migrate --dry-run`.
pub fn read_schema_ledger_status(db_path: &Path) -> Result<SchemaLedgerStatus, OrbitError> {
    let (current_version, forward_compatible) = if db_path.exists() {
        // The shared observational opener: a raw read-only open of a
        // checkpointed WAL database would create its `-wal` and `-shm`
        // sidecars on the first query, or fail where it cannot.
        let conn = orbit_common::storage::sqlite::open_observational(db_path)?.connection;
        let current_version = current_schema_version(&conn)?;
        let forward_compatible = if current_version > SUPPORTED_SCHEMA_VERSION {
            orbit_common::storage::sqlite::ledger::read_compat_record(&conn)
                .and_then(|record| {
                    evaluate_newer_state(
                        StateComponent::StoreSchema,
                        current_version,
                        SUPPORTED_SCHEMA_VERSION,
                        record,
                        true,
                    )
                })
                .ok()
        } else {
            None
        };
        (current_version, forward_compatible)
    } else {
        (0, None)
    };

    Ok(SchemaLedgerStatus {
        current_version,
        pending: pending_schema_migrations_after(current_version),
        forward_compatible,
    })
}

/// Registry migrations newer than `current_version`, in apply order. Lets
/// callers that already know the recorded version (e.g. via
/// [`crate::Store::schema_version`]) list what is pending without another
/// database open.
pub fn pending_schema_migrations_after(current_version: u32) -> Vec<PendingSchemaMigration> {
    MIGRATIONS
        .iter()
        .filter(|m| m.version > current_version)
        .map(|m| PendingSchemaMigration {
            version: m.version,
            name: m.name,
        })
        .collect()
}

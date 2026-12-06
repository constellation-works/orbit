//! The host store's configuration for the shared SQLite ledger: the engine
//! that runs the ordered steps in `schema/`, the status and compatibility it
//! reports, and the frozen feature-ledger engine.

pub(crate) mod feature;
mod status;

use orbit_common::OrbitError;
use rusqlite::Connection;
use std::path::Path;

use super::schema::{self, MIGRATIONS};
use crate::contract::{ForwardCompatibleOpen, StateComponent};

pub(crate) use orbit_common::storage::sqlite::ledger::applied_migrations;
pub use orbit_common::storage::sqlite::ledger::{
    AppliedMigration, LedgerStamp, LedgeredDatabase, Migration, current_schema_version,
    evaluate_newer_database, run_database_migrations,
};
pub use status::{
    PendingSchemaMigration, SUPPORTED_SCHEMA_VERSION, SchemaLedgerStatus,
    pending_schema_migrations_after, read_schema_ledger_status,
};

pub(super) const STORE_DATABASE: LedgeredDatabase = LedgeredDatabase {
    component: StateComponent::StoreSchema,
    noun: "store database",
    foreign_keys_off: false,
    stamp: None,
};

pub(super) fn run_store_migrations(
    conn: &Connection,
    migrations: &[Migration],
    path: Option<&Path>,
) -> Result<Option<ForwardCompatibleOpen>, OrbitError> {
    run_database_migrations(conn, &STORE_DATABASE, migrations, path)
}

/// Bring the store database up to the newest supported schema version,
/// applying any pending versioned migrations (each transactional and
/// recorded in the `schema_meta` ledger).
///
/// A database whose recorded schema version is newer than this binary
/// supports is decided by its forward-compatibility record (ORB-12434):
/// `Ok(Some(..))` means the caller may open it, read-only unless the record's
/// newer entries are all additive ([`ForwardCompatibleOpen::writable`]), and
/// an error means the database must not be opened at all.
pub(crate) fn apply_schema(conn: &Connection) -> Result<Option<ForwardCompatibleOpen>, OrbitError> {
    run_store_migrations(conn, MIGRATIONS, None)
}

pub(crate) fn apply_schema_at_path(
    conn: &Connection,
    path: &Path,
) -> Result<Option<ForwardCompatibleOpen>, OrbitError> {
    run_store_migrations(conn, MIGRATIONS, Some(path))
}

/// This binary's schema ledger as upgrade admission compares it.
pub(crate) fn schema_compatibility() -> orbit_common::fs::generation::LedgerCompatibility {
    orbit_common::fs::generation::LedgerCompatibility::from_registry(
        MIGRATIONS
            .iter()
            .map(|m| (m.version, m.compat.is_write_safe(), !m.compat.is_breaking())),
    )
}

/// The frozen feature schemas as upgrade admission compares them: each
/// feature's newest version and its newest breaking migration.
pub(crate) fn feature_compatibility() -> Vec<(
    &'static str,
    u32,
    orbit_common::fs::generation::FeatureFloor,
)> {
    feature::feature_compatibility(schema::FEATURE_REGISTRIES)
}

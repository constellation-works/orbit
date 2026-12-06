//! Recovery authority's ledger configuration: how the shared ledger engine
//! runs [`MIGRATIONS`] and how a worker checks a newer database read-only.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::ledger::{
    LedgeredDatabase, current_schema_version, evaluate_newer_database, run_database_migrations,
};
use rusqlite::Connection;
use std::path::Path;

use super::schema::MIGRATIONS;
use crate::contract::{ForwardCompatibleOpen, StateComponent};

const DATABASE: LedgeredDatabase = LedgeredDatabase {
    component: StateComponent::RecoveryAuthority,
    noun: "recovery authority database",
    foreign_keys_off: false,
    stamp: None,
};

const SUPPORTED_VERSION: u32 = MIGRATIONS[MIGRATIONS.len() - 1].version;

pub(super) fn migrate(
    connection: &Connection,
    path: &Path,
) -> Result<Option<ForwardCompatibleOpen>, OrbitError> {
    run_database_migrations(connection, &DATABASE, MIGRATIONS, Some(path))
}

/// Worker lookups must not migrate: they run without authority write grants.
/// Pre-ledger files remain readable, including their optional binding tables.
pub(super) fn check_read_compatibility(connection: &Connection) -> Result<(), OrbitError> {
    let current = current_schema_version(connection)?;
    if current > SUPPORTED_VERSION {
        evaluate_newer_database(connection, &DATABASE, current, SUPPORTED_VERSION)?;
    }
    Ok(())
}

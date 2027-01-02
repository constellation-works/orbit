//! The standing-act database's frozen schema steps: [`MIGRATIONS`] is the one
//! ordered step list, and each step's frozen body is a sibling module. The
//! ledger engine's configuration lives in `super::ledger`.

mod baseline;

use orbit_common::storage::sqlite::ledger::Migration;

use crate::contract::MigrationCompatibility;

/// Stable ordered registry of standing-act migrations. Append-only: never
/// renumber or edit a shipped entry.
pub(crate) const MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    name: "standing_acts_baseline",
    compat: MigrationCompatibility::Additive,
    apply: baseline::apply_baseline_v1,
}];

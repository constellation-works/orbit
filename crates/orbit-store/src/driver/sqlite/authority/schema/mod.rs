//! Recovery authority's frozen schema steps: [`MIGRATIONS`] is the one ordered
//! step list, and each step's frozen body is a sibling module. The ledger
//! engine's configuration lives in `super::ledger`.
//!
//! Each entry owns its shape-defining code. Never edit a shipped body: append
//! a new migration for later shapes. The additive baseline preserves every
//! table a pre-ledger binary creates or reads, including the legacy certificate.

mod audit_step;
mod baseline;
mod completion_core_quota_hold;

use orbit_common::storage::sqlite::ledger::Migration;

use self::audit_step::apply_authority_audit_steps;
use self::completion_core_quota_hold::completion_core_quota_holds;
use crate::contract::MigrationCompatibility;

/// Stable ordered registry of recovery-authority migrations. Append-only:
/// never renumber or edit a shipped entry.
pub(crate) const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "recovery_authority_baseline",
        compat: MigrationCompatibility::Additive,
        apply: baseline::apply_baseline_v1,
    },
    Migration {
        version: 2,
        name: "completion_core_quota_holds",
        compat: MigrationCompatibility::Additive,
        apply: completion_core_quota_holds,
    },
    // The steps reserved tool calls commit here, kept beside those commits.
    Migration {
        version: 3,
        name: "audit_steps",
        compat: MigrationCompatibility::Additive,
        apply: apply_authority_audit_steps,
    },
];

#[cfg(test)]
mod tests;

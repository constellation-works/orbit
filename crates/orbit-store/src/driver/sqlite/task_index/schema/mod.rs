//! The task registry's frozen schema steps: [`MIGRATIONS`] is the one ordered
//! step list, and each step's frozen body is a sibling module (`baseline` v1,
//! `index_task_type` v2, `decision_snapshots` v3, `audit_step` v4). The ledger engine's
//! configuration lives in `super::ledger`, and the open path that adopts and
//! admits a registry in `super::open`.

mod audit_step;
pub(super) mod baseline;
mod decision_snapshots;
mod index_task_type;

use orbit_common::storage::sqlite::ledger::Migration;

use self::audit_step::apply_registry_audit_steps;
use self::baseline::apply_registry_baseline;
use self::decision_snapshots::apply_decision_snapshots;
use self::index_task_type::apply_index_task_type;
use crate::contract::MigrationCompatibility;

/// Stable ordered registry of task-registry migrations. Append-only, with
/// frozen bodies, under the same rules as the store's `host::schema::MIGRATIONS`:
/// never renumber or edit a shipped entry, and give each entry private
/// shape-defining code. A read-only open reads an older registry as it stands,
/// so a reader of what an entry adds must do without it below that version.
/// Every prefix is guarded by the task registry schema
/// golden (`make goldens`).
pub(crate) const MIGRATIONS: &[Migration] = &[
    // The pre-ledger v5 format, its action keys and its envelope stamps. A
    // registry at `user_version` 5 or below, or the recognized 6, adopts the
    // ledger by running it: it is idempotent over every shipped shape.
    Migration {
        version: 1,
        name: "registry_baseline",
        compat: MigrationCompatibility::Additive,
        apply: apply_registry_baseline,
    },
    // Each task's `type`, for the defect projection. Existing rows stay `NULL`
    // until that projection rebuilds them from bundles.
    Migration {
        version: 2,
        name: "index_task_type",
        compat: MigrationCompatibility::Additive,
        apply: apply_index_task_type,
    },
    Migration {
        version: 3,
        name: "decision_snapshots",
        compat: MigrationCompatibility::Additive,
        apply: apply_decision_snapshots,
    },
    // The steps reserved tool calls commit here, kept beside those commits.
    Migration {
        version: 4,
        name: "audit_steps",
        compat: MigrationCompatibility::Additive,
        apply: apply_registry_audit_steps,
    },
];

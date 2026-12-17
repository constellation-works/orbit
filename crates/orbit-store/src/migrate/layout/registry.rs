//! Append-only workspace-layout migration registry.

use orbit_common::OrbitError;
use std::path::Path;

use super::steps::{
    apply_archive_friction_tasks, apply_baseline_layout, remove_legacy_task_projections,
};
use crate::contract::MigrationCompatibility;

/// Highest workspace-layout version this binary knows how to produce.
/// Bump together with a new `LAYOUT_MIGRATIONS` entry — never without one.
pub const SUPPORTED_LAYOUT_VERSION: u32 = 13;

/// Stable ordered registry of workspace-layout migrations. Append-only:
/// never renumber or edit an entry that has shipped. Every breaking
/// `.orbit/` layout change REQUIRES an entry here (see `RELEASING.md`).
pub(crate) const LAYOUT_MIGRATIONS: &[LayoutMigration] = &[
    LayoutMigration {
        version: 1,
        name: "baseline",
        description: "adopt the versioned .orbit/ layout (records the current shape; changes nothing)",
        // Records the shape older binaries already produce.
        compat: MigrationCompatibility::Additive,
        apply: apply_baseline_layout,
    },
    LayoutMigration {
        version: 2,
        name: "archive-friction-tasks",
        description: "rewrite affected task records from status 'friction' to 'archived', preserving the task and its event history",
        // Rewrites a removed status into one every binary understands; a
        // binary without this migration reads the result correctly. It never
        // re-runs, so an older writer that still records `friction` leaves
        // tasks the newer binary cannot load: not write-safe.
        compat: MigrationCompatibility::ReadCompatible,
        apply: apply_archive_friction_tasks,
    },
    LayoutMigration {
        version: 3,
        name: "remove-task-checkout-projections",
        description: "remove verified legacy .orbit/tasks symlinks without following them or touching canonical task bundles",
        // ORB-11994/12078: binaries without this migration still read tasks
        // through the removed projections — and recreate them when they
        // write.
        compat: MigrationCompatibility::Breaking,
        apply: remove_legacy_task_projections,
    },
    LayoutMigration {
        version: 4,
        name: "selective-review-contracts",
        description: "fence clients that cannot enforce captured selective before-landing review contracts; preserve existing records unchanged",
        // Additive JSON fields change delivery authority. Older readers
        // silently discard them, so they must not read or write this state.
        compat: MigrationCompatibility::Breaking,
        apply: apply_baseline_layout,
    },
    LayoutMigration {
        version: 5,
        name: "auto-task-job-schema",
        description: "fence clients that accept auto-task job fields under schemaVersion 2 or drop them; preserve existing records unchanged",
        // ORB-20237: auto-task jobs now declare schemaVersion 3. Binaries
        // before ORB-20157 drop the fields of such a job written as
        // schemaVersion 2, and binaries after it accept that form, which this
        // one refuses. Neither may read or write this workspace's jobs and
        // run snapshots, so they are fenced; a standalone schemaVersion 3
        // file is refused by every older loader on its own.
        compat: MigrationCompatibility::Breaking,
        apply: apply_baseline_layout,
    },
    LayoutMigration {
        version: 6,
        name: "visual-live-review-contracts",
        description: "fence clients without live visual final-candidate gates and strict visual-resolution records; preserve existing records unchanged",
        // New visual dispositions affect landing authority; old readers either
        // ignore manifest obligations or cannot decode populated strict records.
        compat: MigrationCompatibility::Breaking,
        apply: apply_baseline_layout,
    },
    LayoutMigration {
        version: 7,
        name: "auto-task-job-checkpoints",
        description: "fence clients that cannot preserve parked auto-task job runs, step bindings, receipts and partial parallel branches; preserve existing records unchanged",
        // ORB-20158: a run of an auto-task job carries a versioned checkpoint
        // with pending obligations. An older binary deserializes run state
        // without it and its next checkpoint write would silently drop it,
        // and it would report a deliberately parked run as interrupted.
        compat: MigrationCompatibility::Breaking,
        apply: apply_baseline_layout,
    },
    LayoutMigration {
        version: 8,
        name: "script-output-set-checkpoints",
        description: "fence clients that cannot preserve kept script output file references and parallel script-branch checkpoints; preserve existing records unchanged",
        // ORB-20866: run state may carry `script_output_sets` and a parallel
        // branch checkpointed as a `script_branch` envelope. An older binary
        // deserializes run state without the sets, so its next checkpoint
        // write silently drops the run's only references to the kept files,
        // and it reads the envelope as the branch's own output on resume.
        compat: MigrationCompatibility::Breaking,
        apply: apply_baseline_layout,
    },
    LayoutMigration {
        version: 9,
        name: "skipped-step-checkpoints",
        description: "fence clients that cannot preserve skipped-step checkpoint markers; preserve existing records unchanged",
        // A when-skipped step checkpoints success and null; skipped_steps
        // keeps that null distinct from an executed step's actual output.
        // Older writers drop the marker, and older readers restore the null
        // as an output on resume, changing downstream template behavior.
        compat: MigrationCompatibility::Breaking,
        apply: apply_baseline_layout,
    },
    LayoutMigration {
        version: 10,
        name: "resident-consensus-checkpoints",
        description: "fence readers that skip quorum checkpoints; preserve records unchanged",
        // Older readers silently skip checkpoints with consensus_decisions
        // and cannot interpret tagged decisions or quorum routes in history.
        compat: MigrationCompatibility::Breaking,
        apply: apply_baseline_layout,
    },
    LayoutMigration {
        version: 11,
        name: "compressed-audit-blobs",
        description: "require readers that can decode compressed audit blobs",
        compat: MigrationCompatibility::Breaking,
        apply: apply_baseline_layout,
    },
    LayoutMigration {
        version: 12,
        name: "record-provenance",
        description: "fence readers that reject actor fields; preserve existing records",
        // Earlier readers reject extra fields in these strict task records.
        compat: MigrationCompatibility::Breaking,
        apply: apply_baseline_layout,
    },
    LayoutMigration {
        version: 13,
        name: "resume-coupling-decisions",
        description: "fence readers that cannot decode typed resume coupling events",
        // Older task event readers reject the new closed-enum decision kind.
        compat: MigrationCompatibility::Breaking,
        apply: apply_baseline_layout,
    },
];

/// One entry in the layout-migration registry.
pub(crate) struct LayoutMigration {
    pub(crate) version: u32,
    pub(crate) name: &'static str,
    /// One-line human description surfaced by `orbit migrate --dry-run`.
    pub(crate) description: &'static str,
    /// What this migration means for a binary that does not have it. See
    /// [`MigrationCompatibility`]; declare `Breaking` when in doubt.
    pub(crate) compat: MigrationCompatibility,
    /// Applies the migration to the workspace `.orbit` directory. MUST be
    /// idempotent or staged (write-new-then-swap): a crash between `apply`
    /// and the marker write re-runs it on the next open. Directories the
    /// migration expects may be absent (fresh or partially-populated
    /// workspaces) — treat "nothing to do" as success.
    pub(crate) apply: fn(&Path) -> Result<(), OrbitError>,
}

/// This binary's layout ledger as upgrade admission compares it.
pub(crate) fn layout_compatibility() -> orbit_common::fs::generation::LedgerCompatibility {
    orbit_common::fs::generation::LedgerCompatibility::from_registry(
        LAYOUT_MIGRATIONS
            .iter()
            .map(|m| (m.version, m.compat.is_write_safe(), !m.compat.is_breaking())),
    )
}

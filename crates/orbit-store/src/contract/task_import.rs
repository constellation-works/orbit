//! Data contracts for task migration.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// How to resolve an imported task id that already exists locally (with
/// non-identical content).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportConflictPolicy {
    /// Allocate a fresh local id for the colliding task and rewrite references.
    Renumber,
    /// Leave the local task untouched and drop the incoming one.
    Skip,
    /// Abort the whole import on the first collision.
    Fail,
    /// Prefix authority: the host that minted a task id is its sole writer.
    /// A colliding id under a *foreign* prefix is a stale mirror, so the
    /// incoming bundle replaces it; a colliding id under the *local* prefix is
    /// locally owned and is never touched. Nothing is ever renumbered, which
    /// makes a repeated sync of the same archive a no-op.
    OwnerWins,
}

/// What happened to a single task during import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportAction {
    /// Landed under its original id (was free locally).
    Kept,
    /// Collided; landed under a freshly allocated id.
    Renumbered,
    /// Already present locally with identical content — skipped (idempotent).
    AlreadyPresent,
    /// Collided and `--on-conflict=skip` dropped it.
    SkippedConflict,
    /// Owner-wins: a foreign-prefix mirror was replaced by the owner's copy.
    Updated,
    /// Owner-wins: the id is under the local prefix, so the local copy is
    /// authoritative and the incoming one was dropped.
    SkippedLocalOwned,
}

/// Per-task import record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedTask {
    /// Id in the source archive.
    pub source_id: String,
    /// Id the task landed under locally (equals `source_id` unless renumbered).
    pub final_id: String,
    /// Outcome for this task.
    pub action: ImportAction,
}

/// Result of importing tasks.
#[derive(Debug, Clone)]
pub struct ImportOutcome {
    /// Target workspace the tasks landed in.
    pub workspace_id: String,
    /// True if import registered a new (previously unknown) logical workspace.
    pub registered_workspace: bool,
    /// Per-task records.
    pub tasks: Vec<ImportedTask>,
    /// Old→new id map for renumbered tasks (empty if none renumbered).
    pub id_remap: BTreeMap<String, String>,
    /// Path of the written old→new mapping file, if any renumbering occurred.
    pub id_map_path: Option<PathBuf>,
}

/// Manifest written at the root of every migration archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskMigrationManifest {
    /// Migration format version the archive was written with.
    pub format_version: u32,
    /// Task artifact schema version of the bundles inside.
    pub task_schema_version: u32,
    /// Workspace id the bundles were exported from.
    pub source_workspace_id: String,
    /// Human-readable slug of the source workspace.
    pub source_workspace_slug: String,
    /// Task ids contained in the archive (canonical `ORB-00000` form).
    pub task_ids: Vec<String>,
    /// When the archive was produced.
    pub exported_at: DateTime<Utc>,
}

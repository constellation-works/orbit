use chrono::{DateTime, Utc};
use orbit_types::task::{
    TaskEnvelopeV2, TaskPriority, TaskRelationType, TaskStatus, TaskType, normalize_task_tags,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct BindWorkspaceParams {
    /// Task-store partition id to bind the checkout to, or `None` to mint one.
    /// A distinct namespace from the workspace-registry id, even when a caller
    /// passes a `ws_*` id in; see `task_workspaces_dir`.
    pub partition_id: Option<String>,
    pub slug: String,
    pub repo_root: PathBuf,
    pub workspace_path: PathBuf,
    pub orbit_dir: PathBuf,
    pub repo_fingerprint: Option<String>,
}

/// Path-free coordination record for a logical workspace.
#[derive(Debug, Clone)]
pub struct RegisterWorkspaceParams {
    /// Task-store partition the imported workspace's bundles live in.
    pub partition_id: String,
    pub slug: String,
    pub repo_fingerprint: Option<String>,
}

/// Logical task-registry row for one task-store partition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceBinding {
    /// Names the partition directory under `tasks/workspaces/`, not a
    /// workspace-registry row.
    pub partition_id: String,
    pub slug: String,
    pub repo_fingerprint: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Machine-local checkout attached to a logical workspace, when one exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceCheckoutBinding {
    /// Partition this checkout's task bundles live in.
    pub partition_id: String,
    pub repo_root: PathBuf,
    pub workspace_path: PathBuf,
    pub orbit_dir: PathBuf,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskBundleBinding {
    pub task_id: String,
    pub partition_id: String,
    pub canonical_path: PathBuf,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Envelope predicates the generated task index answers in SQL.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskIndexFilter {
    /// Empty means every status.
    pub statuses: Vec<TaskStatus>,
    pub priority: Option<TaskPriority>,
    pub job_run_id: Option<String>,
    pub tags: Vec<String>,
    /// Tasks carrying at least one of these tags. Empty means no restriction.
    pub any_tags: Vec<String>,
    /// Tasks carrying a `child_of` relation to this task, from the indexed
    /// relation rows.
    pub parent_id: Option<String>,
    /// Continue the canonical created-descending, ID-ascending scan.
    pub scan_before: Option<(DateTime<Utc>, String)>,
    /// Registered tasks to leave out: the freshness scan skips a bundle a
    /// concurrent writer holds, and a selection must not count what it cannot
    /// return.
    pub excluded_ids: Vec<String>,
}

/// Ids the generated index selected for one listing, in listing order, with
/// the exact number of index rows the filter matched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskIndexSelection {
    pub rows: Vec<TaskIndexKey>,
    pub total: usize,
}

/// One selected index row with the task status and the RFC 3339 creation time
/// the listing orders by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskIndexKey {
    pub task_id: String,
    pub created_at: String,
    pub status: String,
}

/// One task's generated index row, in the form the freshness scan compares
/// with the envelope on disk. Status, priority, and timestamps stay as the
/// strings the index stores so a row written by an older format simply fails
/// to match and triggers a rebuild.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedTaskRow {
    pub status: String,
    pub priority: String,
    /// Indexed type, or `None` when an older writer left the column unset.
    /// A populated value can still disagree with the envelope; [`Self::matches`]
    /// treats both as stale.
    pub task_type: Option<String>,
    pub job_run_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub tags: BTreeSet<String>,
    /// All generated `child_of` targets, verified before parent selection.
    pub child_of_targets: BTreeSet<String>,
}

impl IndexedTaskRow {
    /// Whether listing and defect projection fields agree with the envelope,
    /// including edits that kept `updated_at` or preserved a stale type in an
    /// older writer's upsert.
    pub fn matches(&self, envelope: &TaskEnvelopeV2) -> bool {
        let tags = normalize_task_tags(envelope.tags.clone());
        let child_of_targets = envelope
            .relations
            .iter()
            .filter(|relation| relation.relation_type == TaskRelationType::ChildOf)
            .map(|relation| relation.target.clone())
            .collect::<BTreeSet<_>>();
        let task_type = envelope.task_type.to_string();
        self.updated_at == envelope.updated_at.to_rfc3339()
            && self.created_at == envelope.created_at.to_rfc3339()
            && self.status == envelope.status.to_string()
            && self.priority == envelope.priority.to_string()
            && self.task_type.as_deref() == Some(task_type.as_str())
            && self.job_run_id == envelope.job_run_id
            && tags.len() == self.tags.len()
            && tags.iter().all(|tag| self.tags.contains(tag))
            && child_of_targets == self.child_of_targets
    }

    /// Every field [`Self::matches`] compares, in one string. A persisted
    /// envelope stamp is recorded against it, so any rewrite of the row
    /// retires the stamp. Older fingerprints without task type fail to match
    /// and cost a fresh parse.
    pub fn fingerprint(&self) -> String {
        let tags = self.tags.iter().cloned().collect::<Vec<_>>().join("\u{1f}");
        let parents = self
            .child_of_targets
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\u{1f}");
        [
            self.status.as_str(),
            self.priority.as_str(),
            self.job_run_id.as_deref().unwrap_or(""),
            self.created_at.as_str(),
            self.updated_at.as_str(),
            tags.as_str(),
            parents.as_str(),
            self.task_type.as_deref().unwrap_or(""),
        ]
        .join("\u{1e}")
    }
}

/// A freshness proof the scan recorded for one task: the envelope file's
/// stamp when its parse matched the index row with this fingerprint
/// ([`IndexedTaskRow::fingerprint`]). While both still hold, the envelope is
/// known to match its row without being parsed again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvelopeStampRecord {
    pub task_id: String,
    pub stamp: String,
    pub fingerprint: String,
}

/// A derived decision projection, never authority. Reuse only when the
/// whole-bundle stamp and the caller's projection key still match, time has
/// not moved backwards, and every request is closed. Open requests are read
/// live; their snapshots only supply the request-to-task lookup index.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskDecisionSnapshot {
    pub task_id: String,
    pub stamp: String,
    pub projection_key: String,
    pub observed_at: DateTime<Utc>,
    pub requests: Vec<orbit_types::task::DecisionRequest>,
    /// Each request's summary row and searchable text, in `requests` order.
    /// Absent on rows written before the history projection.
    #[serde(default)]
    pub history: Vec<orbit_types::task::DecisionHistoryProjection>,
}

/// A relation edge whose target uses a locally known task prefix but does not
/// resolve to any registered task bundle in the coordination registry — the
/// exact condition
/// the registry rejects at index-rebuild time. These are the "grandfathered" relations that
/// make an index rebuild fail its validator and fall back to a full bundle
/// scan (see ORB-10305).
///
/// `relation_type` carries the canonical snake_case name as stored in the
/// registry (`related_to`, `blocked_by`, …); non-task artifact targets and
/// foreign-prefix task references that legitimately remain unresolved are
/// never reported here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DanglingRelationTarget {
    pub partition_id: String,
    pub source_task_id: String,
    pub relation_type: String,
    pub target_task_id: String,
    /// Whether the generated relation index holds this edge. `false` means
    /// only the canonical bundle names it — the index is stale or missing
    /// the row the failed rebuild could not publish.
    pub indexed: bool,
}

/// Outcome of seeding the task-id allocator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllocatorSeedOutcome {
    /// Counter value before the seed.
    pub previous: u32,
    /// Counter value after the seed (the id the next allocation will hand out).
    pub next: u32,
    /// Whether the seed changed the counter (`false` when it already matched).
    pub changed: bool,
}

/// Status distribution for one complexity bucket, including the explicit
/// [`orbit_types::task::UNSET_BUCKET`] for tasks with no assessed complexity
/// (unindexed, empty, or `unassessed` — see
/// [`orbit_types::task::complexity_bucket`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskCompletionByComplexity {
    pub complexity: String,
    pub total: i64,
    pub by_status: BTreeMap<String, i64>,
}

/// One terminal task as the generated index holds it. `at` is the row's
/// `updated_at`: the moment the task reached `status`, unless a later write
/// (a comment, an artifact, a crew backfill) touched the terminal bundle again.
/// It therefore only bounds the transition from above; analytics that need the
/// transition's time read it from status history (`task_terminal_dates` on the
/// runtime).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskTerminalTransition {
    /// Empty when an older owner answered a worker read without it.
    #[serde(default)]
    pub task_id: String,
    pub status: TaskStatus,
    /// Complexity bucket, as in [`TaskCompletionByComplexity::complexity`].
    pub complexity: String,
    pub at: DateTime<Utc>,
    /// The task's `created_at`; `None` when an older owner omitted it.
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
    /// Current indexed tags, sorted.
    #[serde(default)]
    pub tags: Vec<String>,
}

/// One `bug` task as the generated index holds it: a defect, dated when it
/// was filed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDefectFiling {
    pub task_id: String,
    /// The task's `created_at`.
    pub filed_at: DateTime<Utc>,
    /// Indexed tags, which carry the finding's provenance (`qa-sweep`,
    /// `code-review`, …).
    pub tags: Vec<String>,
    /// The indexed `type` of each `regression_from` target, `None` when the
    /// target is outside this workspace's index or not indexed yet. Empty when
    /// the defect names no cause.
    pub regression_from_types: Vec<Option<TaskType>>,
}

//! Parameter and projection types for the SQLite friction store (ORB-10680).

use chrono::{DateTime, Utc};
use orbit_types::record::{FrictionRecord, FrictionStatus};
use std::path::PathBuf;

/// Everything `orbit.friction` action `add` needs to allocate and persist a record.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FrictionAddParams {
    pub actor: Option<Box<orbit_types::identity::RecordActor>>,
    pub model: String,
    /// The record's handle. Pass the author's title or `None` to derive one
    /// from the body.
    pub title: Option<String>,
    pub body: String,
    pub tags: Vec<String>,
    /// Initial status for the record. Automation can publish informational
    /// events as resolved without a follow-up mutation; ordinary additions
    /// remain open.
    #[serde(default)]
    pub status: FrictionStatus,
    pub during_task: Option<String>,
    /// Applicability resolved by the owner before submitting the report.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applicable_workspace_ids: Vec<String>,
    pub created_at: DateTime<Utc>,
}

/// Predicate and page for a friction read.
///
/// Every field here is pushed into SQL. The store never decodes a row the
/// caller did not ask for, so peak memory tracks `limit`, not corpus size.
#[derive(Debug, Clone, Default)]
pub struct FrictionListFilter {
    pub model: Option<String>,
    /// Statuses a record may have. Empty means any status.
    pub statuses: Vec<FrictionStatus>,
    pub tag: Option<String>,
    /// Substring match across id, title, model, status, `during_task`, tags,
    /// and body. Matched case-insensitively inside SQLite.
    pub q: Option<String>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    /// Maximum rows to decode. `None` means "every match".
    pub limit: Option<usize>,
    /// Rows to skip before decoding, applied by SQLite.
    pub offset: usize,
    /// Page newest first rather than oldest first.
    pub newest_first: bool,
}

#[derive(Debug, Clone)]
pub struct FrictionUpdateParams {
    pub status: Option<FrictionStatus>,
    pub tags: Option<Vec<String>>,
    /// `Some(Some(title))` sets the stored title; `Some(None)` clears it and
    /// restores derivation from the body.
    pub title: Option<Option<String>>,
    pub body: Option<String>,
    pub resolved_by_task: Option<String>,
    /// `Some(Some(workspace))` records the owning workspace (curation's
    /// `rehome_required` disposition); `Some(None)` clears it.
    pub rehome_to: Option<Option<String>>,
    pub updated_at: DateTime<Utc>,
}

/// Result of resolving a friction against verified landing evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrictionLandingOutcome {
    /// This landing resolved the record and appended its evidence.
    Resolved,
    /// An earlier resolution was preserved without a write.
    AlreadyResolved,
    /// The target does not exist in this workspace.
    Missing,
}

/// Where `orbit.friction.rehome` moves a record, resolved by the caller.
///
/// Both workspaces share this host's store, so the move is one transaction:
/// the owning workspace gains a copy and the source record is resolved with a
/// pointer to it, or neither happens.
#[derive(Debug, Clone)]
pub struct FrictionRehomeParams {
    /// The owning workspace's friction partition, its `workspace_id()`.
    pub target_workspace_id: String,
    /// The owning workspace's friction root; its tag taxonomy lives there.
    pub target_files_root: PathBuf,
    /// Registered name of the owning workspace, recorded in `rehome_to` and in
    /// the source's forwarding note.
    pub target_label: String,
    /// Registered name of the source workspace, recorded in the moved copy's
    /// provenance note.
    pub source_label: String,
    pub rehomed_at: DateTime<Utc>,
}

/// Both halves of a completed re-home.
#[derive(Debug, Clone)]
pub struct FrictionRehomeOutcome {
    /// The source record, now resolved and pointing at `target`.
    pub source: StoredFrictionRecord,
    /// The copy in the owning workspace, under an ID allocated there.
    pub target: StoredFrictionRecord,
    /// The workspace partition that stores `target`.
    pub target_workspace_id: String,
    /// Source tags the owning workspace's taxonomy does not define.
    pub dropped_tags: Vec<String>,
}

/// Persisted friction record wrapper. The identity in `record.model` is
/// per-invocation actual execution (sourced from the friction add call site).
#[derive(Debug, Clone)]
pub struct StoredFrictionRecord {
    pub record: FrictionRecord,
    /// Logical workspace IDs; separate from the origin and custom taxonomy.
    pub applicable_workspace_ids: Vec<String>,
    /// The legacy Markdown file this record was imported from, retained as
    /// read-only rollback evidence for one release.
    ///
    /// `None` for every record written after the SQLite cutover — the wire
    /// projection reports `null` rather than inventing a path that no reader
    /// could open (ADR-0345).
    pub path: Option<PathBuf>,
}

/// Record and identity read together from the hub ledger.
#[derive(Debug, Clone)]
pub struct IdentifiedFriction {
    pub stored: StoredFrictionRecord,
    pub workspace_id: String,
    pub canonical_id: Option<String>,
}

/// Filters applied within an already authorized set of origin partitions.
#[derive(Debug, Clone, Default)]
pub struct FrictionReadFilter {
    pub page: FrictionListFilter,
    pub applicable_workspace_id: Option<String>,
    /// Tags a record must carry. The requested and stored tags both use the
    /// shared per-character case fold (`unicode_lower`) for comparison, so
    /// `Σ`, `σ` and `ς` compare equal in friction tag filters.
    pub tags: Vec<String>,
    /// Tags a record must not carry, matched with the same shared case fold
    /// as `tags`.
    pub exclude_tags: Vec<String>,
    /// Lowercase tag prefixes, each ending in `:`; a record carrying a tag
    /// that starts with one is dropped.
    pub exclude_tag_namespaces: Vec<String>,
}

/// Friction count for one reporting model label, as `orbit.friction.stats`
/// reads it: the row count is bounded by distinct model labels, not by
/// corpus size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrictionReportedCount {
    pub model: String,
    pub count: u64,
}

/// Records no `(tag, family)` cell can hold, each counted once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrictionTagExclusions {
    /// Records with no tag.
    pub untagged: u64,
    /// Tagged records whose reporting model is blank.
    pub tagged_without_model: u64,
}

/// Aggregate inputs for the shared rate projection. No report bodies are read.
#[derive(Debug, Default)]
pub struct FrictionCounts {
    pub by_status: std::collections::BTreeMap<String, u64>,
    pub resolved_this_month: u64,
    pub by_model: Vec<FrictionReportedCount>,
    pub by_tag_and_model: Vec<(String, String, u64)>,
    pub tag_exclusions: FrictionTagExclusions,
}

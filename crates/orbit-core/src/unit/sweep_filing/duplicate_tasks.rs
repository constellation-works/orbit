//! Shared deterministic duplicate-task assessment for finding sweep actions.
//!
//! Exact generated-key tags remain the authoritative fast path. When that
//! path misses, rejected exact-key tasks may have a still-open covering
//! owner through an inbound Supersedes relation, with duplicate comments read
//! only for legacy records without that relation. Otherwise a candidate is
//! compared with every still-open task using caller-supplied, high-confidence fingerprints.
//! A fingerprint must match in full; individual keywords never carry a
//! duplicate decision.
//!
//! A candidate may also carry a rejected-owner fingerprint. An exact-key task
//! that was rejected on its own merits then suppresses the candidate for as
//! long as that fingerprint still matches the rejected task's text, so a
//! finding an implementer correctly refused is not re-filed unchanged.
//! Anchors the fingerprint marks as colocated must describe one alert the
//! rejected task owns, so a grouped owner cannot satisfy a changed alert with
//! a sibling's location. A task that records its alerts as a typed creation
//! decision is matched on that decision; only a task filed before it was
//! typed is matched against one bullet of its per-alert evidence ledger.

use orbit_common::security::redaction::redact_all;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{
    CodeScanningAlertEvidence, CodeScanningGroupEvidence, Task, TaskComment, TaskHistoryEntry,
    TaskRelationType, TaskStatus, is_valid_orb_task_id,
};
use serde_json::{Value, json};
use std::cell::{OnceCell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::app::task::{self, task_has_all_normalized_tags};
use crate::runtime::Run;
use crate::runtime::stored::task_access::ListedRow;

const MAX_EVIDENCE_FIELDS: usize = 6;

const MAX_EVIDENCE_CHARS: usize = 160;

/// Persisted heading written by `append_alert_ledger`. Rejected grouped tasks
/// already store these bytes; matching a renamed heading would stop binding
/// an alert to its own location and restore cross-alert suppression.
const PER_ALERT_LEDGER_HEADING: &str = "Per-alert evidence ledger";

/// Words the sweep writer emits as fixed labels. Their case is prose, so they
/// compare case-insensitively; every other token keeps its exact case.
const EXACT_LABEL_WORDS: [&str; 5] = ["alert", "rule", "location", "line", "lines"];

/// Why a covering task owns a candidate, serialized snake_case at the report
/// boundary (`exact_key`, `material_coverage`, `rejected_owner`,
/// `confirmed_duplicate`, `open_compiler_diagnostics`, `covered_by_repair`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DuplicateMatchKind {
    ExactKey,
    MaterialCoverage,
    RejectedOwner,
    ConfirmedDuplicate,
    OpenCompilerDiagnostics,
    CoveredByRepair,
}

pub(crate) trait DuplicateTaskLookup {
    fn list_tasks_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError>;

    /// Shared so a snapshot hands the same allocation to every candidate
    /// instead of cloning the workspace's task list per assessment.
    fn list_tasks(&self) -> Result<Rc<[Task]>, OrbitError>;

    /// Every task's envelope without body documents, for scans that first
    /// select by status, tags, relations or timestamps and hydrate only
    /// the selected tasks with [`Self::get_task`]. Defaults to the full
    /// listing, which answers the same fields with bodies attached.
    fn list_task_metadata(&self) -> Result<Rc<[Task]>, OrbitError> {
        self.list_tasks()
    }

    /// Metadata for tasks carrying all of `tags` without hydrating bodies or
    /// reading event logs. Defaults to filtering [`Self::list_task_metadata`].
    fn list_task_metadata_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        let normalized = orbit_types::task::normalize_task_tags(tags.to_vec());
        Ok(self
            .list_task_metadata()?
            .iter()
            .filter(|task| task_has_all_normalized_tags(task, &normalized))
            .cloned()
            .collect())
    }

    /// The canonical task, every artifact payload verified. Use it for any
    /// decision that reads a payload.
    fn get_task(&self, task_id: &str) -> Result<Task, OrbitError>;

    /// The task as its listed row reads it: envelope, bodies, history,
    /// comments and manifest validated, artifact payloads not hashed. For a
    /// scan that judges identity and history before it may need a payload,
    /// so an unrelated task's unreadable payload cannot fail the batch.
    fn get_listed_task(&self, task_id: &str) -> Result<Task, OrbitError>;

    fn get_task_comments(&self, task_id: &str) -> Result<Rc<[TaskComment]>, OrbitError>;

    /// A task's history, read for the typed creation decision a
    /// rejected-owner colocated binding matches on.
    fn get_task_history(&self, task_id: &str) -> Result<Rc<[TaskHistoryEntry]>, OrbitError>;

    /// The canonical text a material-coverage match searches for `task`:
    /// its own fields plus its comments, canonicalized once. A snapshot
    /// lookup memoizes it per task, so assessing many candidates against
    /// the same workspace neither re-reads comments nor re-canonicalizes
    /// bodies that cannot have changed during the action.
    fn searchable_text(&self, task: &Task) -> Result<Rc<str>, OrbitError> {
        let comments = self.get_task_comments(&task.id)?;
        Ok(Rc::from(searchable_task_text(task, &comments)))
    }
}

impl DuplicateTaskLookup for Run {
    fn list_tasks_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        task::list_tasks_by_tags(self.stored(), tags)
    }

    fn list_tasks(&self) -> Result<Rc<[Task]>, OrbitError> {
        task::list_tasks(self.stored()).map(Rc::from)
    }

    fn list_task_metadata(&self) -> Result<Rc<[Task]>, OrbitError> {
        task::list_task_metadata(self.stored()).map(Rc::from)
    }

    fn list_task_metadata_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        task::list_task_metadata_by_tags(self.stored(), tags)
    }

    fn get_task(&self, task_id: &str) -> Result<Task, OrbitError> {
        task::get_task(self.stored(), task_id)
    }

    fn get_listed_task(&self, task_id: &str) -> Result<Task, OrbitError> {
        match task::listed_task_row(self.stored(), task_id)? {
            ListedRow::Row(row) => Ok(row.task),
            ListedRow::Absent => Err(OrbitError::not_found(
                NotFoundKind::Task,
                task_id.to_string(),
            )),
            // Older claimed owners that do not serve `listed_task` fall back
            // to the canonical task projection.
            ListedRow::Unserved(_) => task::get_task(self.stored(), task_id),
        }
    }

    fn get_task_comments(&self, task_id: &str) -> Result<Rc<[TaskComment]>, OrbitError> {
        task::get_task_comments(self.stored(), task_id).map(Rc::from)
    }

    fn get_task_history(&self, task_id: &str) -> Result<Rc<[TaskHistoryEntry]>, OrbitError> {
        task::get_task_history(self.stored(), task_id).map(Rc::from)
    }
}

/// One action's read-through snapshot over another lookup.
///
/// `find_covering_task` lists every task and reads every open task's comments
/// once per candidate. An action that assesses many candidates — one per
/// cluster and one per legacy key in the CI sweep — would otherwise
/// re-hydrate the whole workspace for each of them. The snapshot fills
/// lazily, so the open exact-key fast path still never lists broadly, and it is
/// dropped with the action, so nothing it caches can outlive the reads it
/// was taken from. Tag queries, direct task reads and each task's
/// canonical searchable text are likewise served from the snapshot after
/// their first read, so repeated candidates re-check the same evidence
/// instead of re-hydrating it.
pub(crate) struct SnapshotDuplicateLookup<'a, L: ?Sized> {
    inner: &'a L,
    tasks: OnceCell<Rc<[Task]>>,
    metadata: OnceCell<Rc<[Task]>>,
    comments: RefCell<BTreeMap<String, Rc<[TaskComment]>>>,
    history: RefCell<BTreeMap<String, Rc<[TaskHistoryEntry]>>>,
    searchable: RefCell<BTreeMap<String, Rc<str>>>,
    by_id: RefCell<BTreeMap<String, Task>>,
    by_tags: RefCell<BTreeMap<Vec<String>, Rc<[Task]>>>,
    metadata_by_tags: RefCell<BTreeMap<Vec<String>, Rc<[Task]>>>,
    listed: RefCell<BTreeMap<String, Task>>,
    listed_by_id: OnceCell<BTreeMap<String, Task>>,
}

impl<'a, L: DuplicateTaskLookup + ?Sized> SnapshotDuplicateLookup<'a, L> {
    pub(crate) fn new(inner: &'a L) -> Self {
        Self {
            inner,
            tasks: OnceCell::new(),
            metadata: OnceCell::new(),
            comments: RefCell::new(BTreeMap::new()),
            history: RefCell::new(BTreeMap::new()),
            searchable: RefCell::new(BTreeMap::new()),
            by_id: RefCell::new(BTreeMap::new()),
            by_tags: RefCell::new(BTreeMap::new()),
            metadata_by_tags: RefCell::new(BTreeMap::new()),
            listed: RefCell::new(BTreeMap::new()),
            listed_by_id: OnceCell::new(),
        }
    }

    /// A task from the hydrated listing, which already read every bundle.
    fn hydrated_task(&self, task_id: &str) -> Option<Task> {
        let tasks = self.tasks.get()?;
        let listed = self.listed_by_id.get_or_init(|| {
            tasks
                .iter()
                .map(|task| (task.id.clone(), task.clone()))
                .collect()
        });
        listed.get(task_id).cloned()
    }
}

impl<L: DuplicateTaskLookup + ?Sized> DuplicateTaskLookup for SnapshotDuplicateLookup<'_, L> {
    fn list_tasks_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        if let Some(tasks) = self.by_tags.borrow().get(tags) {
            return Ok(tasks.iter().cloned().collect());
        }
        // Once the full listing is hydrated it answers tag selections
        // directly, with the store's all-tags-required semantics.
        if let Some(tasks) = self.tasks.get() {
            return Ok(tasks
                .iter()
                .filter(|task| {
                    tags.iter()
                        .all(|required| task.tags.iter().any(|tag| tag == required))
                })
                .cloned()
                .collect());
        }
        let tasks: Rc<[Task]> = Rc::from(self.inner.list_tasks_by_tags(tags)?);
        self.by_tags
            .borrow_mut()
            .insert(tags.to_vec(), Rc::clone(&tasks));
        Ok(tasks.iter().cloned().collect())
    }

    fn list_tasks(&self) -> Result<Rc<[Task]>, OrbitError> {
        if let Some(tasks) = self.tasks.get() {
            return Ok(Rc::clone(tasks));
        }
        // A failed hydration is not cached: the caller fails the whole action
        // on the first error, so there is no retry to serve stale emptiness to.
        let tasks = self.inner.list_tasks()?;
        Ok(Rc::clone(self.tasks.get_or_init(|| tasks)))
    }

    fn list_task_metadata(&self) -> Result<Rc<[Task]>, OrbitError> {
        // The hydrated listing carries every envelope field in full, so
        // it answers a selection without a second store pass.
        if let Some(tasks) = self.tasks.get() {
            return Ok(Rc::clone(tasks));
        }
        if let Some(tasks) = self.metadata.get() {
            return Ok(Rc::clone(tasks));
        }
        let tasks = self.inner.list_task_metadata()?;
        Ok(Rc::clone(self.metadata.get_or_init(|| tasks)))
    }

    fn list_task_metadata_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        let normalized = orbit_types::task::normalize_task_tags(tags.to_vec());
        if let Some(tasks) = self.metadata_by_tags.borrow().get(&normalized) {
            return Ok(tasks.iter().cloned().collect());
        }
        if let Some(tasks) = self.tasks.get().or_else(|| self.metadata.get()) {
            return Ok(tasks
                .iter()
                .filter(|task| task_has_all_normalized_tags(task, &normalized))
                .cloned()
                .collect());
        }
        let tasks: Rc<[Task]> = Rc::from(self.inner.list_task_metadata_by_tags(&normalized)?);
        self.metadata_by_tags
            .borrow_mut()
            .insert(normalized, Rc::clone(&tasks));
        Ok(tasks.iter().cloned().collect())
    }

    fn get_task(&self, task_id: &str) -> Result<Task, OrbitError> {
        if let Some(task) = self.by_id.borrow().get(task_id) {
            return Ok(task.clone());
        }
        // A hydrated listing already read every bundle, so a keyed read
        // would only repeat it.
        if let Some(task) = self.hydrated_task(task_id) {
            return Ok(task);
        }
        let task = self.inner.get_task(task_id)?;
        self.by_id
            .borrow_mut()
            .insert(task_id.to_string(), task.clone());
        Ok(task)
    }

    fn get_listed_task(&self, task_id: &str) -> Result<Task, OrbitError> {
        // A canonical read already validated everything a listed read does.
        if let Some(task) = self.by_id.borrow().get(task_id) {
            return Ok(task.clone());
        }
        if let Some(task) = self.hydrated_task(task_id) {
            return Ok(task);
        }
        if let Some(task) = self.listed.borrow().get(task_id) {
            return Ok(task.clone());
        }
        let task = self.inner.get_listed_task(task_id)?;
        self.listed
            .borrow_mut()
            .insert(task_id.to_string(), task.clone());
        Ok(task)
    }

    fn get_task_comments(&self, task_id: &str) -> Result<Rc<[TaskComment]>, OrbitError> {
        if let Some(comments) = self.comments.borrow().get(task_id) {
            return Ok(Rc::clone(comments));
        }
        let comments = self.inner.get_task_comments(task_id)?;
        self.comments
            .borrow_mut()
            .insert(task_id.to_string(), Rc::clone(&comments));
        Ok(comments)
    }

    fn get_task_history(&self, task_id: &str) -> Result<Rc<[TaskHistoryEntry]>, OrbitError> {
        if let Some(history) = self.history.borrow().get(task_id) {
            return Ok(Rc::clone(history));
        }
        let history = self.inner.get_task_history(task_id)?;
        self.history
            .borrow_mut()
            .insert(task_id.to_string(), Rc::clone(&history));
        Ok(history)
    }

    fn searchable_text(&self, task: &Task) -> Result<Rc<str>, OrbitError> {
        if let Some(text) = self.searchable.borrow().get(&task.id) {
            return Ok(Rc::clone(text));
        }
        let comments = self.get_task_comments(&task.id)?;
        let text: Rc<str> = Rc::from(searchable_task_text(task, &comments));
        self.searchable
            .borrow_mut()
            .insert(task.id.clone(), Rc::clone(&text));
        Ok(text)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DuplicateCandidate {
    exact_tag: String,
    fingerprints: Vec<CoverageFingerprint>,
    completed_fingerprints: Vec<CoverageFingerprint>,
    rejected_owner_fingerprint: Option<CoverageFingerprint>,
}

impl DuplicateCandidate {
    pub(crate) fn new(exact_tag: String, fingerprints: Vec<CoverageFingerprint>) -> Self {
        Self {
            exact_tag,
            fingerprints,
            completed_fingerprints: Vec::new(),
            rejected_owner_fingerprint: None,
        }
    }

    pub(crate) fn with_completed_fingerprints(
        mut self,
        fingerprints: Vec<CoverageFingerprint>,
    ) -> Self {
        self.completed_fingerprints = fingerprints;
        self
    }

    /// Suppress the candidate while a task rejected under its exact key still
    /// records everything `fingerprint` names. A rejection that points at a
    /// covering owner is a duplicate verdict, not one on the finding, and never
    /// suppresses.
    pub(crate) fn with_rejected_owner_fingerprint(
        mut self,
        fingerprint: CoverageFingerprint,
    ) -> Self {
        self.rejected_owner_fingerprint = Some(fingerprint);
        self
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CoverageFingerprint {
    name: &'static str,
    anchors: Vec<CoverageAnchor>,
    /// Anchor `field` names that a rejected-owner match must satisfy together
    /// from one per-alert ledger bullet. Empty keeps whole-text matching.
    colocated_fields: &'static [&'static str],
    /// The alert those fields describe, matched against a rejected task's
    /// typed creation decision instead of its ledger prose.
    colocated_alert: Option<ColocatedAlert>,
}

impl CoverageFingerprint {
    pub(crate) fn new(name: &'static str, anchors: Vec<CoverageAnchor>) -> Self {
        Self {
            name,
            anchors,
            colocated_fields: &[],
            colocated_alert: None,
        }
    }

    /// Require `fields` to co-occur in one ledger bullet when the rejected
    /// task records a per-alert ledger. A body without that ledger, such as
    /// a single-alert record, still matches these anchors across the whole
    /// task text.
    pub(crate) fn with_colocated_fields(mut self, fields: &'static [&'static str]) -> Self {
        self.colocated_fields = fields;
        self
    }

    /// Bind the colocated fields to `alert` for a rejected task that records
    /// its alerts as a typed creation decision.
    pub(crate) fn with_colocated_alert(mut self, alert: ColocatedAlert) -> Self {
        self.colocated_alert = Some(alert);
        self
    }
}

/// One alert's number and location, compared as values against the alerts a
/// rejected task's typed creation decision owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ColocatedAlert {
    number: u64,
    path: String,
    /// `(start, end)`; a missing end is the start line, as the prose renders.
    lines: Option<(u64, u64)>,
}

impl ColocatedAlert {
    pub(crate) fn new(
        number: u64,
        path: impl Into<String>,
        start_line: Option<u64>,
        end_line: Option<u64>,
    ) -> Self {
        Self {
            number,
            path: path.into(),
            lines: start_line.map(|start| (start, end_line.unwrap_or(start))),
        }
    }

    fn of(evidence: &CodeScanningAlertEvidence) -> Self {
        Self::new(
            evidence.number,
            evidence.path.as_str(),
            evidence.start_line,
            evidence.end_line,
        )
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CoverageAnchor {
    field: &'static str,
    value: String,
}

impl CoverageAnchor {
    pub(crate) fn new(field: &'static str, value: impl Into<String>) -> Self {
        Self {
            field,
            value: value.into(),
        }
    }
}

/// The task a duplicate match was derived from. Internal and never
/// serialized: the rendered evidence keeps its own `matched_fields` rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DuplicateMatchSource {
    /// The matched task is itself the source of the match.
    MatchedOwner,
    /// The match came from this rejected exact-key task, whose rejection
    /// pointed at (or, for a rejected-owner match, is) the matched task.
    RejectedTask { task_id: String },
}

#[derive(Debug, Clone)]
pub(crate) struct DuplicateTaskMatch {
    pub task_id: String,
    pub match_kind: DuplicateMatchKind,
    pub evidence: Value,
    pub source: DuplicateMatchSource,
}

impl DuplicateTaskMatch {
    /// A match whose source is the matched task itself.
    pub(crate) fn owned(task_id: String, match_kind: DuplicateMatchKind, evidence: Value) -> Self {
        Self {
            task_id,
            match_kind,
            evidence,
            source: DuplicateMatchSource::MatchedOwner,
        }
    }

    /// The task whose identity record supplied the match: the original
    /// rejected task when there is one, else the matched owner.
    pub(crate) fn source_task_id(&self) -> &str {
        match &self.source {
            DuplicateMatchSource::MatchedOwner => &self.task_id,
            DuplicateMatchSource::RejectedTask { task_id } => task_id,
        }
    }
}

enum RejectedTaskOwnership {
    SupersededBy(String),
    LegacyCoveredBy(String),
    OwnRejection,
}

/// A rejected task's creation history carries a decision other than
/// code-scanning alert evidence.
struct MismatchedDecision;

struct RejectedTaskOwner<'a> {
    task: &'a Task,
    ownership: RejectedTaskOwnership,
}

/// Find a still-open task covering `candidate`.
///
/// The tag query deliberately happens before the broader task listing. An
/// exact generated key is deterministic and sufficient by itself, so a broad
/// lookup is neither needed nor allowed to override it. Rejected exact-key
/// tasks are not coverage on their own; they may point at one still-open
/// owner through an inbound Supersedes relation (or a legacy duplicate comment),
/// or suppress the candidate when it opted into a rejected-owner fingerprint
/// that still matches.
pub(crate) fn find_covering_task<L>(
    lookup: &L,
    candidate: &DuplicateCandidate,
) -> Result<Option<DuplicateTaskMatch>, OrbitError>
where
    L: DuplicateTaskLookup + ?Sized,
{
    find_covering_task_at(lookup, candidate, chrono::Utc::now())
}

pub(crate) fn find_covering_task_at<L>(
    lookup: &L,
    candidate: &DuplicateCandidate,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<DuplicateTaskMatch>, OrbitError>
where
    L: DuplicateTaskLookup + ?Sized,
{
    let exact_metadata =
        lookup.list_task_metadata_by_tags(std::slice::from_ref(&candidate.exact_tag))?;
    if let Some(task) = exact_metadata
        .iter()
        .find(|task| !task.status.is_terminal())
    {
        return Ok(Some(DuplicateTaskMatch::owned(
            task.id.clone(),
            DuplicateMatchKind::ExactKey,
            bounded_evidence(
                "generated_key",
                &[CoverageAnchor::new("dedupe_tag", &candidate.exact_tag)],
            ),
        )));
    }

    // Only Rejected exact-key tasks can carry superseding/duplicate ownership
    // or rejected-owner text; skip hydrating Done and Archived bundles here.
    let rejected_tasks: Vec<Task> = exact_metadata
        .iter()
        .filter(|task| task.status == TaskStatus::Rejected)
        .map(|task| lookup.get_listed_task(&task.id))
        .collect::<Result<_, _>>()?;
    let rejected = resolve_rejected_task_ownership(lookup, &rejected_tasks)?;
    if let Some(confirmed) = confirmed_duplicate_match(lookup, candidate, &rejected)? {
        return Ok(Some(confirmed));
    }

    validate_candidate(candidate)?;
    // Select covering candidates on envelope fields first and hydrate only the
    // selected live or recent tasks, never calling the unfiltered listing so an
    // excluded expired bundle's unreadable event log cannot abort the scan.
    let metadata = lookup.list_task_metadata()?;
    let mut selected: Vec<&Task> = metadata
        .iter()
        .filter(|task| !task.status.is_terminal() || recently_completed(task, now))
        .collect();
    selected.sort_by(|left, right| left.id.cmp(&right.id));

    for meta in selected {
        let task = lookup.get_task(&meta.id)?;
        let fingerprints = if !task.status.is_terminal() {
            &candidate.fingerprints
        } else if recently_completed(&task, now) {
            &candidate.completed_fingerprints
        } else {
            continue;
        };
        // No fingerprint can match, so comments and text are not read.
        if fingerprints.is_empty() {
            continue;
        }
        let searchable = lookup.searchable_text(&task)?;
        if let Some(fingerprint) = fingerprints
            .iter()
            .find(|fingerprint| fingerprint_matches(&searchable, fingerprint))
        {
            return Ok(Some(DuplicateTaskMatch::owned(
                task.id.clone(),
                DuplicateMatchKind::MaterialCoverage,
                bounded_evidence(fingerprint.name, &fingerprint.anchors),
            )));
        }
    }

    rejected_owner_match(lookup, candidate, &rejected)
}

fn resolve_rejected_task_ownership<'a, L>(
    lookup: &L,
    exact_tasks: &'a [Task],
) -> Result<Vec<RejectedTaskOwner<'a>>, OrbitError>
where
    L: DuplicateTaskLookup + ?Sized,
{
    let mut rejected = exact_tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Rejected)
        .collect::<Vec<_>>();
    if rejected.is_empty() {
        return Ok(Vec::new());
    }
    rejected.sort_by(|left, right| left.id.cmp(&right.id));
    let all_tasks = lookup.list_task_metadata()?;
    rejected
        .into_iter()
        .map(|task| {
            let superseding = all_tasks
                .iter()
                .filter(|owner| {
                    owner.relations.iter().any(|relation| {
                        matches!(relation.relation_type, TaskRelationType::Supersedes)
                            && relation.target == task.id
                    })
                })
                // Prefer a live owner, then use stable task order if several
                // replacements supersede the same source. Even a terminal
                // relation prevents fallback to misleading legacy prose.
                .min_by_key(|owner| (owner.status.is_terminal(), &owner.id));
            let ownership = if let Some(owner) = superseding {
                RejectedTaskOwnership::SupersededBy(owner.id.clone())
            } else {
                let comments = lookup.get_task_comments(&task.id)?;
                legacy_covering_owner_from_comments(&task.id, &comments).map_or(
                    RejectedTaskOwnership::OwnRejection,
                    RejectedTaskOwnership::LegacyCoveredBy,
                )
            };
            Ok(RejectedTaskOwner { task, ownership })
        })
        .collect()
}

fn rejected_owner_match<L>(
    lookup: &L,
    candidate: &DuplicateCandidate,
    rejected: &[RejectedTaskOwner<'_>],
) -> Result<Option<DuplicateTaskMatch>, OrbitError>
where
    L: DuplicateTaskLookup + ?Sized,
{
    let Some(fingerprint) = &candidate.rejected_owner_fingerprint else {
        return Ok(None);
    };
    for owner in rejected {
        if !matches!(owner.ownership, RejectedTaskOwnership::OwnRejection) {
            continue;
        }
        let task = owner.task;
        let comments = lookup.get_task_comments(&task.id)?;
        let history = if fingerprint.colocated_alert.is_some() {
            lookup.get_task_history(&task.id)?
        } else {
            Rc::from([])
        };
        if !rejected_owner_fingerprint_matches(task, &comments, &history, fingerprint) {
            continue;
        }
        let mut anchors = vec![CoverageAnchor::new("rejected_task_id", task.id.as_str())];
        anchors.extend(fingerprint.anchors.iter().cloned());
        return Ok(Some(DuplicateTaskMatch {
            task_id: task.id.clone(),
            match_kind: DuplicateMatchKind::RejectedOwner,
            evidence: bounded_evidence(fingerprint.name, &anchors),
            source: DuplicateMatchSource::RejectedTask {
                task_id: task.id.clone(),
            },
        }));
    }
    Ok(None)
}

fn confirmed_duplicate_match<L>(
    lookup: &L,
    candidate: &DuplicateCandidate,
    rejected: &[RejectedTaskOwner<'_>],
) -> Result<Option<DuplicateTaskMatch>, OrbitError>
where
    L: DuplicateTaskLookup + ?Sized,
{
    if rejected.is_empty() {
        return Ok(None);
    }
    let metadata = lookup.list_task_metadata()?;
    for rejected_owner in rejected {
        let task = rejected_owner.task;
        let (owner_id, evidence_name) = match &rejected_owner.ownership {
            RejectedTaskOwnership::SupersededBy(id) => (id, "rejected_duplicate_relation"),
            RejectedTaskOwnership::LegacyCoveredBy(id) => (id, "rejected_duplicate_comment"),
            RejectedTaskOwnership::OwnRejection => continue,
        };
        // Terminal owners cannot cover a duplicate. Their history or artifact
        // payloads need not be readable to make that envelope-only decision.
        if metadata
            .iter()
            .any(|owner| owner.id == *owner_id && owner.status.is_terminal())
        {
            continue;
        }
        match lookup.get_task(owner_id) {
            Ok(owner) if !owner.status.is_terminal() => {
                return Ok(Some(DuplicateTaskMatch {
                    task_id: owner.id.clone(),
                    match_kind: DuplicateMatchKind::ConfirmedDuplicate,
                    evidence: bounded_evidence(
                        evidence_name,
                        &[
                            CoverageAnchor::new("rejected_task_id", task.id.as_str()),
                            CoverageAnchor::new("covering_task_id", owner.id.as_str()),
                            CoverageAnchor::new("dedupe_tag", &candidate.exact_tag),
                        ],
                    ),
                    source: DuplicateMatchSource::RejectedTask {
                        task_id: task.id.clone(),
                    },
                }));
            }
            Ok(_) => continue,
            Err(error) if is_task_not_found(&error) => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

/// LEGACY READER — comment-only duplicate verdicts written before typed
/// ownership, including operator comments. Never called when an inbound
/// Supersedes relation exists, even if its owner has become terminal.
// compat-until: 2026-11-25 (04dc578243de, ORB-18752)
fn legacy_covering_owner_from_comments(
    rejected_id: &str,
    comments: &[TaskComment],
) -> Option<String> {
    let mut owner = None;
    for comment in comments {
        if let Some(found) = legacy_covering_owner_from_message(rejected_id, &comment.message) {
            owner = Some(found);
        }
    }
    owner
}

// Private to this module; exercised through the crate-root runtime tests.
fn legacy_covering_owner_from_message(rejected_id: &str, message: &str) -> Option<String> {
    const COVERING_OWNER_MARKERS: &[&str] = &[
        "duplicate of",
        "covering implementation",
        "covering task",
        "covering repair",
        "covering work",
        "covered by",
    ];
    let lowered = message.to_ascii_lowercase();
    let mut owner = None;
    for marker in COVERING_OWNER_MARKERS {
        let mut from = 0;
        while let Some(pos) = lowered[from..].find(marker) {
            let after = from + pos + marker.len();
            if let Some(id) = first_task_id_in(&message[after..])
                && id != rejected_id
            {
                owner = Some(id);
            }
            from = after;
        }
    }
    owner
}

fn first_task_id_in(text: &str) -> Option<String> {
    let mut current = String::new();
    for character in text.chars() {
        if character.is_ascii_alphanumeric() || character == '-' {
            current.push(character);
            continue;
        }
        if let Some(id) = take_task_id(&mut current) {
            return Some(id);
        }
    }
    take_task_id(&mut current)
}

fn take_task_id(current: &mut String) -> Option<String> {
    let candidate = std::mem::take(current);
    is_valid_orb_task_id(&candidate).then_some(candidate)
}

fn is_task_not_found(error: &OrbitError) -> bool {
    matches!(
        error,
        OrbitError::NotFound {
            kind: NotFoundKind::Task,
            ..
        }
    )
}

fn validate_candidate(candidate: &DuplicateCandidate) -> Result<(), OrbitError> {
    if candidate.exact_tag.trim().is_empty()
        || candidate.fingerprints.is_empty()
        || candidate
            .fingerprints
            .iter()
            .any(|fingerprint| fingerprint.anchors.is_empty())
        || candidate
            .fingerprints
            .iter()
            .flat_map(|fingerprint| &fingerprint.anchors)
            .any(|anchor| canonical_text(&anchor.value).trim().is_empty())
    {
        return Err(OrbitError::InvalidInput(
            "duplicate-task candidate has an incomplete coverage fingerprint".to_string(),
        ));
    }
    Ok(())
}

fn fingerprint_matches(searchable: &str, fingerprint: &CoverageFingerprint) -> bool {
    anchors_match(searchable, fingerprint.anchors.iter())
}

fn rejected_owner_fingerprint_matches(
    task: &Task,
    comments: &[TaskComment],
    history: &[TaskHistoryEntry],
    fingerprint: &CoverageFingerprint,
) -> bool {
    // Exact tokens, not `canonical_text`: a rule id or path that differs only
    // by `-`, `_`, `.` or case is a different finding, and the rejected-owner
    // contract files it again.
    let searchable = exact_tokens(&searchable_task_raw_text(task, comments));
    if fingerprint.colocated_fields.is_empty() {
        return exact_anchors_match(&searchable, fingerprint.anchors.iter());
    }
    // A binding that names an anchor this fingerprint does not carry cannot
    // be checked, so it must not suppress.
    if fingerprint.colocated_fields.iter().any(|field| {
        !fingerprint
            .anchors
            .iter()
            .any(|anchor| anchor.field == *field)
    }) {
        return false;
    }
    let (colocated, rest): (Vec<&CoverageAnchor>, Vec<&CoverageAnchor>) = fingerprint
        .anchors
        .iter()
        .partition(|anchor| fingerprint.colocated_fields.contains(&anchor.field));
    if !exact_anchors_match(&searchable, rest.iter().copied()) {
        return false;
    }
    if let Some(wanted) = &fingerprint.colocated_alert {
        match recorded_alerts(history) {
            Ok(Some(alerts)) => return alerts.contains(wanted),
            Ok(None) => {}
            // A mismatched creation decision never falls back to prose.
            Err(MismatchedDecision) => return false,
        }
    }
    match per_alert_ledger_bullets(&task.description) {
        Some(bullets) => bullets
            .iter()
            .any(|bullet| exact_anchors_match(&exact_tokens(bullet), colocated.iter().copied())),
        None => exact_anchors_match(&searchable, colocated.iter().copied()),
    }
}

/// The alerts a code-scanning task's typed creation decision owns: every
/// member of a group, or the one alert of a per-alert task. `Ok(None)` when
/// the task was filed before its identity was typed, so the legacy ledger
/// reader decides.
fn recorded_alerts(
    history: &[TaskHistoryEntry],
) -> Result<Option<Vec<ColocatedAlert>>, MismatchedDecision> {
    match CodeScanningGroupEvidence::from_history(history) {
        Ok(Some(group)) => return Ok(Some(group.alerts.iter().map(ColocatedAlert::of).collect())),
        Ok(None) => return Ok(None),
        Err(_) => {}
    }
    match CodeScanningAlertEvidence::from_history(history) {
        Ok(Some(alert)) => Ok(Some(vec![ColocatedAlert::of(&alert)])),
        Ok(None) => Ok(None),
        Err(_) => Err(MismatchedDecision),
    }
}

/// Split text on whitespace and Markdown framing (backticks, `:`, `#`, `*`,
/// commas, semicolons, brackets, pipes) only. Unlike `canonical_text`,
/// `-`, `_`, `.`, `/` and case stay part of a token, so `foo-bar` and
/// `foo_bar` are different tokens.
fn exact_tokens(value: &str) -> Vec<String> {
    value
        .split(|character: char| {
            character.is_whitespace()
                || matches!(
                    character,
                    '`' | ':' | '#' | '*' | ',' | ';' | '(' | ')' | '[' | ']' | '|'
                )
        })
        .filter(|token| !token.is_empty())
        .map(|token| {
            if EXACT_LABEL_WORDS
                .iter()
                .any(|label| token.eq_ignore_ascii_case(label))
            {
                token.to_ascii_lowercase()
            } else {
                token.to_string()
            }
        })
        .collect()
}

/// Every anchor must appear as a contiguous run of whole exact tokens, so
/// `line 12` cannot match `line 120` nor a rule match its `-v2` sibling.
fn exact_anchors_match<'a>(
    tokens: &[String],
    anchors: impl IntoIterator<Item = &'a CoverageAnchor>,
) -> bool {
    anchors.into_iter().all(|anchor| {
        let needle = exact_tokens(&anchor.value);
        !needle.is_empty() && tokens.windows(needle.len()).any(|window| window == needle)
    })
}

/// Legacy reader for tasks filed before their alerts were typed: bullets
/// under the per-alert ledger, or `None` when the description has no such
/// section. `Some` of an empty list means the heading was present and
/// nothing may satisfy a colocated binding.
// compat-until: 2026-12-28 (d3e01746acf9, ORB-30147)
fn per_alert_ledger_bullets(description: &str) -> Option<Vec<&str>> {
    let mut bullets = None;
    for line in description.lines() {
        let trimmed = line.trim();
        if let Some(heading) = trimmed.strip_prefix("## ") {
            if bullets.is_some() {
                break;
            }
            if heading.trim() == PER_ALERT_LEDGER_HEADING {
                bullets = Some(Vec::new());
            }
            continue;
        }
        if let Some(found) = bullets.as_mut()
            && let Some(bullet) = trimmed.strip_prefix("- ")
            && !bullet.is_empty()
        {
            found.push(trimmed);
        }
    }
    bullets
}

fn anchors_match<'a>(
    searchable: &str,
    anchors: impl IntoIterator<Item = &'a CoverageAnchor>,
) -> bool {
    anchors.into_iter().all(|anchor| {
        let needle = canonical_text(&anchor.value);
        searchable.contains(&needle)
    })
}

fn searchable_task_text(task: &Task, comments: &[TaskComment]) -> String {
    canonical_text(&searchable_task_raw_text(task, comments))
}

fn searchable_task_raw_text(task: &Task, comments: &[TaskComment]) -> String {
    let mut text = String::new();
    for value in std::iter::once(task.title.as_str())
        .chain(std::iter::once(task.description.as_str()))
        .chain(task.acceptance_criteria.iter().map(String::as_str))
        .chain(std::iter::once(task.plan.as_str()))
        .chain(task.tags.iter().map(String::as_str))
        .chain(task.context_files.iter().map(String::as_str))
        .chain(task.external_refs.iter().flat_map(|reference| {
            [
                reference.system.as_str(),
                reference.id.as_str(),
                reference.url.as_deref().unwrap_or(""),
            ]
        }))
        .chain(comments.iter().map(|comment| comment.message.as_str()))
    {
        text.push(' ');
        text.push_str(value);
    }
    text
}

/// Lowercase text into a token sequence with a leading and trailing space.
/// Searching canonical anchors in canonical task text therefore preserves
/// token boundaries (`time` cannot match `runtime`) while tolerating normal
/// prose and Markdown punctuation differences.
// Private to this module; exercised through the crate-root runtime tests.
fn canonical_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len().saturating_add(2));
    out.push(' ');
    let mut separated = true;
    for character in value.chars().flat_map(char::to_lowercase) {
        if character.is_alphanumeric() {
            out.push(character);
            separated = false;
        } else if !separated {
            out.push(' ');
            separated = true;
        }
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

fn bounded_evidence(kind: &str, anchors: &[CoverageAnchor]) -> Value {
    let fields = anchors
        .iter()
        .take(MAX_EVIDENCE_FIELDS)
        .map(|anchor| {
            json!({
                "field": anchor.field,
                "value": bounded_redacted(&anchor.value),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "fingerprint": kind,
        "matched_fields": fields,
    })
}

fn bounded_redacted(value: &str) -> String {
    redact_all(value).chars().take(MAX_EVIDENCE_CHARS).collect()
}

fn recently_completed(task: &Task, now: chrono::DateTime<chrono::Utc>) -> bool {
    task.status == TaskStatus::Done && task.updated_at >= now - chrono::Duration::days(30)
}

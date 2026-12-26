use orbit_common::fs::io::hold_step;
use orbit_common::{OrbitError, StorageLayer};
use orbit_types::task::{Task, TaskEnvelopeV2};
use std::sync::Arc;
use std::time::Duration;

use super::envelope_cache::{self, EnvelopeCache, EnvelopeStamp};
use super::repair_gate::{RepairEvidence, RepairGate, RepairTicket, TaskRepairTicket};
use super::{TaskBundleStoreV2, TaskBundleV2, parallel_chunks};
use crate::contract::{DanglingRelationTarget, EnvelopeStampRecord, sort_task_created_desc_id_asc};
use crate::driver::file::task_bundle::bundle_writer_holds;
use crate::repository::task_index::{
    TaskIndexFilter, TaskIndexProofRow, TaskIndexSnapshot, TaskRegistryStore,
    WorkspaceIndexSnapshot,
};

/// Steps a boundary section's hold report names for index work
/// ([`hold_step`]). The freshness step is the scan's own time — metadata
/// probes, cache lookups and comparisons — less the snapshot reads, envelope
/// reads and stamp write it times separately.
const INDEX_FRESHNESS_STEP: &str = "index freshness";

const INDEX_SNAPSHOT_STEP: &str = "index snapshot";

const ENVELOPE_STAMP_WRITE_STEP: &str = "envelope stamp write";

const INDEX_REPAIR_STEP: &str = "index repair";

const INDEX_WRITER_WAIT_STEP: &str = "index writer wait";

const UNRESOLVED_RELATION_REMEDIATION: &str = concat!(
    "drop each unresolved edge through orbit.task.update relations or ",
    "restore its target task; `orbit doctor` lists them"
);

/// Most freshness scans one read makes before it falls back to a bundle scan:
/// the first, its confirmation, and one more when that finds another task
/// mismatched, since a drain's commits overlap.
const INDEX_FRESHNESS_ATTEMPTS: usize = 3;

/// Longest one scan waits for a writer to publish a mismatching task's index
/// row. A deferred commit apply takes milliseconds, and a scan of the workspace
/// takes seconds.
#[cfg(not(test))]
const IN_FLIGHT_WRITER_WAIT: Duration = Duration::from_secs(2);

/// A test holds the writer on a channel, so the wait must outlast a loaded host.
#[cfg(test)]
const IN_FLIGHT_WRITER_WAIT: Duration = Duration::from_secs(60);

/// Partition size from which a freshness scan stamps envelopes on helper
/// threads. Smaller partitions finish faster than the threads would start.
const PARALLEL_STAMP_MIN_ROWS: usize = 256;

/// Most threads one freshness scan stamps envelopes on. Aggregate reads scan
/// workspaces concurrently, so this stays well below the host's core count.
const MAX_STAMP_THREADS: usize = 4;

/// Maximum number of excluded rows (`unsettled + stale + in_flight`) passed
/// to SQL `NOT IN (...)` by a stale-tolerant scan before falling back to a
/// workspace scan. Stays well under SQLite's variable limit (999) and switches
/// to a single bulk rebuild when most of a workspace is stale.
const MAX_TOLERATED_INDEX_EXCLUSIONS: usize = 256;

/// What an accepted freshness scan leaves the selection to handle.
pub(crate) struct IndexUsable {
    /// The registry snapshot the freshness scan just validated.
    pub(crate) snapshot: Arc<TaskIndexSnapshot>,
    /// Registered tasks whose bundle a concurrent writer holds; a selection
    /// leaves them out.
    pub(crate) unsettled: Vec<String>,
    /// Registered tasks whose index row disagrees with a settled envelope
    /// while no writer holds their bundle. Empty unless the scan tolerates
    /// stale rows.
    pub(crate) stale: Vec<String>,
    /// Registered tasks whose index row disagrees with a volatile envelope
    /// whose writer currently holds the bundle lock. Empty unless the scan
    /// tolerates stale rows.
    pub(crate) in_flight: Vec<String>,
}

/// What one freshness scan found.
enum IndexFreshness {
    /// The index serves; these registered tasks' bundles are in flight.
    Usable {
        snapshot: Arc<TaskIndexSnapshot>,
        unsettled: Vec<String>,
    },
    /// Only from a scan that tolerates stale rows: the index serves except
    /// for `stale` (disagreeing settled rows) and `in_flight` (disagreeing
    /// rows whose writer holds the bundle lock). The caller excludes them
    /// from SQL selection and merges their current envelopes instead.
    UsableExceptStale {
        snapshot: Arc<TaskIndexSnapshot>,
        unsettled: Vec<String>,
        stale: Vec<String>,
        in_flight: Vec<String>,
    },
    /// Too many rows would be excluded from SQL selection; fall back to a scan.
    TooManyExclusions,
    /// The index holds a different set of tasks from the registry.
    Incomplete,
    /// This task's index row disagrees with its envelope.
    Mismatch(String),
}

/// An admitted whole-workspace index repair paired with the pre-scan SQLite
/// snapshot of the workspace's index, tag and relation rows.
struct AdmittedIndexRepair {
    ticket: RepairTicket,
    before: WorkspaceIndexSnapshot,
}

/// Index validation, repair, and filtered task selection over a partition's
/// registry and bundle store.
pub(crate) struct TaskIndexSelector<'a> {
    registry: &'a TaskRegistryStore,
    bundle_store: &'a TaskBundleStoreV2,
    workspace_id: &'a str,
    envelope_cache: &'a EnvelopeCache,
}

impl TaskIndexSelector<'_> {
    /// Select tasks matching `filter` for admission, reporting whether the
    /// generated index served the query.
    pub(crate) fn select_for_admission(
        registry: &TaskRegistryStore,
        bundle_store: &TaskBundleStoreV2,
        workspace_id: &str,
        filter: TaskIndexFilter,
    ) -> Result<(Vec<Task>, bool), OrbitError> {
        let envelope_cache = EnvelopeCache::default();
        let selector =
            TaskIndexSelector::new(registry, bundle_store, workspace_id, &envelope_cache);
        match selector.indexed_tasks(&filter)? {
            Some(tasks) => Ok((tasks, true)),
            None => Ok((selector.tasks_for_index_filter(filter)?, false)),
        }
    }
}

impl<'a> TaskIndexSelector<'a> {
    pub(crate) fn new(
        registry: &'a TaskRegistryStore,
        bundle_store: &'a TaskBundleStoreV2,
        workspace_id: &'a str,
        envelope_cache: &'a EnvelopeCache,
    ) -> Self {
        Self {
            registry,
            bundle_store,
            workspace_id,
            envelope_cache,
        }
    }

    pub(crate) fn validate_index_tolerating_stale(
        &self,
    ) -> Result<Option<IndexUsable>, OrbitError> {
        self.validate_index_scan(true, true)
    }

    pub(crate) fn read_and_repair_stale_task_envelope(
        &self,
        task_id: &str,
    ) -> Result<Option<TaskEnvelopeV2>, OrbitError> {
        let Some(ticket) = self.admit_stale_task_repair(task_id)? else {
            return Ok(self
                .bundle_store
                .read_bundle_if_settled(task_id)?
                .map(|bundle| bundle.envelope));
        };
        let Some((envelope, stamp, outcome)) =
            self.bundle_store
                .with_settled_bundle_read_lock(task_id, |bundle| {
                    let envelope = bundle.envelope;
                    let stamp = self
                        .envelope_cache
                        .stamp(&self.bundle_store.envelope_path(task_id)?);
                    let outcome = hold_step(INDEX_REPAIR_STEP, || {
                        self.registry
                            .replace_task_index(self.workspace_id, &envelope)
                    });
                    Ok((envelope, stamp, outcome))
                })?
        else {
            return Ok(None);
        };
        match outcome {
            Ok(()) => ticket.succeeded(),
            Err(error) => self.record_stale_task_repair_failure(ticket, &envelope, stamp, error),
        }
        Ok(Some(envelope))
    }

    pub(crate) fn ensure_task_type_indexed(&self) -> Result<(), OrbitError> {
        if self.validate_index()?.is_some() {
            return Ok(());
        }
        if let Some(ticket) = self.admit_index_repair()?
            && let Ok(bundles) = self.bundle_store.list_bundles()
        {
            self.attempt_index_repair(ticket, &bundles, "missing or stale defect projection");
        }
        Ok(())
    }

    pub(crate) fn ensure_complexity_indexed(&self) -> Result<(), OrbitError> {
        if !self
            .registry
            .workspace_index_has_null_complexity(self.workspace_id)?
        {
            return Ok(());
        }
        if let Some(ticket) = self.admit_index_repair()?
            && let Ok(bundles) = self.bundle_store.list_bundles()
        {
            self.attempt_index_repair(ticket, &bundles, "complexity column unpopulated");
        }
        Ok(())
    }

    pub(crate) fn tasks_for_index_filter(
        &self,
        filter: TaskIndexFilter,
    ) -> Result<Vec<Task>, OrbitError> {
        if let Some(tasks) = self.indexed_tasks(&filter)? {
            return Ok(tasks);
        }
        let mut tasks = self
            .scan_and_repair_index("missing or stale index")?
            .into_iter()
            .map(super::task_from_bundle)
            .collect::<Vec<_>>();
        sort_task_created_desc_id_asc(&mut tasks, |task| &task.created_at, |task| &task.id);
        Ok(tasks)
    }

    pub(crate) fn validate_index(&self) -> Result<Option<Vec<String>>, OrbitError> {
        self.validate_index_with_proofs(true)
    }

    pub(crate) fn validate_index_with_snapshot(&self) -> Result<Option<IndexUsable>, OrbitError> {
        self.validate_index_scan(true, false)
    }

    pub(crate) fn validate_index_with_proofs(
        &self,
        persist_proofs: bool,
    ) -> Result<Option<Vec<String>>, OrbitError> {
        Ok(self
            .validate_index_scan(persist_proofs, false)?
            .map(|usable| usable.unsettled))
    }

    pub(crate) fn observe_index_tolerating_stale(&self) -> Result<Option<IndexUsable>, OrbitError> {
        self.validate_index_scan(false, true)
    }

    pub(crate) fn bundle_writer_holds(&self, task_id: &str) -> bool {
        let Ok(bundle_dir) = self.bundle_store.bundle_path(task_id) else {
            return false;
        };
        bundle_writer_holds(&bundle_dir)
    }

    pub(crate) fn selected_envelope(
        &self,
        task_id: &str,
    ) -> Result<Option<TaskEnvelopeV2>, OrbitError> {
        let _span = orbit_common::tracing::trace_span!(
            target: "orbit.store.task_query",
            "task_envelope_selection",
            task_id,
        )
        .entered();
        if let Some(envelope) = self.envelope_cache.cached(task_id) {
            return Ok(Some(envelope));
        }
        let stamp = self
            .envelope_cache
            .stamp(&self.bundle_store.envelope_path(task_id)?);
        let Some(envelope) = self.bundle_store.read_envelope_if_settled(task_id)? else {
            return Ok(None);
        };
        if let Some(stamp) = stamp {
            self.envelope_cache.remember(task_id, stamp, &envelope);
        }
        Ok(Some(envelope))
    }

    pub(crate) fn scan_and_repair_index(
        &self,
        reason: &str,
    ) -> Result<Vec<TaskBundleV2>, OrbitError> {
        let ticket = self.admit_index_repair()?;
        orbit_common::tracing::debug!(
            target: "orbit.store.task_query",
            workspace_id = %self.workspace_id,
            path = "bundle_scan",
            repair_admitted = ticket.is_some(),
            reason,
            "task index fallback",
        );
        let bundles = self.bundle_store.list_bundles()?;
        if let Some(ticket) = ticket {
            self.attempt_index_repair(ticket, &bundles, reason);
        }
        Ok(bundles)
    }

    fn admit_stale_task_repair(
        &self,
        task_id: &str,
    ) -> Result<Option<TaskRepairTicket>, OrbitError> {
        if self.registry.is_read_only()? {
            return Ok(None);
        }
        let gate = self.repair_gate();
        let stamp = self
            .envelope_cache
            .stamp(&self.bundle_store.envelope_path(task_id)?);
        let mut target_restored = false;
        for target in gate.unresolved_targets_for_task(task_id) {
            if self.registry.find_task_binding(&target)?.is_some() {
                target_restored = true;
                break;
            }
        }
        Ok(gate.admit_task(task_id, stamp, target_restored))
    }

    fn record_stale_task_repair_failure(
        &self,
        ticket: TaskRepairTicket,
        envelope: &TaskEnvelopeV2,
        stamp: Option<EnvelopeStamp>,
        error: OrbitError,
    ) {
        let unresolved = self
            .registry
            .unresolved_relation_targets(self.workspace_id, std::slice::from_ref(envelope))
            .unwrap_or_default();
        let rejected = !matches!(
            error.storage_layer(),
            Some(StorageLayer::Store | StorageLayer::Io)
        );
        let suppressed_reads = ticket.failed(
            stamp,
            rejected,
            unresolved
                .iter()
                .map(|edge| edge.target_task_id.clone())
                .collect(),
        );
        let unresolved = format_unresolved_edges(&unresolved);
        orbit_common::tracing::warn!(
            target: "orbit.store.task_v2",
            task_id = %envelope.id,
            workspace_id = %self.workspace_id,
            %error,
            unresolved,
            suppressed_reads,
            remediation = UNRESOLVED_RELATION_REMEDIATION,
            "partial task index repair failed; continuing with bundle-backed stale row",
        );
    }

    fn indexed_tasks(&self, filter: &TaskIndexFilter) -> Result<Option<Vec<Task>>, OrbitError> {
        if self.validate_index()?.is_none() {
            return Ok(None);
        }
        let ids = self
            .registry
            .indexed_task_ids_filtered(self.workspace_id, filter)?;
        Ok(Some(
            self.bundles_from_ids(ids)?
                .into_iter()
                .map(super::task_from_bundle)
                .collect(),
        ))
    }

    fn validate_index_scan(
        &self,
        persist_proofs: bool,
        tolerate_stale: bool,
    ) -> Result<Option<IndexUsable>, OrbitError> {
        let _span = orbit_common::tracing::trace_span!(
            target: "orbit.store.task_query",
            "task_index_freshness",
            workspace_id = %self.workspace_id,
        )
        .entered();
        hold_step(INDEX_FRESHNESS_STEP, || {
            let mut awaited = None;
            for _ in 0..INDEX_FRESHNESS_ATTEMPTS {
                match self.validate_index_once(persist_proofs, tolerate_stale)? {
                    IndexFreshness::Usable {
                        snapshot,
                        unsettled,
                    } => {
                        orbit_common::tracing::debug!(
                            target: "orbit.store.task_query",
                            workspace_id = %self.workspace_id,
                            path = "index",
                            "task index freshness accepted",
                        );
                        return Ok(Some(IndexUsable {
                            snapshot,
                            unsettled,
                            stale: Vec::new(),
                            in_flight: Vec::new(),
                        }));
                    }
                    IndexFreshness::UsableExceptStale {
                        snapshot,
                        unsettled,
                        stale,
                        in_flight,
                    } => {
                        orbit_common::tracing::debug!(
                            target: "orbit.store.task_query",
                            workspace_id = %self.workspace_id,
                            path = "index",
                            stale_rows = stale.len(),
                            in_flight_rows = in_flight.len(),
                            "task index freshness accepted apart from stale rows",
                        );
                        return Ok(Some(IndexUsable {
                            snapshot,
                            unsettled,
                            stale,
                            in_flight,
                        }));
                    }
                    IndexFreshness::TooManyExclusions => return Ok(None),
                    IndexFreshness::Incomplete => {}
                    IndexFreshness::Mismatch(task_id) => {
                        if awaited.as_ref() == Some(&task_id) {
                            return Ok(None);
                        }
                        if persist_proofs {
                            self.await_in_flight_bundle_writer(&task_id);
                        }
                        awaited = Some(task_id);
                    }
                }
            }
            Ok(None)
        })
    }

    fn await_in_flight_bundle_writer(&self, task_id: &str) {
        orbit_common::tracing::debug!(
            target: "orbit.store.task_query",
            workspace_id = %self.workspace_id,
            task_id,
            "task index freshness waiting for a bundle writer",
        );
        if let Err(error) = hold_step(INDEX_WRITER_WAIT_STEP, || {
            self.bundle_store
                .await_bundle_writer(task_id, IN_FLIGHT_WRITER_WAIT)
        }) {
            orbit_common::tracing::debug!(
                target: "orbit.store.task_query",
                workspace_id = %self.workspace_id,
                task_id,
                %error,
                "task index freshness did not wait out a bundle writer",
            );
        }
    }

    fn validate_index_once(
        &self,
        persist_proofs: bool,
        tolerate_stale: bool,
    ) -> Result<IndexFreshness, OrbitError> {
        let snapshot = hold_step(INDEX_SNAPSHOT_STEP, || {
            self.registry.task_index_snapshot(self.workspace_id)
        })?;
        let registered = &snapshot.registered;
        orbit_common::tracing::debug!(
            target: "orbit.store.task_query",
            workspace_id = %self.workspace_id,
            indexed_tasks = snapshot.indexed_count,
            "task index snapshot loaded",
        );
        let Some(rows) = &snapshot.rows else {
            return Ok(IndexFreshness::Incomplete);
        };
        self.envelope_cache.retain_registered(registered);

        let mut unsettled = Vec::new();
        let mut stale = Vec::new();
        let mut in_flight = Vec::new();
        let mut proofs = Vec::new();
        let stamps = self.stamp_index_rows(rows);
        for (row, stamp) in rows.iter().zip(stamps) {
            match self.settled_envelope_matches(row, stamp, &mut proofs)? {
                Some(true) => {}
                Some(false) if tolerate_stale && self.bundle_writer_holds(&row.task_id) => {
                    orbit_common::tracing::debug!(
                        target: "orbit.store.task_query",
                        workspace_id = %self.workspace_id,
                        task_id = %row.task_id,
                        "task index freshness kept an in-flight commit envelope",
                    );
                    in_flight.push(row.task_id.clone());
                }
                Some(false) if tolerate_stale => stale.push(row.task_id.clone()),
                Some(false) => return Ok(IndexFreshness::Mismatch(row.task_id.clone())),
                None => unsettled.push(row.task_id.clone()),
            }
            if unsettled.len() + stale.len() + in_flight.len() > MAX_TOLERATED_INDEX_EXCLUSIONS {
                return Ok(IndexFreshness::TooManyExclusions);
            }
        }
        if persist_proofs && !self.registry.is_read_only()? {
            let recorded = hold_step(ENVELOPE_STAMP_WRITE_STEP, || {
                self.registry
                    .record_envelope_stamps(self.workspace_id, &proofs)
            });
            match recorded {
                Ok(true) => {}
                Ok(false) => orbit_common::tracing::debug!(
                    target: "orbit.store.task_bundle_v2",
                    workspace_id = %self.workspace_id,
                    "registry writer busy; skipped recording envelope stamps, so the next cold scan parses those envelopes",
                ),
                Err(error) => orbit_common::tracing::debug!(
                    target: "orbit.store.task_bundle_v2",
                    workspace_id = %self.workspace_id,
                    %error,
                    "could not record envelope stamps; the next cold scan parses those envelopes",
                ),
            }
        }
        if stale.is_empty() && in_flight.is_empty() {
            Ok(IndexFreshness::Usable {
                snapshot,
                unsettled,
            })
        } else {
            Ok(IndexFreshness::UsableExceptStale {
                snapshot,
                unsettled,
                stale,
                in_flight,
            })
        }
    }

    fn stamp_index_rows(&self, rows: &[Arc<TaskIndexProofRow>]) -> Vec<Option<EnvelopeStamp>> {
        let stamp_rows = |rows: &[Arc<TaskIndexProofRow>]| {
            rows.iter()
                .map(|row| {
                    let path = self.bundle_store.envelope_path(&row.task_id).ok()?;
                    self.envelope_cache.stamp(&path)
                })
                .collect::<Vec<_>>()
        };
        parallel_chunks(
            rows,
            PARALLEL_STAMP_MIN_ROWS,
            MAX_STAMP_THREADS,
            stamp_rows,
            |chunk| vec![None; chunk.len()],
        )
        .into_iter()
        .flatten()
        .collect()
    }

    fn settled_envelope_matches(
        &self,
        row: &Arc<TaskIndexProofRow>,
        stamp: Option<EnvelopeStamp>,
        proofs: &mut Vec<EnvelopeStampRecord>,
    ) -> Result<Option<bool>, OrbitError> {
        let task_id = &row.task_id;
        if stamp.is_none() {
            self.bundle_store.envelope_path(task_id)?;
        }
        if let Some(stamp) = &stamp {
            if let Some((matches, pending)) =
                self.envelope_cache.cached_index_match(task_id, stamp, row)
            {
                proofs.extend(pending);
                return Ok(Some(matches));
            }
            if let (Some(persisted), Some(recorded)) = (stamp.persisted(), &row.recorded)
                && recorded.stamp == persisted
                && recorded.fingerprint == row.fingerprint
            {
                self.envelope_cache.forget(task_id);
                return Ok(Some(true));
            }
        }

        let Some(envelope) = self.bundle_store.read_envelope_if_settled(task_id)? else {
            self.envelope_cache.forget(task_id);
            return Ok(None);
        };
        if let Some(stamp) = stamp {
            self.envelope_cache.remember(task_id, stamp, &envelope);
        }
        let matches = row.indexed.matches(&envelope);
        if matches && let Some(stamp) = &stamp {
            proofs.extend(envelope_cache::pending_envelope_proof(stamp, row));
        }
        Ok(Some(matches))
    }

    fn admit_index_repair(&self) -> Result<Option<AdmittedIndexRepair>, OrbitError> {
        if self.registry.is_read_only()? {
            return Ok(None);
        }
        let gate = self.repair_gate();
        let mut evidence = RepairEvidence::default();
        for binding in self.registry.tasks_for_workspace(self.workspace_id)? {
            let stamp = self
                .envelope_cache
                .stamp(&self.bundle_store.envelope_path(&binding.task_id)?);
            evidence.envelopes.insert(binding.task_id, stamp);
        }
        let mut target_restored = false;
        for target in gate.unresolved_targets() {
            if self.registry.find_task_binding(&target)?.is_some() {
                target_restored = true;
                break;
            }
        }
        let Some(ticket) = gate.admit(evidence, target_restored) else {
            return Ok(None);
        };
        let before = self.registry.workspace_index_snapshot(self.workspace_id)?;
        Ok(Some(AdmittedIndexRepair { ticket, before }))
    }

    fn attempt_index_repair(
        &self,
        admitted: AdmittedIndexRepair,
        bundles: &[TaskBundleV2],
        reason: &str,
    ) {
        let envelopes = bundles
            .iter()
            .map(|bundle| bundle.envelope.clone())
            .collect::<Vec<_>>();
        let Err(error) = hold_step(INDEX_REPAIR_STEP, || {
            self.registry.replace_workspace_task_indexes_if_unchanged(
                self.workspace_id,
                &envelopes,
                &admitted.before,
            )
        }) else {
            admitted.ticket.succeeded();
            return;
        };
        let unresolved = self
            .registry
            .unresolved_relation_targets(self.workspace_id, &envelopes)
            .unwrap_or_default();
        let rejected = !matches!(
            error.storage_layer(),
            Some(StorageLayer::Store | StorageLayer::Io)
        );
        let suppressed_reads = admitted.ticket.failed(
            rejected,
            unresolved
                .iter()
                .map(|edge| edge.target_task_id.clone())
                .collect(),
        );
        let unresolved = format_unresolved_edges(&unresolved);
        orbit_common::tracing::warn!(
            target: "orbit.store.task_v2",
            workspace_id = %self.workspace_id,
            reason,
            %error,
            unresolved,
            suppressed_reads,
            remediation = UNRESOLVED_RELATION_REMEDIATION,
            "generated task index repair failed; reads serve from a bundle scan and retry once a bundle or target changes",
        );
    }

    fn repair_gate(&self) -> RepairGate {
        RepairGate::new(self.registry.workspaces_dir(), self.workspace_id)
    }

    fn bundles_from_ids(&self, ids: Vec<String>) -> Result<Vec<TaskBundleV2>, OrbitError> {
        let mut bundles = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(bundle) = self.bundle_store.read_bundle_if_settled(&id)? else {
                continue;
            };
            bundles.push(bundle);
        }
        Ok(bundles)
    }
}

fn format_unresolved_edges(unresolved: &[DanglingRelationTarget]) -> String {
    unresolved
        .iter()
        .map(|edge| {
            format!(
                "{} {} -> {}{}",
                edge.source_task_id,
                edge.relation_type,
                edge.target_task_id,
                if edge.indexed {
                    ""
                } else {
                    " (missing from generated index)"
                }
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

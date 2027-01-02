use std::collections::BTreeSet;

use super::*;
#[cfg(feature = "test-support")]
use crate::boundary::task_write_hold_hook;
use crate::contract::{TaskCompletionByComplexity, TaskDefectFiling, TaskTerminalTransition};
#[cfg(doc)]
use crate::repository::task_bundle::RepairGate;
use crate::repository::task_bundle::{IndexScope, IndexUsable, TaskIndexSelector};

impl TaskV2Store {
    /// The task an envelope describes, without its body documents: `description`,
    /// `plan`, `execution_summary` and `acceptance_criteria` are empty. Selection
    /// uses it to evaluate metadata-only predicates before paying for a bundle.
    pub(super) fn metadata_task(envelope: &TaskEnvelopeV2) -> Task {
        Task::from_envelope_parts(
            envelope.clone(),
            String::new(),
            Vec::new(),
            String::new(),
            String::new(),
        )
    }

    /// Run `op` under this task's shared bundle lock.
    ///
    /// The lock target belongs to the bundle store, which hands the same file
    /// to the exclusive lock its writes take, so a write and a concurrent read
    /// cannot disagree about what coordinates them. Concurrent readers of one
    /// task are admitted together.
    pub fn with_task_read_lock<T, F>(&self, id: &str, op: F) -> Result<T, OrbitError>
    where
        F: FnOnce() -> Result<T, OrbitError>,
    {
        // Same lock order as writers, without requesting mutation authority.
        self.in_boundary(|| self.bundle_store.with_bundle_read_lock(id, op))
    }

    pub(crate) fn with_task_lock<T, F>(&self, id: &str, op: F) -> Result<T, OrbitError>
    where
        F: FnOnce() -> Result<T, OrbitError>,
    {
        // Boundary first, bundle lock second, on every path. An admission
        // section holds the boundary exclusively and then takes bundle locks
        // inside it, so a caller that acquired them the other way round could
        // deadlock against it (ORB-12528).
        self.in_boundary(|| {
            #[cfg(feature = "test-support")]
            task_write_hold_hook::after_boundary_acquired();
            self.coordination.refuse_unscoped_claim_write(id)?;
            self.bundle_store.with_bundle_write_lock(id, || {
                self.recover_pending_repair_journal(id)?;
                op()
            })
        })
    }

    /// [`Self::with_task_lock`] for an operator's comment write admitted under
    /// an execution claim [ORB-16723]. The lock itself does not refuse a
    /// protecting claim; `op` learns whether one protects the task. Every write
    /// inside still takes [`Self::with_task_lock`] or classifies itself as
    /// `update_task_history` does, so nothing outside the admitted shapes lands
    /// under the claim.
    pub(crate) fn with_task_comment_lock<T, F>(&self, id: &str, op: F) -> Result<T, OrbitError>
    where
        F: FnOnce(bool) -> Result<T, OrbitError>,
    {
        // Same boundary-then-bundle order as `with_task_lock` (ORB-12528).
        self.in_boundary(|| {
            let claimed = self.coordination.protecting_claim_for_task(id)?.is_some();
            self.bundle_store.with_bundle_write_lock(id, || {
                self.recover_pending_repair_journal(id)?;
                op(claimed)
            })
        })
    }

    /// [`Self::with_task_comment_lock`] narrowed to a `handed_off` claim for
    /// an operator's post-deploy measurement record [ORB-40870]. Any
    /// protecting claim in another phase is refused with the ordinary claim
    /// fence before acquiring the bundle write lock.
    pub(crate) fn with_task_handed_off_comment_lock<T, F>(
        &self,
        id: &str,
        op: F,
    ) -> Result<T, OrbitError>
    where
        F: FnOnce(bool) -> Result<T, OrbitError>,
    {
        // Same boundary-then-bundle order as `with_task_lock` (ORB-12528).
        self.in_boundary(|| {
            let claimed = self.coordination.protecting_handed_off_claim_for_task(id)?;
            self.bundle_store.with_bundle_write_lock(id, || {
                self.recover_pending_repair_journal(id)?;
                op(claimed)
            })
        })
    }

    pub fn task_change_stamps(
        &self,
    ) -> Result<Arc<Vec<crate::contract::TaskChangeStamp>>, OrbitError> {
        self.registry.task_change_stamps(&self.workspace_id)
    }

    /// Enumerate the authoritative registrations, retaining listing order
    /// from the index only when it covers every registration. Bundle scans
    /// supply their own freshness and validation, so no envelope probe is
    /// needed here. When the index is incomplete, fall back to the registry's
    /// binding list in `task_id` order so callers can isolate damaged bundles
    /// without a fail-fast workspace bundle scan.
    pub(crate) fn registered_task_bundle_ids_bare(&self) -> Result<Vec<String>, OrbitError> {
        self.ensure_recovered()?;
        let snapshot = self.registry.task_index_snapshot(&self.workspace_id)?;
        let Some(rows) = &snapshot.rows else {
            return Ok(snapshot
                .registered
                .iter()
                .map(|binding| binding.task_id.clone())
                .collect());
        };
        let mut ordered = rows.iter().collect::<Vec<_>>();
        ordered.sort_by(|a, b| {
            b.indexed
                .created_at
                .cmp(&a.indexed.created_at)
                .then(a.task_id.cmp(&b.task_id))
        });
        Ok(ordered.into_iter().map(|row| row.task_id.clone()).collect())
    }

    pub(crate) fn task_status_index_bare(
        &self,
    ) -> Result<std::collections::BTreeMap<String, TaskStatus>, OrbitError> {
        self.registry.global_task_status_index()
    }

    pub(crate) fn task_status_index_for_bare(
        &self,
        workspace_id: &str,
        targets: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, TaskStatus>, OrbitError> {
        self.registry.task_status_index_for(workspace_id, targets)
    }

    pub(crate) fn task_ids_with_tag_bare(
        &self,
        tag: &str,
        task_ids: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>, OrbitError> {
        self.registry.task_ids_with_tag(tag, task_ids)
    }

    pub(crate) fn task_completion_by_complexity_bare(
        &self,
    ) -> Result<Vec<TaskCompletionByComplexity>, OrbitError> {
        self.index_selector().ensure_complexity_indexed()?;
        self.registry.completion_by_complexity(&self.workspace_id)
    }

    pub(crate) fn task_complexity_by_id_bare(
        &self,
    ) -> Result<BTreeMap<String, String>, OrbitError> {
        self.index_selector().ensure_complexity_indexed()?;
        self.registry.complexity_by_task_id(&self.workspace_id)
    }

    pub(crate) fn task_terminal_transitions_bare(
        &self,
        since: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<Vec<TaskTerminalTransition>, OrbitError> {
        self.index_selector().ensure_complexity_indexed()?;
        self.registry
            .terminal_transitions(&self.workspace_id, since)
    }

    pub(crate) fn task_defect_filings_bare(
        &self,
        since: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<Vec<TaskDefectFiling>, OrbitError> {
        self.index_selector().ensure_task_type_indexed()?;
        self.registry.defect_filings(&self.workspace_id, since)
    }

    /// The coordinated freshness scan for a listing that merges in-flight or
    /// stale rows from their bundles instead of waiting out a writer or
    /// scanning the whole workspace. Persists envelope proofs when writable.
    pub(super) fn validate_index_tolerating_stale(
        &self,
        scope: IndexScope,
    ) -> Result<Option<IndexUsable>, OrbitError> {
        self.index_selector().validate_index_tolerating_stale(scope)
    }

    /// Read one stale task from its settled bundle and best-effort repair its
    /// SQLite index row while holding that task's shared bundle lock.
    ///
    /// Holding the shared bundle lock across both the bundle read and the
    /// index update prevents a concurrent `with_task_lock(task_id)` writer from
    /// committing a newer envelope to disk and SQLite in between, and
    /// updating one task per transaction isolates unrepairable rows under
    /// [`RepairGate`] so healthy stale siblings still repair.
    pub(super) fn read_and_repair_stale_task_envelope(
        &self,
        task_id: &str,
    ) -> Result<Option<TaskEnvelopeV2>, OrbitError> {
        self.index_selector()
            .read_and_repair_stale_task_envelope(task_id)
    }

    /// The tasks an index query selects, in index order — or, when the index
    /// cannot serve, every settled task from the bundle scan, newest first.
    /// Callers re-apply their predicates, so either answer is correct.
    pub(crate) fn tasks_for_index_filter(
        &self,
        filter: TaskIndexFilter,
    ) -> Result<Vec<Task>, OrbitError> {
        self.index_selector().tasks_for_index_filter(filter)
    }

    /// The freshness scan: compare every registered task's index row with its
    /// envelope on disk.
    ///
    /// `Some(unsettled)` means the index is usable; `unsettled` names the
    /// registered tasks whose bundle a concurrent writer holds, which a
    /// selection must leave out. `None` means a row is missing or disagrees
    /// with its envelope — on `updated_at` or on a listing or defect projection
    /// field — and the caller must rebuild or scan bundles instead.
    ///
    /// Each registered task costs one metadata probe. Its envelope is parsed
    /// again only when neither the in-process [`EnvelopeCache`] nor a stamp
    /// recorded in the registry proves the file is one already compared with
    /// this index row (see the cache's freshness policy); writable scans record
    /// each new proof for later scans in any process. Reuse never replaces the index
    /// comparison — a reused envelope that disagrees with its index row still
    /// sends the caller to a rebuild.
    pub(super) fn validate_index(&self) -> Result<Option<Vec<String>>, OrbitError> {
        self.index_selector().validate_index()
    }

    pub(super) fn validate_index_with_snapshot(&self) -> Result<Option<IndexUsable>, OrbitError> {
        self.index_selector().validate_index_with_snapshot()
    }

    pub(super) fn validate_index_with_proofs(
        &self,
        persist_proofs: bool,
    ) -> Result<Option<Vec<String>>, OrbitError> {
        self.index_selector()
            .validate_index_with_proofs(persist_proofs)
    }

    /// The observational freshness scan for a reader that can merge stale
    /// rows itself: a row whose envelope disagrees with the index while no
    /// writer holds its bundle is reported in [`IndexUsable::stale`] instead
    /// of rejecting the whole index. The caller must read each stale task
    /// from its bundle rather than trust its index row. Without this, one
    /// such row sends every observational read to a workspace-wide bundle
    /// scan — seconds on a large partition — until an operational read
    /// repairs the index; observational reads never repair it.
    pub(super) fn observe_index_tolerating_stale(
        &self,
        scope: IndexScope,
    ) -> Result<Option<IndexUsable>, OrbitError> {
        self.index_selector().observe_index_tolerating_stale(scope)
    }

    /// The envelope of a task the freshness scan just accepted: the parse it
    /// reused or made, or — for a task accepted on a recorded stamp — a read
    /// now. `None` when a concurrent writer holds the bundle.
    pub(super) fn selected_envelope(
        &self,
        task_id: &str,
    ) -> Result<Option<TaskEnvelopeV2>, OrbitError> {
        self.index_selector().selected_envelope(task_id)
    }

    /// Read every settled bundle for a read the index cannot serve, and
    /// rebuild the index from them when the registry is writable and the
    /// [`RepairGate`] admits it. Read-only registries never consult the gate.
    ///
    /// The scan is strict: a task-field error in any bundle fails the read
    /// rather than hiding behind a degraded index. Only the rebuild is
    /// best effort, since every caller reaches it from a read. Listing uses
    /// the lightweight bundle read (task fields only); explicit
    /// `reindex_workspace` still hashes artifact payloads.
    pub(super) fn scan_and_repair_index(
        &self,
        reason: &str,
    ) -> Result<Vec<TaskBundleV2>, OrbitError> {
        self.index_selector().scan_and_repair_index(reason)
    }

    pub(super) fn publish_task_index(
        &self,
        envelope: &TaskEnvelopeV2,
        operation: &str,
    ) -> Result<(), OrbitError> {
        if let Err(err) = self
            .registry
            .replace_task_index(&self.workspace_id, envelope)
        {
            orbit_common::tracing::warn!(
                target: "orbit.store.task_v2",
                task_id = %envelope.id,
                workspace_id = %self.workspace_id,
                operation,
                error = %err,
                "task bundle was updated but generated task index update failed",
            );
        }
        Ok(())
    }

    pub(super) fn read_existing_bundle(&self, id: &str) -> Result<TaskBundleV2, OrbitError> {
        self.bundle_store.read_bundle(id).map_err(|err| match err {
            OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            } => OrbitError::not_found(NotFoundKind::Task, id.to_string()),
            other => other,
        })
    }

    pub(super) fn bundle_writer_holds(&self, task_id: &str) -> bool {
        self.index_selector().bundle_writer_holds(task_id)
    }

    fn index_selector(&self) -> TaskIndexSelector<'_> {
        TaskIndexSelector::new(
            &self.registry,
            &self.bundle_store,
            &self.workspace_id,
            &self.envelope_cache,
        )
    }
}

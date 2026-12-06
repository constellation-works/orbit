//! Record access for callers already inside the appropriate section. These
//! operations preserve the caller's snapshot and recovery policy.

use orbit_common::OrbitError;
use orbit_common::fs::lock_mode::FootprintLockModes;
use orbit_types::task::{ArtifactManifestV2, Task, TaskCommentRowV2, TaskEnvelopeV2, TaskRelation};
use std::collections::BTreeSet;
use std::path::PathBuf;

use super::TaskCommitBoundary;
use crate::Snapshot;
use crate::contract::{
    ActiveTaskReservation, ExecutorCensusEntry, TaskBundleBinding, TaskCoordinationRow,
    TaskIndexFilter, WorkspaceCheckoutBinding,
};
use crate::repository::task_bundle::{
    TaskBundleStoreV2, TaskBundleV2, TaskDocumentV2, TaskIndexSelector,
};
use crate::repository::task_reservation::notices::LeaseOverlapNotice;

impl TaskCommitBoundary {
    pub(crate) fn for_partition(&self, workspace_id: &str) -> Result<Self, OrbitError> {
        let boundary = Self {
            checks: self.checks,
            store: self.store.clone(),
            registry: self.registry.clone(),
            bundle_store: TaskBundleStoreV2::new(self.registry.clone(), workspace_id.to_owned()),
            workspace_id: workspace_id.to_owned(),
            partition_dir: self.registry.workspace_partition_dir(workspace_id)?,
            lock_options: self.lock_options,
        };
        boundary.verify_journal_binding()?;
        Ok(boundary)
    }

    pub(crate) fn partition_envelope_if_settled(
        &self,
        partition: &str,
        task_id: &str,
    ) -> Result<Option<TaskEnvelopeV2>, OrbitError> {
        TaskBundleStoreV2::new(self.registry.clone(), partition.to_owned())
            .read_envelope_if_settled(task_id)
    }

    pub(crate) fn select_for_admission(
        &self,
        filter: TaskIndexFilter,
    ) -> Result<(Vec<Task>, bool), OrbitError> {
        TaskIndexSelector::select_for_admission(
            &self.registry,
            &self.bundle_store,
            &self.workspace_id,
            filter,
        )
    }

    pub(crate) fn task_coordination_row(
        &self,
        kind: &str,
        row_id: &str,
    ) -> Result<Option<TaskCoordinationRow>, OrbitError> {
        self.store
            .task_coordination_row(&self.workspace_id, kind, row_id)
    }

    pub(crate) fn task_coordination_rows(
        &self,
        workspace_id: &str,
        kind: &str,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        self.store.task_coordination_rows(workspace_id, kind)
    }

    pub(crate) fn task_coordination_rows_with_related_payload(
        &self,
        kind: &str,
        related_kind: &str,
    ) -> Result<Vec<(TaskCoordinationRow, Option<String>)>, OrbitError> {
        self.store.task_coordination_rows_with_related_payload(
            &self.workspace_id,
            kind,
            related_kind,
        )
    }

    pub(crate) fn task_coordination_rows_with_prefix(
        &self,
        kind: &str,
        prefix: &str,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        self.store
            .task_coordination_rows_with_prefix(&self.workspace_id, kind, prefix)
    }

    pub(crate) fn execution_claim_rows_for_task(
        &self,
        task_id: &str,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        self.store
            .execution_claim_rows_for_task(&self.workspace_id, task_id)
    }

    pub(crate) fn execution_claim_rows_protecting_footprint(
        &self,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        self.store
            .execution_claim_rows_protecting_footprint(&self.workspace_id)
    }

    pub(crate) fn host_execution_claim_rows_protecting_footprint(
        &self,
    ) -> Result<Vec<(String, TaskCoordinationRow)>, OrbitError> {
        self.store.host_execution_claim_rows_protecting_footprint()
    }

    pub(crate) fn insert_task_coordination_row(
        &self,
        row: &TaskCoordinationRow,
        census: Option<&ExecutorCensusEntry>,
    ) -> Result<(), OrbitError> {
        self.store
            .insert_task_coordination_row(&self.workspace_id, row, census)
    }

    pub(crate) fn replace_task_coordination_payload(
        &self,
        old: &TaskCoordinationRow,
        payload: &str,
    ) -> Result<bool, OrbitError> {
        self.store
            .replace_task_coordination_payload(&self.workspace_id, old, payload)
    }

    pub(crate) fn upsert_sql_task_coordination_rows(
        &self,
        rows: &[TaskCoordinationRow],
    ) -> Result<(), OrbitError> {
        self.store
            .upsert_sql_task_coordination_rows(&self.workspace_id, rows)
    }

    pub(crate) fn claim_ids_with_receipts_before(
        &self,
        receipt_kind: &str,
        created_before: &str,
    ) -> Result<Vec<String>, OrbitError> {
        self.store
            .claim_ids_with_receipts_before(&self.workspace_id, receipt_kind, created_before)
    }

    pub(crate) fn delete_claim_mutation_receipts(
        &self,
        receipt_kind: &str,
        sidecar_kind: &str,
        claim_ids: &[String],
        created_before: &str,
    ) -> Result<usize, OrbitError> {
        self.store.delete_claim_mutation_receipts(
            &self.workspace_id,
            receipt_kind,
            sidecar_kind,
            claim_ids,
            created_before,
        )
    }

    pub(crate) fn stored_lifecycle_rows_for_claim_task(
        &self,
        task_id: &str,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        self.store
            .lifecycle_rows_for_claim_task(&self.workspace_id, task_id)
    }

    pub(crate) fn executor_census_rows(&self) -> Result<Vec<ExecutorCensusEntry>, OrbitError> {
        self.store.executor_census_rows(&self.workspace_id)
    }

    pub(crate) fn upsert_executor_census(
        &self,
        entry: &ExecutorCensusEntry,
    ) -> Result<(), OrbitError> {
        self.store.upsert_executor_census(&self.workspace_id, entry)
    }

    pub(crate) fn record_lease_overlaps(
        &self,
        event: &LeaseOverlapNotice<'_>,
    ) -> Result<(), OrbitError> {
        self.store.record_lease_overlaps(event)
    }

    pub(crate) fn inspect_active_task_reservations(
        &self,
        workspace_orbit_dir: &str,
    ) -> Result<Vec<ActiveTaskReservation>, OrbitError> {
        self.store
            .inspect_active_task_reservations(workspace_orbit_dir, Some(&self.workspace_id))
    }

    pub(crate) fn footprint_lock_modes(&self) -> &FootprintLockModes {
        self.store.footprint_lock_modes()
    }

    pub(crate) fn snapshot(&self) -> Result<Snapshot<'_>, OrbitError> {
        self.store.read()
    }

    pub(crate) fn find_workspace_checkout(
        &self,
    ) -> Result<Option<WorkspaceCheckoutBinding>, OrbitError> {
        self.registry.find_workspace_checkout(&self.workspace_id)
    }

    pub(crate) fn partition_ids(&self) -> Result<BTreeSet<String>, OrbitError> {
        self.registry.partition_ids()
    }

    pub(crate) fn find_task_binding(
        &self,
        task_id: &str,
    ) -> Result<Option<TaskBundleBinding>, OrbitError> {
        self.registry.find_task_binding(task_id)
    }

    pub(crate) fn indexed_task_ids_filtered(
        &self,
        partition_id: &str,
        filter: &TaskIndexFilter,
    ) -> Result<Vec<String>, OrbitError> {
        self.registry
            .indexed_task_ids_filtered(partition_id, filter)
    }

    pub(crate) fn validate_task_relations(
        &self,
        source_task_id: &str,
        relations: &[TaskRelation],
    ) -> Result<(), OrbitError> {
        self.registry
            .validate_task_relations(&self.workspace_id, source_task_id, relations)
    }

    pub(crate) fn read_bundle(&self, task_id: &str) -> Result<TaskBundleV2, OrbitError> {
        self.bundle_store.read_bundle(task_id)
    }

    pub(crate) fn read_bundle_if_settled(
        &self,
        task_id: &str,
    ) -> Result<Option<TaskBundleV2>, OrbitError> {
        self.bundle_store.read_bundle_if_settled(task_id)
    }

    pub(crate) fn read_bundle_lightweight(
        &self,
        task_id: &str,
    ) -> Result<TaskBundleV2, OrbitError> {
        self.bundle_store.read_bundle_lightweight(task_id)
    }

    pub(crate) fn list_bundles(&self) -> Result<Vec<TaskBundleV2>, OrbitError> {
        self.bundle_store.list_bundles()
    }

    pub(crate) fn read_envelope_if_settled(
        &self,
        task_id: &str,
    ) -> Result<Option<TaskEnvelopeV2>, OrbitError> {
        self.bundle_store.read_envelope_if_settled(task_id)
    }

    pub(crate) fn bundle_path(&self, task_id: &str) -> Result<PathBuf, OrbitError> {
        self.bundle_store.bundle_path(task_id)
    }

    pub(crate) fn rewrite_document(
        &self,
        task_id: &str,
        document: TaskDocumentV2,
        content: &str,
    ) -> Result<(), OrbitError> {
        self.bundle_store
            .rewrite_document(task_id, document, content)
    }

    pub(crate) fn append_comments(
        &self,
        task_id: &str,
        comments: &[TaskCommentRowV2],
    ) -> Result<(), OrbitError> {
        self.bundle_store.append_comments(task_id, comments)
    }

    pub(crate) fn rewrite_artifact_manifest(
        &self,
        task_id: &str,
        manifest: &ArtifactManifestV2,
    ) -> Result<(), OrbitError> {
        self.bundle_store
            .rewrite_artifact_manifest(task_id, manifest)
    }
}

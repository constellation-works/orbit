use orbit_common::OrbitError;
use orbit_types::task::{ArtifactManifestFileV2, TaskArtifact};
use std::sync::Arc;

use super::TaskV2Store;
use crate::contract::{
    ArtifactBlobRepairReport, ArtifactBlobRepairRequest, TaskArtifactUpdateParams,
};

/// Artifact records of a workspace's task store.
#[derive(Clone)]
pub struct TaskArtifactRepository {
    pub(crate) store: Arc<TaskV2Store>,
}

impl TaskArtifactRepository {
    /// Artifact manifest for a task, if any.
    pub fn get_task_artifact_manifest(
        &self,
        id: &str,
    ) -> Result<Option<Vec<ArtifactManifestFileV2>>, OrbitError> {
        self.store
            .in_boundary(|| self.store.get_task_artifact_manifest(id))
    }

    pub fn get_task_artifacts(&self, id: &str) -> Result<Option<Vec<TaskArtifact>>, OrbitError> {
        self.store.in_boundary(|| self.store.get_task_artifacts(id))
    }

    /// One artifact payload by path, if present.
    pub fn get_task_artifact(
        &self,
        id: &str,
        path: &str,
    ) -> Result<Option<TaskArtifact>, OrbitError> {
        self.store
            .in_boundary(|| self.store.get_task_artifact(id, path))
    }

    /// One artifact payload from a settled bundle, without coordination or
    /// recovery. Unreadable bundles still produce errors.
    pub fn observe_task_artifact(
        &self,
        id: &str,
        path: &str,
    ) -> Result<Option<TaskArtifact>, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        self.store.observe_task_artifact(id, path)
    }

    /// Read one artifact from a manifest entry the caller already holds.
    pub fn read_manifest_artifact(
        &self,
        id: &str,
        file: &ArtifactManifestFileV2,
    ) -> Result<TaskArtifact, OrbitError> {
        self.store
            .in_boundary(|| self.store.read_manifest_artifact(id, file))
    }

    /// Authenticate one manifest entry without requiring bytes for an
    /// operator-acknowledged lost payload. Containment violations, tampered
    /// files on disk, and unacknowledged missing blobs still fail closed.
    pub fn verify_manifest_artifact(
        &self,
        id: &str,
        file: &ArtifactManifestFileV2,
    ) -> Result<(), OrbitError> {
        self.store
            .in_boundary(|| self.store.verify_manifest_artifact(id, file))
    }

    /// Inspect (dry-run) or repair (`confirm = true`) missing artifact payload
    /// blobs across registered task bundles in this workspace.
    pub fn repair_artifact_blobs(
        &self,
        request: &ArtifactBlobRepairRequest,
    ) -> Result<ArtifactBlobRepairReport, OrbitError> {
        self.store.repair_artifact_blobs(request)
    }

    pub fn upsert_task_artifacts(
        &self,
        id: &str,
        params: TaskArtifactUpdateParams,
    ) -> Result<(), OrbitError> {
        self.store.upsert_task_artifacts(id, &params)
    }
}

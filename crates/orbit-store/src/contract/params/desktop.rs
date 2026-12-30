use orbit_types::task::{
    CrewSource, TaskComment, TaskHistoryEntry, TaskStatus, TaskWriteProvenance,
};

/// Desktop-only allowlisted mutation, committed with a payload-bound request receipt.
#[derive(Debug, Clone)]
pub struct DesktopTaskMutationParams {
    pub actor: String,
    pub request_id: String,
    pub payload_digest: String,
    pub expected_revision: String,
    pub fields: orbit_types::desktop::DesktopTaskFields,
    /// Trusted assignment provenance from application validation.
    pub crew_source: Option<Option<CrewSource>>,
    pub comment: Option<String>,
    pub status: Option<TaskStatus>,
    /// Whether the operator answers a reopening hold with this status change.
    pub answers_reopening: bool,
    /// History committed with the receipt, before it: work the application
    /// must finish after the write even if its first attempt never runs.
    pub append_history: Vec<TaskHistoryEntry>,
    /// Surface and caller provenance stamped onto human-attributed desktop events.
    pub write_provenance: Option<TaskWriteProvenance>,
}

/// One coherent desktop task read under the ordinary shared bundle read lock.
#[derive(Debug, Clone)]
pub struct DesktopTaskRead {
    pub write_disabled_reason: Option<String>,
    pub task: orbit_types::task::Task,
    pub revision: String,
    pub comments: Vec<TaskComment>,
    pub history: Vec<TaskHistoryEntry>,
    pub artifacts: Vec<orbit_types::task::ArtifactManifestFileV2>,
}

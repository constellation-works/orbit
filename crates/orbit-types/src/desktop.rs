//! Guarded desktop task contracts. Caller JSON never supplies actor authority.

use serde::{Deserialize, Serialize};

use crate::task::{Task, TaskComment, TaskHistoryEntry, TaskPriority, TaskStatus};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopTaskRequest {
    pub request_id: String,
    pub operation: DesktopTaskOperation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopTaskOperation {
    Create {
        title: String,
        description: String,
        acceptance_criteria: Vec<String>,
        #[serde(default = "default_priority")]
        priority: TaskPriority,
        crew: Option<String>,
    },
    Edit {
        id: String,
        expected_revision: String,
        #[serde(default)]
        fields: DesktopTaskFields,
    },
    Comment {
        id: String,
        expected_revision: String,
        comment: String,
    },
    Review {
        id: String,
        expected_revision: String,
        verdict: DesktopReviewVerdict,
        #[serde(default)]
        complete: bool,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopTaskFields {
    // Omit absent status to preserve digests of receipts from older clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub acceptance_criteria: Option<Vec<String>>,
    pub priority: Option<TaskPriority>,
    pub crew: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopReviewVerdict {
    pub decision: DesktopReviewDecision,
    pub rationale: String,
    pub criteria: Vec<DesktopCriterionOutcome>,
    pub evidence: Vec<String>,
    pub expected_run_id: Option<String>,
    pub expected_head: Option<String>,
    /// Whether the reviewer reports this as a security review of that head.
    /// Left out when false, so an earlier client's request digest holds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub security_review: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopReviewDecision {
    Accept,
    ChangesRequested,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopCriterionOutcome {
    pub criterion: String,
    pub met: bool,
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopTaskSnapshot {
    pub schema_version: u32,
    pub observed_at: String,
    pub revision: String,
    pub task: Task,
    pub actions: DesktopTaskActions,
    pub comments: Vec<TaskComment>,
    pub history: Vec<TaskHistoryEntry>,
    pub artifacts: Vec<DesktopArtifactMetadata>,
    pub comments_total: usize,
    pub history_total: usize,
    pub artifacts_total: usize,
    pub reviewed_head: Option<String>,
    pub reviewed_head_reason: Option<String>,
    pub truncated_fields: Vec<String>,
    pub content_truncated: bool,
    pub review: Option<serde_json::Value>,
    pub review_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopTaskActions {
    #[serde(default)]
    pub status: Vec<DesktopStatusAction>,
    #[serde(default)]
    pub ship: Option<DesktopAction>,
    #[serde(default)]
    pub view_run: Option<DesktopAction>,
    pub edit: DesktopAction,
    pub comment: DesktopAction,
    pub review: DesktopAction,
    pub complete: DesktopAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopStatusAction {
    pub status: TaskStatus,
    #[serde(flatten)]
    pub action: DesktopAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopAction {
    pub enabled: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopTaskWriteResult {
    pub snapshot: DesktopTaskSnapshot,
    pub replayed: bool,
    /// Advisory notices about a created task. None of them refused the write.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Registered artifact information exposed without its private blob location.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopArtifactMetadata {
    pub path: String,
    pub media_type: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub created_by: String,
    pub created_at: String,
}

fn default_priority() -> TaskPriority {
    TaskPriority::Medium
}

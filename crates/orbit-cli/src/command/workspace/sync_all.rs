//! `orbit workspace sync --all`: converge every workspace registered on this
//! host, one result per workspace.

use std::collections::BTreeMap;
use std::path::PathBuf;

use orbit_common::OrbitError;
use orbit_core::app::workspace::{
    self, ManagedArtifactScope, WorkspaceConvergenceOutcome, WorkspaceConvergenceRecord,
    WorkspaceManagedArtifactSyncReport, WorkspaceSyncMode,
};
use serde::Serialize;
use serde_json::json;

use crate::command::{CommandOut, Payload};
use crate::entry::resolved::Resolved;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum WorkspaceSyncStatus {
    /// Changes were applied.
    Synced,
    /// `--check` found changes a sync would apply.
    Pending,
    AlreadyCurrent,
    /// Left untouched, with the `reason`; never a failure.
    Skipped,
    Failed,
}

impl WorkspaceSyncStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Synced => "synced",
            Self::Pending => "pending",
            Self::AlreadyCurrent => "already current",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Serialize)]
struct WorkspaceSyncRecord {
    workspace: String,
    id: String,
    repo_root: PathBuf,
    status: WorkspaceSyncStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// What was applied (or, with `--check`, is pending), as
    /// `<scope> <kind> <outcome>=<count>`.
    changes: Vec<String>,
    warnings: Vec<String>,
}

impl WorkspaceSyncRecord {
    fn line(&self) -> String {
        let mut line = format!("{}: {}", self.workspace, self.status.label());
        if let Some(detail) = self.reason.as_ref().or(self.error.as_ref()) {
            line.push_str(&format!(" — {detail}"));
        } else if !self.changes.is_empty() {
            line.push_str(&format!(" ({})", self.changes.join(", ")));
        }
        line
    }
}

impl From<WorkspaceConvergenceRecord> for WorkspaceSyncRecord {
    fn from(record: WorkspaceConvergenceRecord) -> Self {
        use WorkspaceConvergenceOutcome::{AlreadyCurrent, Failed, Pending, Skipped, Synced};

        let (status, reason, error, report) = match record.outcome {
            Synced(report) => (WorkspaceSyncStatus::Synced, None, None, Some(report)),
            Pending(report) => (WorkspaceSyncStatus::Pending, None, None, Some(report)),
            AlreadyCurrent(report) => (
                WorkspaceSyncStatus::AlreadyCurrent,
                None,
                None,
                Some(report),
            ),
            Skipped { reason, .. } => (WorkspaceSyncStatus::Skipped, Some(reason), None, None),
            Failed(error) => (
                WorkspaceSyncStatus::Failed,
                None,
                Some(error.to_string()),
                None,
            ),
        };
        let (changes, warnings) = report
            .map(|report| (summarize_changes(&report), report.warnings))
            .unwrap_or_default();
        Self {
            workspace: record.workspace_name,
            id: record.workspace_id,
            repo_root: record.repo_root,
            status,
            reason,
            error,
            changes,
            warnings,
        }
    }
}

/// Sync (or with `check`, inspect) every checkout in this host's workspace
/// registry. One workspace failing never stops the rest: the exit code is `1`
/// when any failed, else `3` for `--check` with pending changes, else `0`.
pub(super) fn execute_sync_all(mode: WorkspaceSyncMode, resolved: &Resolved) -> CommandOut {
    // The host root, never derived from cwd: the command works from any
    // directory, including a home directory that holds the global root.
    let global_root = resolved.generation_root()?;
    let records = workspace::converge_host_workspaces(global_root, mode)
        .map_err(OrbitError::from)?
        .into_iter()
        .map(WorkspaceSyncRecord::from)
        .collect();
    present(mode == WorkspaceSyncMode::Check, records)
}

fn summarize_changes(report: &WorkspaceManagedArtifactSyncReport) -> Vec<String> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for action in report
        .actions
        .iter()
        .filter(|action| action.outcome.requires_write())
    {
        let scope = match action.scope {
            ManagedArtifactScope::HostGlobal => "host-global",
            ManagedArtifactScope::WorkspaceLocal => "workspace-local",
        };
        *counts
            .entry(format!(
                "{scope} {} {}",
                action.kind,
                action.outcome.as_str()
            ))
            .or_default() += 1;
    }
    counts
        .into_iter()
        .map(|(change, count)| format!("{change}={count}"))
        .collect()
}

fn present(check: bool, records: Vec<WorkspaceSyncRecord>) -> CommandOut {
    let count = |status: WorkspaceSyncStatus| {
        records
            .iter()
            .filter(|record| record.status == status)
            .count()
    };
    let failed = count(WorkspaceSyncStatus::Failed);
    let pending = count(WorkspaceSyncStatus::Pending);
    let exit_code = if failed > 0 {
        1
    } else if pending > 0 {
        3
    } else {
        0
    };

    let mut text = String::new();
    if records.is_empty() {
        text.push_str("no workspaces registered on this host\n");
    }
    for record in &records {
        text.push_str(&record.line());
        text.push('\n');
        for warning in &record.warnings {
            text.push_str(&format!("  warning: {warning}\n"));
        }
    }
    let skipped = count(WorkspaceSyncStatus::Skipped);
    if failed > 0 {
        text.push_str(&format!(
            "{failed} of {} workspaces failed; resolve the errors above, then rerun `orbit workspace sync --all`\n",
            records.len()
        ));
    } else if pending > 0 {
        text.push_str(
            "pending managed-artifact changes; run `orbit workspace sync --all` to apply them\n",
        );
    }
    if skipped > 0 {
        text.push_str(&format!("{skipped} skipped; the reasons are above\n"));
    }
    let doc = json!({
        "check": check,
        "workspaces": records,
        "summary": {
            "synced": count(WorkspaceSyncStatus::Synced),
            "pending": pending,
            "already_current": count(WorkspaceSyncStatus::AlreadyCurrent),
            "skipped": skipped,
            "failed": failed,
        },
    });
    Ok(Payload::detail(doc, text).with_exit_code(exit_code).into())
}

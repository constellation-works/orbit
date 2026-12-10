//! The `workspace-convergence` row: registered workspaces on this host whose
//! managed artifacts lag the defaults this binary ships.
//!
//! `orbit workspace sync --all` is the fix; this row is its read-only
//! `--check` form, so a workspace nobody synced after an upgrade is named
//! instead of staying behind unnoticed.

use super::{WorkspaceConvergenceError, WorkspaceConvergenceOutcome, WorkspaceSyncMode};
use crate::app::doctor::{WorkspaceConvergencePort, WorkspaceDoctorResult, WorkspaceDoctorStatus};
use crate::runtime::Base;

const CHECK: &str = "workspace-convergence";

const SYNC_ALL: &str =
    "Run `orbit workspace sync --all` on this host (preview with `--check --all`).";

/// Workspace-backed implementation of the doctor convergence probe.
pub(crate) struct DoctorWorkspaceConvergence<'a>(pub(crate) &'a Base);

impl WorkspaceConvergencePort for DoctorWorkspaceConvergence<'_> {
    fn host_workspace_convergence_row(&self) -> WorkspaceDoctorResult {
        host_workspace_convergence_row(self.0)
    }
}

pub(crate) fn host_workspace_convergence_row(runtime: &Base) -> WorkspaceDoctorResult {
    let records =
        match super::converge_host_workspaces(&runtime.global_root(), WorkspaceSyncMode::Check) {
            Ok(records) => records,
            Err(WorkspaceConvergenceError::Registry(error)) => {
                return row(
                    WorkspaceDoctorStatus::Warning,
                    format!("cannot read the workspace registry: {error}"),
                    Some("Repair the registry, then rerun `orbit doctor`.".to_string()),
                );
            }
            Err(WorkspaceConvergenceError::MissingIdentity) => {
                return row(
                    WorkspaceDoctorStatus::Skipped,
                    "this host has no initialized identity, so workspaces cannot be converged yet"
                        .to_string(),
                    Some("Run `orbit init`.".to_string()),
                );
            }
            Err(WorkspaceConvergenceError::Identity(error)) => {
                return row(
                    WorkspaceDoctorStatus::Warning,
                    format!("cannot read this host's identity: {error}"),
                    Some("Repair the machine identity, then rerun `orbit doctor`.".to_string()),
                );
            }
        };

    let mut inspected = 0;
    let mut pending = Vec::new();
    let mut failures = Vec::new();
    let mut skipped_with_data = false;
    for record in records {
        match record.outcome {
            WorkspaceConvergenceOutcome::Skipped {
                has_data_directory, ..
            } => {
                skipped_with_data |= has_data_directory;
                continue;
            }
            WorkspaceConvergenceOutcome::Pending(_) => pending.push(record.workspace_name),
            WorkspaceConvergenceOutcome::Failed(error) => {
                failures.push(format!("{}: {error}", record.workspace_name));
            }
            WorkspaceConvergenceOutcome::AlreadyCurrent(_)
            | WorkspaceConvergenceOutcome::Synced(_) => {}
        }
        inspected += 1;
    }

    if inspected == 0 {
        let message = if skipped_with_data {
            "no registered workspace checkout on this host can be converged"
        } else {
            "no registered workspace on this host has a data directory to converge"
        };
        return row(WorkspaceDoctorStatus::Skipped, message.to_string(), None);
    }
    if pending.is_empty() && failures.is_empty() {
        return row(
            WorkspaceDoctorStatus::Ok,
            format!(
                "all {inspected} registered workspace(s) on this host match the defaults this binary ships"
            ),
            None,
        );
    }
    let mut message = String::new();
    if !pending.is_empty() {
        message.push_str(&format!(
            "{} of {inspected} registered workspace(s) have pending managed-artifact changes: {}",
            pending.len(),
            pending.join(", ")
        ));
    }
    if !failures.is_empty() {
        if !message.is_empty() {
            message.push_str("; ");
        }
        message.push_str(&format!("cannot inspect {}", failures.join("; ")));
    }
    row(
        WorkspaceDoctorStatus::Warning,
        message,
        Some(SYNC_ALL.to_string()),
    )
}

fn row(
    status: WorkspaceDoctorStatus,
    message: String,
    remediation: Option<String>,
) -> WorkspaceDoctorResult {
    WorkspaceDoctorResult {
        check_name: CHECK.into(),
        status,
        message,
        remediation,
        call: None,
        duration_ms: 0,
    }
}

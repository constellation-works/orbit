//! Required checks on a pinned checkout. Commands capture diagnostics while
//! scratch storage is live. Retention publishes them separately from judgment.

mod adapter;
mod baseline;
mod command;
mod evidence;
mod flaky;
mod host;
mod judgment;
mod log;
mod scope;
mod scratch_target;

use orbit_common::OrbitError;
use std::path::Path;

pub(super) use adapter::HostEvidence;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) use baseline::recorded_base_runs;
pub use baseline::{
    BaseFailureCheck, BaseFailureVerdict, BaseReplay, BaselineHoldStatus, ClaimedKnownRed,
    KnownRedUnconfirmed, ReplayBudget, baseline_hold_status, recorded_baseline_hold_status,
    verify_base_failure, verify_claimed_known_red, verify_claimed_known_red_base,
};
pub(super) use command::{
    Command, RequiredCommandRun, VALIDATION_TIMEOUT_MS, network_inconclusive,
};
pub use command::{CommandPort, CommandRequest};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) use command::{
    HOST_VALIDATION_TARGETS_DIR, host_validation_source, host_validation_target_key,
};
pub(super) use evidence::{EvidencePort, Retention};
pub use host::{HostEvidenceRun, run_host_sandbox_test};
pub(super) use judgment::{Evaluation, Lane, validation_decision};
pub(super) use scope::validation_scope;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) use scratch_target::{LEASE_LABEL, leased_target};
pub use scratch_target::{ScratchHostTarget, ScratchHostTargetLease, lease_scratch_host_target};

/// A candidate validation has one checkout and revision. Base comparisons
/// reuse its command runner without acquiring an artifact destination.
pub(super) struct Validation<'a> {
    command: Command<'a>,
    evidence: &'a dyn EvidencePort,
    workspace_path: &'a Path,
    tested_head: &'a str,
}

impl<'a> Validation<'a> {
    pub(super) fn new(
        command: Command<'a>,
        evidence: &'a dyn EvidencePort,
        workspace_path: &'a Path,
        tested_head: &'a str,
    ) -> Self {
        Self {
            command,
            evidence,
            workspace_path,
            tested_head,
        }
    }

    pub(super) fn execute(&self, command: &str) -> Result<RequiredCommandRun, OrbitError> {
        self.command
            .run_validation_command(self.workspace_path, command, None)
    }

    pub(super) fn claim(&self, task: &'a str, run: &'a str) -> Retention<'a> {
        Retention::claim(self.evidence, task, run)
    }

    pub(super) fn owner(&self, tasks: &'a [String], run: &'a str) -> Retention<'a> {
        Retention::owner(self.evidence, tasks, run)
    }

    pub(super) fn path(&self) -> &Path {
        self.workspace_path
    }
}

#[cfg(test)]
mod tests;

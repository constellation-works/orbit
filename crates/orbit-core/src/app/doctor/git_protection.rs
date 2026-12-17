use super::{WorkspaceDoctorResult, WorkspaceDoctorStatus};
use crate::OrbitError;
use crate::runtime::Base;

/// Run the scan a sandboxed leaf meets at launch on the registered checkout,
/// so an operator sees a refusal before a drain admits work.
pub(super) fn git_protection_row(runtime: &Base) -> WorkspaceDoctorResult {
    let (status, message, remediation) = match crate::runtime::check_git_protection(runtime) {
        Ok(()) => (
            WorkspaceDoctorStatus::Ok,
            "Git metadata passes the sandbox protection scan".to_string(),
            None,
        ),
        Err(OrbitError::CapabilityRefused(reason)) => {
            (WorkspaceDoctorStatus::Skipped, reason, None)
        }
        Err(OrbitError::PolicyDenied(reason) | OrbitError::GitObjectLinkEscape(reason)) => (
            WorkspaceDoctorStatus::Warning,
            format!("sandboxed leaves would be refused: {reason}"),
            Some(
                "Apply the remedy the message names to the entry it names, then rerun \
                 `orbit doctor`."
                    .to_string(),
            ),
        ),
        Err(error) => (
            WorkspaceDoctorStatus::Warning,
            format!("cannot scan Git metadata: {error}"),
            Some("Fix the access error named above, then rerun `orbit doctor`.".to_string()),
        ),
    };
    WorkspaceDoctorResult {
        check_name: "git-protection".to_string(),
        status,
        message,
        remediation,
        call: None,
        duration_ms: 0,
    }
}

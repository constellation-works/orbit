//! Diagnostic evidence is independent of command verdicts and baseline comparisons.

mod capture;
mod retention;

use orbit_common::OrbitError;

pub(super) use self::capture::CommandEvidence;
pub(in crate::executor::automation::vcs) use self::retention::Retention;
pub(super) use orbit_common::env_vars::ORBIT_COMMAND_EVIDENCE_DIR as DIRECTORY_ENV;
pub(super) use orbit_common::env_vars::ORBIT_COMMAND_EVIDENCE_INVOCATION as INVOCATION_ENV;

// Use the existing inline read ceiling for the entire invocation, not per file.
const MAX_BYTES: usize = orbit_types::task::MAX_TASK_ARTIFACT_CONTENT_BYTES as usize;

const MAX_FILES: usize = 8;

/// Trusted artifact operations. A worker writes through its bound claim only.
pub(crate) trait EvidencePort {
    fn verify_claim(&self, task_id: &str, run_id: &str) -> Result<(), OrbitError>;

    fn attach_claim(&self, path: &str, bytes: Vec<u8>) -> Result<(), OrbitError>;

    fn attach_task(
        &self,
        task_id: &str,
        run_id: &str,
        path: &str,
        bytes: Vec<u8>,
    ) -> Result<(), OrbitError>;
}

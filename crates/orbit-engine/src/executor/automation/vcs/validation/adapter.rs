//! Bind the existing trusted artifact routes without exposing review operations to retention.

use orbit_common::OrbitError;

use super::evidence::EvidencePort;
use crate::context::ReviewGate;

pub(in crate::executor::automation::vcs) struct HostEvidence<'a, H: ?Sized> {
    host: &'a H,
}

impl<'a, H: ?Sized> HostEvidence<'a, H> {
    pub(in crate::executor::automation::vcs) fn new(host: &'a H) -> Self {
        Self { host }
    }
}

impl<H: ReviewGate + ?Sized> EvidencePort for HostEvidence<'_, H> {
    fn verify_claim(&self, task_id: &str, run_id: &str) -> Result<(), OrbitError> {
        let claim = self.host.claim_execution_context()?;
        if task_id != claim.task_id || run_id != claim.run_id {
            return Err(OrbitError::PolicyDenied(
                "validation evidence does not belong to the bound claim".into(),
            ));
        }
        Ok(())
    }

    fn attach_claim(&self, path: &str, bytes: Vec<u8>) -> Result<(), OrbitError> {
        self.host.attach_claim_validation_log(path, bytes)
    }

    fn attach_task(
        &self,
        task_id: &str,
        run_id: &str,
        path: &str,
        bytes: Vec<u8>,
    ) -> Result<(), OrbitError> {
        self.host
            .attach_task_validation_log(task_id, run_id, path, bytes)
    }
}

//! Bind the engine host to the admitted target for the lifetime of one invocation.

use orbit_engine::{DispatchError, JobOutcome, execute_job_with_resume};

use crate::adapter::engine_host::EngineHost;
use crate::app::run::{AdmittedInvocation, ExecutionPort};
use crate::runtime::Run;

impl ExecutionPort for Run {
    fn invoke(&self, invocation: AdmittedInvocation<'_>) -> Result<JobOutcome, DispatchError> {
        let request = invocation.into_request();
        let host = EngineHost::new(self).with_run_id(request.target);
        execute_job_with_resume(
            request.job,
            request.input,
            request.target,
            request.audit,
            &host,
            request.snapshot,
        )
    }
}

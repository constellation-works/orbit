//! The one cancel request behind the CLI, the dashboard and
//! `orbit.pipeline.cancel`.
//!
//! A run is host-local execution, so an operator may cancel one on any
//! checkout, a replica included; what a resident may cancel is decided by its
//! grant ([`crate::app::run::validate_resident_job_call`]) before a request is built.

use crate::OrbitError;
use crate::app::run::{
    JobRunCancelResult, cancel_job_run_with_options_and_policy, cancel_queued_job_run,
};
use crate::runtime::Run;

/// What a surface asks of a cancel, before it is checked.
#[derive(Clone, Copy, Debug, Default)]
pub struct JobRunCancelOptions<'a> {
    /// Recorded with the cancellation and in the coupled tasks' history.
    pub reason: Option<&'a str>,
    /// Stop a drain's in-flight leaves instead of waiting for them.
    pub force: bool,
    /// Leave the coupled tasks blocked instead of returning them to backlog.
    pub block: bool,
    /// Cancel only while the run is still queued.
    pub queued_only: bool,
}

/// A cancel whose options are known to be compatible.
#[derive(Clone, Copy, Debug)]
pub struct JobRunCancelRequest<'a>(JobRunCancelOptions<'a>);

impl<'a> JobRunCancelRequest<'a> {
    /// Check `options`. `queued_only` excludes `force`: a queued run has
    /// nothing in flight to stop.
    pub fn new(options: JobRunCancelOptions<'a>) -> Result<Self, OrbitError> {
        if options.queued_only && options.force {
            return Err(OrbitError::InvalidInput(
                "queued_only cannot be combined with force".into(),
            ));
        }
        Ok(Self(options))
    }

    /// Cancel `run_id`, recording `actor` and `source` as its provenance.
    pub(in crate::app::run) fn run(
        self,
        rt: &Run,
        run_id: &str,
        actor: &str,
        source: &str,
    ) -> Result<JobRunCancelResult, OrbitError> {
        let JobRunCancelOptions {
            reason,
            force,
            block,
            queued_only,
        } = self.0;
        if queued_only {
            cancel_queued_job_run(rt, run_id, actor, source, reason, block)
        } else {
            cancel_job_run_with_options_and_policy(rt, run_id, actor, source, reason, force, block)
        }
    }
}

use super::*;

#[derive(Debug)]
pub(crate) enum WorkerLaunchError {
    /// No child was spawned; the queued run can safely be cancelled.
    NotStarted(OrbitError),
    /// A child existed; its run must retain launch intent for reconciliation.
    Uncertain(OrbitError),
}

impl WorkerLaunchError {
    pub(crate) fn into_error(self) -> OrbitError {
        match self {
            Self::NotStarted(error) | Self::Uncertain(error) => error,
        }
    }
}

impl From<OrbitError> for WorkerLaunchError {
    fn from(error: OrbitError) -> Self {
        Self::NotStarted(error)
    }
}

/// The run-lifecycle steps worker supervision delegates back to its host.
///
/// Terminalizing a run releases the run's task reservations and blocks the
/// tasks coupled to it, and a reconciled read repairs stale run records:
/// task-domain and reconciliation work that belongs to [`Run`], not
/// to a process supervisor. Provider liveness uses the same guard as orphan
/// reconciliation. Keeping these decisions behind this seam
/// is what lets the rest of supervision run without a runtime.
pub(crate) trait PipelineRunHost: Send + Sync {
    fn worker_bound(&self) -> bool {
        false
    }
    fn register_worker_process(&self, _pid: u32) -> Result<(), OrbitError> {
        Ok(())
    }

    /// The run as `orbit run show` reports it, after stale-run reconciliation.
    fn reconciled_run(&self, run_id: &str) -> Result<JobRun, OrbitError>;

    /// Whether durable provider evidence proves no provider remains active.
    fn providers_stopped(&self, run_id: &str) -> bool;

    /// Keep the stopped worker's candidate before the run is terminalized,
    /// returning a clause naming where it is kept. Hosts without a
    /// worktree to keep return `None`.
    fn preserve_rescue_candidate(&self, _run_id: &str) -> Option<String> {
        None
    }

    /// Terminalize `run_id`, releasing the task reservations it owns. Returns
    /// whether this call performed the terminal write.
    fn terminalize_run(
        &self,
        run_id: &str,
        state: JobRunState,
        finished_at: DateTime<Utc>,
    ) -> Result<bool, OrbitError>;
}

impl PipelineRunHost for Run {
    fn worker_bound(&self) -> bool {
        self.base().role().is_worker()
    }

    fn register_worker_process(&self, pid: u32) -> Result<(), OrbitError> {
        self.stored().register_worker_process(pid)
    }

    fn reconciled_run(&self, run_id: &str) -> Result<JobRun, OrbitError> {
        show_job_run(self, run_id)
    }

    fn providers_stopped(&self, run_id: &str) -> bool {
        provider_evidence_allows_orphan_finalization(
            self.stored(),
            run_id,
            &orbit_common::process::identity::probe_process_liveness,
        )
    }

    fn preserve_rescue_candidate(&self, run_id: &str) -> Option<String> {
        let run = get_job_run_backend(self.stored(), run_id).ok().flatten()?;
        keep_rescue_candidate(self.stored(), &run)
    }

    fn terminalize_run(
        &self,
        run_id: &str,
        state: JobRunState,
        finished_at: DateTime<Utc>,
    ) -> Result<bool, OrbitError> {
        // A run a dead worker leaves behind still ran for a measurable time.
        // Storing no duration leaves the record "incomplete", which every
        // later read then tries to repair.
        let duration_ms = get_job_run_backend(self.stored(), run_id)?.map(|run| {
            let started_at = run.started_at.unwrap_or(run.scheduled_at);
            finished_at
                .signed_duration_since(started_at)
                .num_milliseconds()
                .max(0) as u64
        });
        finalize_job_run_with_reservation_cleanup(
            self,
            run_id,
            state,
            finished_at,
            duration_ms,
            TaskReservationReleaseReason::RunTerminal,
        )
    }
}

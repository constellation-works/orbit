use super::*;

impl PipelineWorkerSupervisor {
    /// Record a TERM/KILL worker exit that belongs to an outstanding
    /// cancellation request, without terminalizing the run. The signalling
    /// caller performs the authoritative liveness verification and then
    /// finalizes `cancelled`; this observer only preserves the completion
    /// cause and suppresses the misleading generic worker-failure path.
    #[cfg(unix)]
    pub(crate) fn record_cancellation_exit(
        &self,
        run: &JobRun,
        signal: i32,
        exit_status: &str,
        actor: Option<&str>,
    ) -> Result<bool, OrbitError> {
        let Some(request_id) = active_cancellation_request(&self.store, &run.run_id)? else {
            return Ok(false);
        };
        self.record_audit(
            CANCELLATION_WORKER_EXIT_AUDIT,
            Some(&run.run_id),
            actor,
            AuditEventStatus::Success,
            json!({
                "request_id": request_id,
                "run_id": run.run_id,
                "owner_pid": run.pid,
                "signal": signal,
                "signal_name": worker_cancellation_signal_name(signal),
                "exit_status": exit_status,
                "observed_at": Utc::now().to_rfc3339(),
            }),
            None,
        )?;
        Ok(true)
    }

    /// Terminalize a worker process that exited while it still owned a
    /// non-terminal run. `try_wait` has already reaped the process when this is
    /// called. Pending exits are interrupted startup. A running worker the
    /// host manager stopped is held. A running worker with a SIGTERM exit from
    /// any other sender is interrupted like a dead owner found by
    /// reconciliation. `externally_signalled` — the worker died from a
    /// terminating signal, whatever sender was captured — separately makes
    /// its candidate eligible for rescue preservation before terminalizing;
    /// it does not change that classification. Returns false while provider
    /// evidence remains open, so the observer can retry with the original
    /// diagnostic. A terminal or
    /// replaced owner ends observation without changing its outcome.
    pub(super) fn finalize_exit_failure(
        &self,
        run: &JobRun,
        error_code: Option<&str>,
        message: &str,
        externally_signalled: bool,
        startup_config_failure: Option<&WorkerStartupConfigFailure>,
        actor: Option<&str>,
    ) -> Result<bool, OrbitError> {
        let current = self
            .runs
            .get_job_run(&run.run_id)?
            .ok_or_else(|| OrbitError::not_found(NotFoundKind::JobRun, run.run_id.clone()))?;
        if current.pid != run.pid
            || current.pid_start_time != run.pid_start_time
            || current.state.is_terminal()
        {
            return Ok(true);
        }
        #[cfg(unix)]
        if active_cancellation_request(&self.store, &run.run_id)?.is_some() {
            return Ok(true);
        }
        if !self.host.providers_stopped(&run.run_id) {
            return Ok(false);
        }
        // A worker stopped externally leaves its candidate only in its
        // worktree; keep it under its rescue ref before terminalizing,
        // while that worktree still exists. Eligibility is the terminating
        // signal itself, kept separate from the `error_code` classification
        // above: an unknown-sender SIGKILL is neither `operator_stopped`
        // nor `worker_terminated`, and must not be relabelled as either to
        // earn preservation. The cancellation and provider-liveness checks
        // above still gate this: a cancelling caller owns the outcome, and
        // preservation waits until providers are conclusively stopped.
        let message = if externally_signalled
            || matches!(
                error_code,
                Some(OPERATOR_STOPPED_ERROR_CODE) | Some(WORKER_TERMINATED_ERROR_CODE)
            ) {
            match self.host.preserve_rescue_candidate(&current.run_id) {
                Some(clause) => format!("{message}; {clause}"),
                None => message.to_string(),
            }
        } else {
            message.to_string()
        };
        let message = message.as_str();
        let (state, started_at, audit_name) = match current.state {
            JobRunState::Pending => (
                JobRunState::Interrupted,
                current.scheduled_at,
                "pipeline.worker.startup",
            ),
            JobRunState::Running => (
                if error_code == Some(OPERATOR_STOPPED_ERROR_CODE) {
                    JobRunState::Held
                } else if error_code == Some(WORKER_TERMINATED_ERROR_CODE) {
                    JobRunState::Interrupted
                } else {
                    JobRunState::Failed
                },
                current.started_at.unwrap_or(current.scheduled_at),
                "pipeline.worker.exit",
            ),
            _ => return Ok(true),
        };
        let finished_at = Utc::now();
        if current.state == JobRunState::Pending
            && let Some(failure) = startup_config_failure
        {
            // Persist the typed startup-config fact before terminalizing so no
            // observer can see `Interrupted` without the hold fact already durable.
            self.runs.record_startup_config_failure(&current, failure)?;
        }
        self.record_diagnostic_step(
            &current,
            started_at,
            finished_at,
            error_code,
            message,
            state,
        )?;
        self.terminalize(&current, state, finished_at)?;
        self.record_worker_failure_audit(audit_name, &current.run_id, message, actor)?;
        Ok(true)
    }

    /// Terminalize a run whose worker never started at all.
    pub(crate) fn finalize_startup_failure(
        &self,
        run: &JobRun,
        message: &str,
        error_code: Option<&str>,
        actor: Option<&str>,
    ) -> Result<(), OrbitError> {
        let current = self.host.reconciled_run(&run.run_id)?;
        if current.state != JobRunState::Pending || current.pid.is_some() {
            return Ok(());
        }

        let finished_at = Utc::now();
        // Persist the diagnostic step before terminalizing the run: an observer
        // polling for a terminal state must never be able to see one without its
        // startup diagnostic already durable.
        self.record_diagnostic_step(
            run,
            run.scheduled_at,
            finished_at,
            error_code,
            message,
            JobRunState::Interrupted,
        )?;
        self.terminalize(run, JobRunState::Interrupted, finished_at)?;
        self.record_worker_failure_audit("pipeline.worker.startup", &run.run_id, message, actor)
    }

    pub(super) fn record_audit(
        &self,
        tool_name: &str,
        target_id: Option<&str>,
        actor: Option<&str>,
        status: AuditEventStatus,
        arguments: Value,
        error_message: Option<String>,
    ) -> Result<(), OrbitError> {
        pipeline_audit(
            &self.store,
            self.workspace(),
            PipelineAuditRow {
                tool_name,
                target_id,
                actor,
                status,
                arguments,
                error_message,
                workspace_id: None,
            },
        )
    }

    /// Terminalize the run and announce the completion the write produced.
    /// A replayed terminalization changes nothing and emits nothing.
    fn terminalize(
        &self,
        run: &JobRun,
        state: JobRunState,
        finished_at: DateTime<Utc>,
    ) -> Result<(), OrbitError> {
        let changed = self.host.terminalize_run(&run.run_id, state, finished_at)?;
        if changed {
            self.event_log.append(OrbitEvent::JobRunCompleted {
                job_id: run.job_id.clone(),
                run_id: run.run_id.clone(),
                state: state.to_string(),
            });
        }
        Ok(())
    }

    fn record_diagnostic_step(
        &self,
        run: &JobRun,
        started_at: DateTime<Utc>,
        finished_at: DateTime<Utc>,
        error_code: Option<&str>,
        message: &str,
        state: JobRunState,
    ) -> Result<(), OrbitError> {
        diagnostic_step(
            self.runs.as_ref(),
            run,
            started_at,
            finished_at,
            (error_code, None),
            message,
            state,
        )
    }

    /// The audit row both failure paths write: same shape, different name.
    fn record_worker_failure_audit(
        &self,
        audit_name: &str,
        run_id: &str,
        message: &str,
        actor: Option<&str>,
    ) -> Result<(), OrbitError> {
        let worker_log = pipeline_worker_log_path(&self.paths.logs_dir, run_id)?;
        self.record_audit(
            audit_name,
            Some(run_id),
            actor,
            AuditEventStatus::Failure,
            json!({
                "run_id": run_id,
                "workspace": self.workspace(),
                "worker_log": worker_log,
            }),
            Some(message.to_string()),
        )
    }
}

#[cfg(unix)]
fn worker_cancellation_signal_name(signal: i32) -> &'static str {
    match signal {
        libc::SIGTERM => "SIGTERM",
        libc::SIGKILL => "SIGKILL",
        _ => "unknown",
    }
}

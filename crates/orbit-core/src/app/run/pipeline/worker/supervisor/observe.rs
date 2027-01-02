use super::*;

impl PipelineWorkerSupervisor {
    /// Watch `child` until it claims the run or exits, then settle the run.
    /// Every return follows the child's reap, after which this process's
    /// pipeline waits are woken to reread the run.
    pub(crate) fn monitor_startup(
        &self,
        run_id: &str,
        child: Child,
        worker_log: &Path,
        worker_log_reader: File,
        actor: Option<&str>,
    ) -> Result<(), OrbitError> {
        #[cfg(feature = "test-support")]
        let worker_pid = child.id();
        #[cfg(feature = "test-support")]
        worker_reap_hook::run(worker_reap_hook::WorkerReapPhase::BeforeReap, run_id);
        let settled = self.observe_startup(run_id, child, worker_log, worker_log_reader, actor);
        announce_worker_exit();
        #[cfg(feature = "test-support")]
        record_worker_exit(self.workspace(), run_id, worker_pid);
        settled
    }

    fn observe_startup(
        &self,
        run_id: &str,
        mut child: Child,
        worker_log: &Path,
        mut worker_log_reader: File,
        actor: Option<&str>,
    ) -> Result<(), OrbitError> {
        let workspace = self.workspace();
        let child_pid = child.id();
        let mut claimed = false;
        let mut scope_recorded = false;
        let mut exit_status = None;
        // [ORB-12903] The worker's own scope, located while the child is
        // alive: once every process in it is gone the cgroup goes with it.
        let mut scope = None;
        loop {
            let run = self.read_run_while_reaping(run_id, &mut child, &mut exit_status, &mut scope);
            if run.pid == Some(child_pid) && (!claimed || (!scope_recorded && scope.is_some())) {
                log_best_effort(
                    "audit worker claim",
                    run_id,
                    self.record_audit(
                        WORKER_CLAIM_AUDIT,
                        Some(run_id),
                        actor,
                        AuditEventStatus::Success,
                        json!({
                            "run_id": run_id,
                            "worker_pid": child_pid,
                            "owner_pid": child_pid,
                            "workspace": workspace,
                            "worker_log": worker_log,
                            "state": run.state.to_string(),
                            // [ORB-17179] Where reconciliation finds the
                            // worker's scope if nobody observes its exit.
                            "scope_unit": scope.as_ref().map(WorkerScopeCgroup::unit),
                            "scope_cgroup": scope.as_ref().map(WorkerScopeCgroup::directory),
                        }),
                        None,
                    ),
                );
                claimed = true;
                scope_recorded = scope.is_some();
            }

            // A persisted owner or non-pending state settles the only startup
            // question this observer owns. Waiting for the child avoids a
            // full run/step SQLite read every 25ms throughout normal work.
            let status = if exit_status.is_some() {
                exit_status
            } else {
                let observation = if (run.pid.is_some() || run.state != JobRunState::Pending)
                    && (scope.is_some() || run.pid != Some(child_pid))
                {
                    child.wait().map(Some)
                } else {
                    child.try_wait()
                };
                match observation {
                    Ok(status) => status,
                    Err(error) => {
                        tracing::warn!(
                            run_id, worker_pid = child_pid, %error,
                            "retrying pipeline worker observation"
                        );
                        thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                }
            };

            if let Some(status) = status {
                exit_status = Some(status);
                #[cfg(feature = "test-support")]
                worker_reap_hook::run(
                    worker_reap_hook::WorkerReapPhase::BeforeExitRecorded,
                    run_id,
                );
                // [ORB-17179] Persist the reaped status before settling the
                // run: reconciliation can condemn the run as soon as the
                // worker is reaped, and nobody else can ever recover it. The
                // log is read first because it names who sent a terminating
                // signal [ORB-18166].
                let output = read_pipeline_worker_log_tail(&mut worker_log_reader);
                let worker_exit =
                    WorkerExit::observe(child_pid, &status, scope.as_ref(), output.as_deref());
                record_worker_reap(&mut worker_log_reader, &worker_exit);
                log_best_effort(
                    "audit worker exit",
                    run_id,
                    self.record_audit(
                        WORKER_EXIT_AUDIT,
                        Some(run_id),
                        actor,
                        AuditEventStatus::Success,
                        serde_json::to_value(&worker_exit).unwrap_or(Value::Null),
                        None,
                    ),
                );
                #[cfg(feature = "test-support")]
                worker_reap_hook::run(worker_reap_hook::WorkerReapPhase::AfterExitRecorded, run_id);
                // The worker may have changed the run after the last startup
                // observation. Exit handling must use fresh state so duplicate
                // ownership, cancellation, and terminal outcomes stay
                // authoritative.
                let run =
                    self.read_run_while_reaping(run_id, &mut child, &mut exit_status, &mut scope);
                let output_detail = output
                    .as_deref()
                    .filter(|value| !value.is_empty())
                    .map(|value| format!("; worker output:\n{value}"))
                    .unwrap_or_default();
                // [ORB-11116] A second worker can lose the atomic Start race
                // and exit successfully while the incumbent's PID remains on
                // the run. Only this observer's exact child PID establishes
                // ownership; another non-null PID is a benign duplicate
                // delivery, not evidence that this child abandoned the run.
                if let Some(owner_pid) = run.pid.filter(|owner_pid| *owner_pid != child_pid) {
                    tracing::info!(
                        target: "orbit.core.job_run",
                        run_id,
                        worker_pid = child_pid,
                        owner_pid,
                        exit_status = %status,
                        "duplicate pipeline worker exited without owning the persisted run",
                    );
                    log_best_effort(
                        "audit duplicate worker",
                        run_id,
                        self.record_audit(
                            "pipeline.worker.duplicate",
                            Some(run_id),
                            actor,
                            AuditEventStatus::Success,
                            json!({
                                "run_id": run_id,
                                "worker_pid": child_pid,
                                "owner_pid": owner_pid,
                                "workspace": workspace,
                                "worker_log": worker_log,
                                "state": run.state.to_string(),
                                "exit_status": status.to_string(),
                            }),
                            None,
                        ),
                    );
                    return Ok(());
                }
                #[cfg(unix)]
                if let Some(signal) = status
                    .signal()
                    .filter(|signal| matches!(*signal, libc::SIGTERM | libc::SIGKILL))
                    && self.record_cancellation_exit(&run, signal, &status.to_string(), actor)?
                {
                    // The cancelling caller owns terminalization after it has
                    // verified both the recorded leader and process group are
                    // gone. Reaping the worker proves only the leader exited;
                    // finalizing here could release reservations while a
                    // run-owned child remains alive.
                    return Ok(());
                }
                if run.state.is_terminal() {
                    self.note_exit_after_reconciliation(run_id, &worker_exit);
                    return Ok(());
                }
                // [ORB-20158] A worker that parked its auto-task run exits
                // with the run deliberately live: not worker loss.
                if run.state == JobRunState::Running
                    && self
                        .runs
                        .read_run_state(run_id)?
                        .is_some_and(|state| state.parked_wait().is_some())
                {
                    tracing::info!(
                        target: "orbit.core.job_run",
                        run_id,
                        worker_pid = child_pid,
                        "pipeline worker exited after parking its run",
                    );
                    return Ok(());
                }
                let ownership = if run.pid == Some(child_pid) {
                    "after claiming"
                } else {
                    "before claiming"
                };
                let sender = worker_exit
                    .sender_clause()
                    .map(|clause| format!(" ({clause})"))
                    .unwrap_or_default();
                let exit = format!(
                    "pipeline worker for run '{run_id}' exited with status {status}{sender} \
                     {ownership} the persisted run from registered workspace '{}'; worker log: \
                     '{}'",
                    workspace.display(),
                    worker_log.display(),
                );
                let (error_code, message, startup_config_failure) = match scope
                    .as_ref()
                    .and_then(WorkerScopeCgroup::limit_breach)
                {
                    Some(breach) => (
                        Some(WORKER_RESOURCE_LIMIT_ERROR_CODE),
                        format!("{}; {exit}{output_detail}", breach.describe()),
                        None,
                    ),
                    None => {
                        let host_stop = run.state == JobRunState::Running
                            && worker_exit.stopped_by_host_manager();
                        let startup_config_failure = (run.state == JobRunState::Pending
                            && run.pid.is_none()
                            && worker_exit.signal.is_none()
                            && !status.success())
                        .then(|| self.startup_config_failure())
                        .flatten();
                        if let Some(failure) = startup_config_failure {
                            let message = format!(
                                "invalid effective configuration: {}; {exit}{output_detail}",
                                failure.error
                            );
                            (
                                Some(WORKER_STARTUP_CONFIG_INVALID_ERROR_CODE),
                                message,
                                Some(failure),
                            )
                        } else {
                            let code = if host_stop {
                                Some(OPERATOR_STOPPED_ERROR_CODE)
                            } else {
                                #[cfg(unix)]
                                {
                                    status
                                        .signal()
                                        .filter(|signal| *signal == libc::SIGTERM)
                                        .map(|_| WORKER_TERMINATED_ERROR_CODE)
                                }
                                #[cfg(not(unix))]
                                {
                                    None
                                }
                            };
                            let message = if host_stop {
                                format!(
                                    "held because the host manager stopped the worker; \
                                         {exit}{output_detail}"
                                )
                            } else {
                                format!(
                                    "{exit}{output_detail}; verify workspace registration, worker \
                                         root discovery, and action availability"
                                )
                            };
                            (code, message, None)
                        }
                    }
                };
                // Rescue eligibility is the signal itself, not the
                // failure/hold classification in `error_code`: an
                // unknown-sender SIGKILL classifies as an unclassified
                // failure below, but its candidate still needs keeping.
                let externally_signalled = worker_exit.signal.is_some();
                while !self.finalize_exit_failure(
                    &run,
                    error_code,
                    &message,
                    externally_signalled,
                    startup_config_failure.as_ref(),
                    actor,
                )? {
                    // Reaping the leader does not prove its independently
                    // grouped providers stopped. Keep the original diagnostic
                    // while waiting; never kill additional processes here.
                    thread::sleep(Duration::from_secs(1));
                }
                self.note_exit_after_reconciliation(run_id, &worker_exit);
                return Ok(());
            }

            thread::sleep(Duration::from_millis(if claimed { 250 } else { 25 }));
        }
    }

    /// Check whether this workspace's effective configuration currently fails
    /// admission, returning the configuration files' fingerprint and redacted
    /// error when it does. Used after a non-signalled pre-claim worker exit so
    /// drain holds are decided from a typed fact rather than error-message text.
    fn startup_config_failure(&self) -> Option<WorkerStartupConfigFailure> {
        let roots = ConfigRoots::new(&self.paths.global_dir, &self.paths.orbit_dir);
        let (config_fingerprint, result) = self
            .command
            .config()
            .validate_effective_config_with_fingerprint(&roots);
        let error = result.err()?;
        Some(WorkerStartupConfigFailure {
            config_fingerprint,
            error: orbit_common::observability::logging::redact_event_text(&error.to_string()),
        })
    }

    /// Reconciliation may have interrupted the run between the reap and this
    /// observer's settlement; name the observed exit in its diagnostic.
    fn note_exit_after_reconciliation(&self, run_id: &str, exit: &WorkerExit) {
        log_best_effort(
            "note worker exit after reconciliation",
            run_id,
            note_exit_after_reconciliation(self.runs.as_ref(), run_id, exit),
        );
    }

    /// An unreadable or missing run cannot release child ownership. Retry
    /// without signalling the worker (it may have claimed and started providers
    /// meanwhile), and reap even during a persistent store outage. Retain the
    /// exit status until the store recovers so settlement uses fresh ownership.
    fn read_run_while_reaping(
        &self,
        run_id: &str,
        child: &mut Child,
        exit_status: &mut Option<std::process::ExitStatus>,
        scope: &mut Option<WorkerScopeCgroup>,
    ) -> JobRun {
        let mut fault_logged = false;
        loop {
            let result = self.runs.get_job_run(run_id);
            // Read after the run: an observed claim was made by the exec'd
            // worker inside its scope. Capture before reaping, including on
            // read faults, so a reused PID cannot supply another worker's scope.
            if scope.is_none() && exit_status.is_none() {
                #[cfg(all(feature = "test-support", target_os = "linux"))]
                let observed = match worker_scope_hook::read(run_id) {
                    Some(content) => WorkerScopeCgroup::from_proc_cgroup(
                        &content,
                        std::path::Path::new("/sys/fs/cgroup"),
                    ),
                    None => WorkerScopeCgroup::of_process(child.id()),
                };
                #[cfg(not(all(feature = "test-support", target_os = "linux")))]
                let observed = WorkerScopeCgroup::of_process(child.id());
                *scope = observed.filter(|scope| scope.belongs_to_run(run_id));
            }
            let error = match result {
                Ok(Some(run)) => return run,
                Ok(None) => OrbitError::not_found(NotFoundKind::JobRun, run_id.to_string()),
                Err(error) => error,
            };
            if exit_status.is_none() {
                match child.try_wait() {
                    Ok(status) => *exit_status = status,
                    Err(error) => {
                        tracing::warn!(
                            run_id, worker_pid = child.id(), %error,
                            "retrying pipeline worker observation"
                        );
                        thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                }
            }
            if !fault_logged {
                tracing::warn!(
                    run_id, worker_pid = child.id(), %error,
                    "retrying pipeline worker run read while retaining its reaper"
                );
                fault_logged = true;
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

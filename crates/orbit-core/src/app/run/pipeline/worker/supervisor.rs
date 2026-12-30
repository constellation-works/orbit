//! Supervision of a detached pipeline worker process.
//!
//! A submitted run is executed by a child `orbit` process. Between spawning
//! that child and its exit, something on the parent side must watch it: record
//! when it claims the persisted run, reap it, and translate an exit that left
//! the run non-terminal into a diagnostic step, a terminal state, and an audit
//! row. That is one job, and [`PipelineWorkerSupervisor`] owns it.
//! Store-read faults keep the observer alive: it continues reaping the child
//! and retries until fresh run state permits ownership-safe exit settlement.
//! It never stops a worker merely because its persisted state is unreadable.
//!
//! The supervisor is built from the handles that work needs — the run and
//! audit stores, workspace paths, the session event log, the worker command
//! configuration, and a [`PipelineRunHost`] for the run-lifecycle decisions it
//! must not own — so its failure paths can be exercised against a store alone.
//! [`Run`] keeps its worker methods as thin delegations.

/// A rendezvous on the startup observer's thread around reaping and the
/// durable exit record, for deterministic teardown and reconciliation races.
#[cfg(feature = "test-support")]
pub(crate) mod worker_reap_hook {
    use std::sync::{Mutex, PoisonError};

    static HOOK: Mutex<Option<(WorkerReapPhase, Hook)>> = Mutex::new(None);

    /// Where the observer stops around reaping its worker.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum WorkerReapPhase {
        /// Before any wait can reap the child, including an already-exited child.
        BeforeReap,
        /// Before the exit is recorded: reconciliation finds no exit record.
        BeforeExitRecorded,
        /// After the exit is recorded, before the run is settled.
        AfterExitRecorded,
    }

    type Hook = Box<dyn FnOnce(&str) + Send>;

    /// Run `hook` with the run ID the next time any observer in this process
    /// reaches `phase`. One hook at a time; the last install wins.
    pub fn install_worker_reap_hook<F>(phase: WorkerReapPhase, hook: F)
    where
        F: FnOnce(&str) + Send + 'static,
    {
        *HOOK.lock().unwrap_or_else(PoisonError::into_inner) = Some((phase, Box::new(hook)));
    }

    pub(crate) fn run(phase: WorkerReapPhase, run_id: &str) {
        let hook = {
            let mut slot = HOOK.lock().unwrap_or_else(PoisonError::into_inner);
            match slot.as_ref() {
                Some((installed, _)) if *installed == phase => slot.take(),
                _ => None,
            }
        };
        if let Some((_, hook)) = hook {
            hook(run_id);
        }
    }
}

/// Inject cgroup readings into an isolated supervisor regression fixture.
#[cfg(all(feature = "test-support", target_os = "linux"))]
pub mod worker_scope_hook {
    use std::sync::{Mutex, PoisonError};

    static HOOK: Mutex<Option<Hook>> = Mutex::new(None);

    type Hook = Box<dyn FnMut(&str) -> String + Send>;

    /// Supply successive proc cgroup readings to the worker observer.
    pub fn install_worker_scope_hook(hook: impl FnMut(&str) -> String + Send + 'static) {
        *HOOK.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(hook));
    }

    pub(super) fn read(run_id: &str) -> Option<String> {
        HOOK.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
            .map(|hook| hook(run_id))
    }
}

use chrono::DateTime;
use orbit_common::env_vars;
use orbit_config::ConfigRoots;
use orbit_store::Store;
use orbit_store::contract::{AuditEffect, AuditEffectReceipt};
use orbit_types::workflow::{OPERATOR_STOPPED_ERROR_CODE, WorkerStartupConfigFailure};
use std::sync::Arc;

use super::command::WorkerCommandConfig;
use super::exit::note_exit_after_reconciliation;
use super::*;
use crate::app::run::WORKER_TERMINATED_ERROR_CODE;
use crate::app::run::WorkerScopeCgroup;
#[cfg(unix)]
use crate::app::run::active_cancellation_request;
use crate::app::run::finalize_job_run_with_reservation_cleanup;
use crate::app::run::get_job_run_backend;
use crate::app::run::keep_rescue_candidate;
use crate::app::run::pipeline::wait::LocalWorkerObserver;
use crate::app::run::pipeline::wait::announce_worker_exit;
#[cfg(feature = "test-support")]
use crate::app::run::pipeline::wait::record_worker_exit;
#[cfg(feature = "test-support")]
use crate::app::run::pipeline::wait::record_worker_spawn;
use crate::app::run::provider_evidence_allows_orphan_finalization;
use crate::app::run::record::{
    WORKER_RESOURCE_LIMIT_ERROR_CODE, WORKER_STARTUP_CONFIG_INVALID_ERROR_CODE,
};
use crate::app::run::record_worker_reap;
use crate::app::run::show_job_run;
use crate::app::run::{PipelineAuditRow, SupervisedRuns, diagnostic_step, pipeline_audit};
use crate::app::run::{WORKER_CLAIM_AUDIT, WORKER_EXIT_AUDIT, WorkerExit};
use crate::runtime::Run;
use crate::runtime::event_bus::EventLog;

/// Whether a failed launch could already have executed the worker.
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

/// Owns one workspace's detached worker processes: spawning them, watching
/// startup, and terminalizing a run whose worker died.
///
/// Cloneable and `'static` because the startup observer runs on its own
/// thread: it outlives the spawning call and must carry its own handles.
#[derive(Clone)]
pub(crate) struct PipelineWorkerSupervisor {
    runs: Arc<dyn SupervisedRuns>,
    store: Store,
    paths: WorkspacePaths,
    event_log: EventLog,
    command: WorkerCommandConfig,
    host: Arc<dyn PipelineRunHost>,
}

impl PipelineWorkerSupervisor {
    pub(crate) fn new(
        runs: Arc<dyn SupervisedRuns>,
        store: Store,
        paths: WorkspacePaths,
        event_log: EventLog,
        command: WorkerCommandConfig,
        host: Arc<dyn PipelineRunHost>,
    ) -> Self {
        Self {
            runs,
            store,
            paths,
            event_log,
            command,
            host,
        }
    }

    /// The registered workspace every worker of this supervisor runs in, and
    /// the one named in its audit rows.
    fn workspace(&self) -> &Path {
        &self.paths.repo_root
    }

    /// Launch a detached worker for `run_id` and start watching its startup.
    pub(crate) fn spawn(&self, run_id: &str, actor: Option<&str>) -> Result<(), WorkerLaunchError> {
        let mut command = self.command.build(self.workspace(), run_id)?;
        let worker_log = configure_pipeline_worker_stdio(
            &mut command,
            &self.paths.logs_dir,
            run_id,
            self.command.env(),
        )?;
        self.spawn_process(run_id, actor, command, worker_log)
            .map(|_| ())
    }

    /// Spawn `command` as this run's worker, returning its PID.
    ///
    /// The startup observer is started *before* the process so every
    /// successfully spawned worker has a parent-side path that can terminalize
    /// a pre-claim exit. Inside a reserved call the start is recorded as an
    /// effect of that call, by its run id, before the process is spawned; the
    /// worker's own commits are another process's and stay under the run.
    pub(crate) fn spawn_process(
        &self,
        run_id: &str,
        actor: Option<&str>,
        mut command: Command,
        worker_log: PipelineWorkerLog,
    ) -> Result<u32, WorkerLaunchError> {
        let PipelineWorkerLog {
            path: worker_log,
            reader: worker_log_reader,
        } = worker_log;

        #[cfg(unix)]
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let (sender, receiver) = mpsc::sync_channel::<Child>(1);
        let supervisor = self.clone();
        let run_id_for_observer = run_id.to_string();
        let actor_for_observer = actor.map(ToOwned::to_owned);
        let worker_log_for_observer = worker_log.clone();
        let observer = LocalWorkerObserver::register(self.workspace(), run_id);
        thread::Builder::new()
            .name(format!("pipeline-start-{run_id}"))
            .spawn(move || {
                let _observer = observer;
                let Ok(child) = receiver.recv() else {
                    return;
                };
                if let Err(error) = supervisor.monitor_startup(
                    &run_id_for_observer,
                    child,
                    &worker_log_for_observer,
                    worker_log_reader,
                    actor_for_observer.as_deref(),
                ) {
                    tracing::error!(
                        target: "orbit.core.job_run",
                        run_id = run_id_for_observer,
                        error = %error,
                        "failed to observe pipeline worker startup",
                    );
                }
            })
            .map_err(|error| {
                OrbitError::Execution(format!("spawn pipeline worker observer: {error}"))
            })?;

        if self.host.worker_bound() {
            command.env(env_vars::ORBIT_WORKER_CONTEXT_REQUIRED, "1");
        }
        let child = self
            .store
            .run_audit_effect(
                AuditEffect::WorkerRun,
                &format!("run {run_id}"),
                || command.spawn(),
                |spawned| match spawned {
                    Ok(child) => AuditEffectReceipt::Made(format!("started as pid {}", child.id())),
                    Err(error) => AuditEffectReceipt::NotMade(format!("not started: {error}")),
                },
            )?
            .map_err(|error| OrbitError::Execution(format!("spawn pipeline worker: {error}")))?;
        let child_pid = child.id();
        if let Err(error) = self.host.register_worker_process(child_pid) {
            return Err(stop_unobserved_worker(child, error));
        }
        handoff_worker(sender, child)?;
        // The parent publishes the launch once the observer owns the child.
        // The child runs independently, so its identity handshake may land
        // before or after this point; the record does not wait for it, and a
        // fixture can wait for this launch's exit either way.
        #[cfg(feature = "test-support")]
        record_worker_spawn(self.workspace(), run_id, child_pid);
        Ok(child_pid)
    }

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
                        tracing::warn!(run_id, worker_pid = child_pid, %error, "retrying pipeline worker observation");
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
                        tracing::warn!(run_id, worker_pid = child.id(), %error, "retrying pipeline worker observation");
                        thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                }
            }
            if !fault_logged {
                tracing::warn!(run_id, worker_pid = child.id(), %error, "retrying pipeline worker run read while retaining its reaper");
                fault_logged = true;
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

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
    fn finalize_exit_failure(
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

    fn record_audit(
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
}

/// Transfer ownership to the observer, stopping and reaping an unobserved
/// child if the channel closed. Even a stopped child may already have run.
pub(super) fn handoff_worker(
    sender: mpsc::SyncSender<Child>,
    child: Child,
) -> Result<(), WorkerLaunchError> {
    sender.send(child).map_err(|error| {
        let cause =
            OrbitError::Execution(format!("hand pipeline worker to startup observer: {error}"));
        stop_unobserved_worker(error.0, cause)
    })
}

fn stop_unobserved_worker(mut child: Child, error: OrbitError) -> WorkerLaunchError {
    let stopped = child.kill().and_then(|()| child.wait().map(|_| ()));
    if let Err(stop_error) = stopped {
        tracing::error!(worker_pid = child.id(), %stop_error, "could not stop and reap unobserved pipeline worker");
    }
    WorkerLaunchError::Uncertain(error)
}

#[cfg(unix)]
fn worker_cancellation_signal_name(signal: i32) -> &'static str {
    match signal {
        libc::SIGTERM => "SIGTERM",
        libc::SIGKILL => "SIGKILL",
        _ => "unknown",
    }
}

use super::*;

impl PipelineWorkerSupervisor {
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
}

/// Transfer ownership to the observer, stopping and reaping an unobserved
/// child if the channel closed. Even a stopped child may already have run.
pub(in crate::app::run::pipeline::worker) fn handoff_worker(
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
        tracing::error!(
            worker_pid = child.id(), %stop_error,
            "could not stop and reap unobserved pipeline worker"
        );
    }
    WorkerLaunchError::Uncertain(error)
}

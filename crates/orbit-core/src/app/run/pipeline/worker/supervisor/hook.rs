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

    pub(in crate::app::run::pipeline::worker::supervisor) fn read(run_id: &str) -> Option<String> {
        HOOK.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
            .map(|hook| hook(run_id))
    }
}

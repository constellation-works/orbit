//! Whether this worker's run is stalled on its own memory limit.
//!
//! A scope held above `MemoryHigh` is throttled by the kernel rather than
//! killed: its processes stay alive and do almost nothing but wait for memory,
//! so no other signal says the run is stuck. Every [`CHECK_INTERVAL`] a
//! background thread in the worker reads its own scope's `memory.pressure` and
//! records a sustained stall in `run_memory_pressure`, which attention reads
//! and a follower's clock sweep reports to the claim's owner.
//!
//! This only reports. It never ends or slows the run, and memory use is not
//! consulted: a run may sit above `MemoryHigh` and make good progress. A worker
//! with no scope, or a kernel without pressure stall information, records
//! nothing and logs nothing.

use chrono::{DateTime, TimeDelta, Utc};
use orbit_store::Store;
use orbit_types::workflow::JobRun;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::app::run::WorkerScopeCgroup;
use crate::runtime::Stored;

/// The kernel's average spans five minutes, so reading it more often than this
/// adds nothing.
const CHECK_INTERVAL: Duration = Duration::from_secs(60);

/// `full avg300` percent at which a run counts as stalled. The runs this was
/// written for read 87 and 94 while making no progress; at 80 at most a fifth
/// of the wall time is left for work.
const STALL_PERCENT: f64 = 80.0;

/// `full avg300` percent below which a recorded stall has ended. Well under
/// [`STALL_PERCENT`], so a reading that wavers around it does not raise and
/// clear the report repeatedly.
const CLEAR_PERCENT: f64 = 50.0;

/// How long every reading must stay at [`STALL_PERCENT`] before the stall is
/// recorded: twice the kernel's averaging window, so a link step's short spike,
/// which lingers in the average for minutes, has decayed.
const SUSTAINED_FOR: TimeDelta = TimeDelta::minutes(10);

/// Follows one run's memory pressure and records a sustained stall.
pub(crate) struct MemoryStallMonitor {
    store: Arc<Store>,
    scope: WorkerScopeCgroup,
    workspace_id: String,
    run_id: String,
    /// First of the unbroken readings at [`STALL_PERCENT`].
    since: Option<DateTime<Utc>>,
    /// Whether `since` has been recorded as a stall.
    recorded: bool,
}

impl MemoryStallMonitor {
    pub(crate) fn new(
        store: Arc<Store>,
        scope: WorkerScopeCgroup,
        workspace_id: String,
        run_id: String,
    ) -> Self {
        Self {
            store,
            scope,
            workspace_id,
            run_id,
            since: None,
            recorded: false,
        }
    }

    /// Forget a stall an earlier worker of the same run left recorded.
    pub(crate) fn start(&self, at: DateTime<Utc>) {
        let left = self
            .store
            .read()
            .and_then(|snapshot| {
                snapshot
                    .run_memory_pressure()
                    .get(&self.workspace_id, &self.run_id)
            })
            .ok()
            .flatten()
            .is_some_and(|record| record.stalled_since.is_some());
        if left {
            self.record(None, at);
        }
    }

    fn record(&self, since: Option<DateTime<Utc>>, at: DateTime<Utc>) {
        if let Err(error) = self.store.write(|tx| {
            tx.run_memory_pressure()
                .observe(&self.workspace_id, &self.run_id, since, at)
        }) {
            tracing::debug!(
                target: "orbit.core.job_run",
                run_id = self.run_id,
                error = %error,
                "could not record the run's memory pressure",
            );
        }
    }

    /// Take one reading at `at`.
    pub(crate) fn sample(&mut self, at: DateTime<Utc>) {
        let reading = self.scope.memory_full_avg300();
        if self.recorded {
            match reading {
                Some(percent) if percent < CLEAR_PERCENT => self.clear(at),
                Some(_) => self.record(self.since, at),
                // Not confirmed: the record ages out unless a later reading
                // renews it.
                None => {}
            }
            return;
        }
        if reading.is_none_or(|percent| percent < STALL_PERCENT) {
            self.since = None;
            return;
        }
        let since = *self.since.get_or_insert(at);
        if at - since >= SUSTAINED_FOR {
            self.recorded = true;
            self.record(Some(since), at);
        }
    }

    /// The run is over, so it is no longer stalled.
    pub(crate) fn finish(&mut self, at: DateTime<Utc>) {
        if self.recorded {
            self.clear(at);
        }
    }

    fn clear(&mut self, at: DateTime<Utc>) {
        self.recorded = false;
        self.since = None;
        self.record(None, at);
    }
}

/// The monitoring thread. Dropping it clears a recorded stall and joins it.
pub(in crate::app::run::pipeline::worker) struct MemoryStallThread {
    stop: Option<mpsc::SyncSender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for MemoryStallThread {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Follow this worker's own scope for `run`, whatever kind of run it is.
/// `None` when the worker has no scope, or one generated for another run.
pub(in crate::app::run::pipeline::worker) fn start_memory_stall_monitor(
    rt: &Stored,
    run: &JobRun,
) -> Option<MemoryStallThread> {
    let scope = WorkerScopeCgroup::of_current_process()
        .filter(|scope| scope.belongs_to_run(&run.run_id))?;
    let store = Arc::new(rt.sqlite_store().ok()?);
    let workspace_id = rt.base().workspace_id().ok()?;
    let mut monitor = MemoryStallMonitor::new(store, scope, workspace_id, run.run_id.clone());
    // Nothing is ever sent: dropping the sender is the stop signal.
    let (stop, stopped) = mpsc::sync_channel::<()>(1);
    let thread = thread::Builder::new()
        .name("orbit-memory-stall".into())
        .spawn(move || {
            monitor.start(Utc::now());
            while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(CHECK_INTERVAL) {
                monitor.sample(Utc::now());
            }
            monitor.finish(Utc::now());
        })
        .ok()?;
    Some(MemoryStallThread {
        stop: Some(stop),
        thread: Some(thread),
    })
}
